//! Local account authentication. Only the digest of a random bearer token is persisted.
use crate::application::SqliteStore;
use async_trait::async_trait;
use axum::{
    extract::{DefaultBodyLimit, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use ring::{
    pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    future::Future,
    num::NonZeroU32,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Semaphore;

const TTL: i64 = 12 * 60 * 60;
const ROUNDS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();
const COOKIE: &str = "mcs_session";
pub const ANY_ORIGIN: &str = "*";

pub struct AuthConfig {
    pub allowed_origin: String,
}
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(&'static str);
impl AuthConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        let allowed_origin = match std::env::var("MCS_ALLOWED_ORIGIN") {
            Ok(value) => {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    ANY_ORIGIN.to_owned()
                } else {
                    trimmed.to_owned()
                }
            }
            Err(std::env::VarError::NotPresent) => ANY_ORIGIN.to_owned(),
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(ConfigError("invalid allowed origin"));
            }
        };
        validate_origin(&allowed_origin)?;
        Ok(Self { allowed_origin })
    }
}
fn validate_origin(origin: &str) -> Result<(), ConfigError> {
    if origin == ANY_ORIGIN {
        return Ok(());
    }
    validate_exact_origin(origin)
}
fn validate_exact_origin(origin: &str) -> Result<(), ConfigError> {
    let url = reqwest::Url::parse(origin).map_err(|_| ConfigError("invalid allowed origin"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || url.origin().ascii_serialization() != origin
        || HeaderValue::from_str(origin).is_err()
    {
        return Err(ConfigError(
            "allowed origin must be '*' or an exact http(s) origin without a path",
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Actor {
    pub sub: String,
    pub username: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthError {
    Unauthorized,
    Forbidden,
    Unavailable,
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            Self::Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
            Self::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "auth_unavailable"),
        };
        (status, Json(serde_json::json!({"error": message}))).into_response()
    }
}

/// Resolve an active local session to its trusted audit identity.
/// `session` is the value of mcs_session only; never log or persist it.
#[async_trait]
pub trait Authenticator: Send + Sync {
    async fn authenticate(&self, session: &str) -> Result<Actor, AuthError>;
}
pub use Authenticator as AuthService;

#[derive(Debug, thiserror::Error)]
pub enum PasswordError {
    #[error("password must be 12 to 1024 bytes")]
    Length,
    #[error("secure randomness unavailable")]
    Random,
}
/// CPU intensive: call on a blocking thread. A fresh salt is generated even on reset.
pub fn hash_password(password: &str) -> Result<String, PasswordError> {
    if !(12..=1024).contains(&password.len()) {
        return Err(PasswordError::Length);
    }
    let mut salt = [0; 16];
    SystemRandom::new()
        .fill(&mut salt)
        .map_err(|_| PasswordError::Random)?;
    let mut hash = [0; 32];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        ROUNDS,
        &salt,
        password.as_bytes(),
        &mut hash,
    );
    Ok(format!(
        "pbkdf2-sha256$600000${}${}",
        B64.encode(salt),
        B64.encode(hash)
    ))
}
fn verify_password(password: &str, encoded: Option<&str>) -> bool {
    let parsed = encoded
        .and_then(|s| s.strip_prefix("pbkdf2-sha256$600000$"))
        .and_then(|s| s.split_once('$'))
        .and_then(|(s, h)| Some((B64.decode(s).ok()?, B64.decode(h).ok()?)))
        .filter(|(s, h)| s.len() == 16 && h.len() == 32);
    // Unknown accounts and malformed records do the same amount of password work.
    let (salt, hash) = parsed
        .as_ref()
        .map(|(s, h)| (s.as_slice(), h.as_slice()))
        .unwrap_or((&[0; 16], &[0; 32]));
    pbkdf2::verify(
        pbkdf2::PBKDF2_HMAC_SHA256,
        ROUNDS,
        salt,
        password.as_bytes(),
        hash,
    )
    .is_ok()
        && parsed.is_some()
}

pub struct SessionAuth {
    store: Arc<SqliteStore>,
    permits: Arc<Semaphore>,
    // Global pre-hash budget: no trust in forwarded IPs and no attacker-controlled keys.
    budget: Mutex<(Instant, f64)>,
}
impl SessionAuth {
    pub fn new(store: Arc<SqliteStore>) -> Self {
        Self {
            store,
            permits: Arc::new(Semaphore::new(2)),
            budget: Mutex::new((Instant::now(), 10.0)),
        }
    }
    fn admit(&self) -> bool {
        let Ok(mut slot) = self.budget.lock() else {
            return false;
        };
        let now = Instant::now();
        let tokens = (slot.1 + now.duration_since(slot.0).as_secs_f64() / 5.).min(10.);
        let allowed = tokens >= 1.;
        *slot = (now, if allowed { tokens - 1. } else { tokens });
        allowed
    }
}
fn digest(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}
fn now() -> Result<i64, AuthError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .map_err(|_| AuthError::Unavailable)
}
#[async_trait]
impl Authenticator for SessionAuth {
    async fn authenticate(&self, token: &str) -> Result<Actor, AuthError> {
        if token.len() != 43
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(AuthError::Unauthorized);
        }
        self.store
            .auth_session_actor(&digest(token), now()?)
            .await
            .map_err(|_| AuthError::Unavailable)?
            .map(|(sub, username)| Actor { sub, username })
            .ok_or(AuthError::Unauthorized)
    }
}
#[derive(Clone)]
struct LoginState {
    auth: Arc<SessionAuth>,
    origin: String,
}
pub fn session_routes(auth: Arc<SessionAuth>, origin: String) -> Router {
    let state = LoginState {
        auth: auth.clone(),
        origin: origin.clone(),
    };
    let identity = get(|Extension(actor): Extension<Actor>| async move { Json(actor) });
    let private = Router::new()
        .route("/api/auth/session", identity.clone())
        .route("/api/auth/me", identity)
        .route("/api/auth/logout", post(logout))
        .with_state(state.clone());
    protected_router(private, auth, origin.clone())
        .merge(
            Router::new()
                .route("/api/auth/login", post(login))
                .with_state(state)
                .layer(DefaultBodyLimit::max(8 * 1024))
                .layer(middleware::from_fn(move |req: Request, next: Next| {
                    let origin = origin.clone();
                    async move {
                        if !write_headers(req.headers(), &origin) {
                            AuthError::Forbidden.into_response()
                        } else {
                            next.run(req).await
                        }
                    }
                })),
        )
        .layer(middleware::map_response(
            |mut response: Response| async move {
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                response
            },
        ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credentials {
    username: String,
    password: String,
}
async fn login(
    State(state): State<LoginState>,
    headers: HeaderMap,
    Json(input): Json<Credentials>,
) -> Result<Response, AuthError> {
    if input.username.is_empty()
        || input.username.len() > 256
        || input.password.is_empty()
        || input.password.len() > 1024
    {
        return Err(AuthError::Unauthorized);
    }
    if !state.auth.admit() {
        return Ok((
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, "5")],
            Json(serde_json::json!({"error":"login_rate_limited"})),
        )
            .into_response());
    }
    let permit = state
        .auth
        .permits
        .clone()
        .try_acquire_owned()
        .map_err(|_| AuthError::Unavailable)?;
    let record = state
        .auth
        .store
        .auth_credentials(&input.username)
        .await
        .map_err(|_| AuthError::Unavailable)?;
    let hash = record.as_ref().map(|(_, h)| h.clone());
    let verified = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        verify_password(&input.password, hash.as_deref())
    })
    .await
    .map_err(|_| AuthError::Unavailable)?;
    let (sub, hash) = record.filter(|_| verified).ok_or(AuthError::Unauthorized)?;
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| AuthError::Unavailable)?;
    let token = B64.encode(bytes);
    if !state
        .auth
        .store
        .auth_create_session(&sub, &hash, &digest(&token), now()? + TTL)
        .await
        .map_err(|_| AuthError::Unavailable)?
    {
        return Err(AuthError::Unauthorized);
    }
    Ok((
        [(
            header::SET_COOKIE,
            cookie(is_https_request(&state.origin, &headers), &token, TTL),
        )],
        Json(Actor {
            sub,
            username: input.username,
        }),
    )
        .into_response())
}
fn is_https_request(allowed_origin: &str, headers: &HeaderMap) -> bool {
    if allowed_origin != ANY_ORIGIN {
        return allowed_origin.starts_with("https://");
    }
    if single_header(headers, "origin").is_some_and(|v| v.starts_with("https://")) {
        return true;
    }
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
}
fn cookie(secure: bool, token: &str, age: i64) -> String {
    format!(
        "{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={age}{}",
        if secure { "; Secure" } else { "" }
    )
}
async fn logout(
    State(state): State<LoginState>,
    headers: HeaderMap,
) -> Result<Response, AuthError> {
    let token = session_cookie(&headers)?;
    state
        .auth
        .store
        .auth_revoke_session(&digest(&token))
        .await
        .map_err(|_| AuthError::Unavailable)?;
    Ok((
        StatusCode::NO_CONTENT,
        [(
            header::SET_COOKIE,
            cookie(is_https_request(&state.origin, &headers), "", 0),
        )],
    )
        .into_response())
}
fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => value.to_str().ok(),
        _ => None,
    }
}
fn exact(headers: &HeaderMap, name: &str, expected: &str) -> bool {
    let mut values = headers.get_all(name).iter();
    matches!((values.next(),values.next()),(Some(value),None) if value.as_bytes()==expected.as_bytes())
}
fn origin_allowed(headers: &HeaderMap, allowed_origin: &str) -> bool {
    if allowed_origin == ANY_ORIGIN {
        single_header(headers, "origin").is_some_and(|value| validate_exact_origin(value).is_ok())
    } else {
        exact(headers, "origin", allowed_origin)
    }
}
fn write_headers(headers: &HeaderMap, origin: &str) -> bool {
    origin_allowed(headers, origin) && exact(headers, "x-mcs-request", "1")
}
/// End long-lived streams after logout, expiry, reset, or storage failure, not only on reconnect.
#[derive(Clone)]
pub struct SocketSession {
    auth: Arc<dyn Authenticator>,
    token: String,
}
impl SocketSession {
    pub(crate) async fn valid_for(&self, subject:&str) -> bool {
        self.auth.authenticate(&self.token).await.is_ok_and(|actor| actor.sub==subject)
    }
    pub async fn guard(self, stream: impl Future<Output = ()>) {
        let revoked = async {
            loop {
                tokio::time::sleep(Duration::from_secs(15)).await;
                if self.auth.authenticate(&self.token).await.is_err() {
                    break;
                }
            }
        };
        tokio::select! {_=stream=>{},_=revoked=>{}}
    }
}

fn valid_cookie_value(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| matches!(c, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e))
}

pub(crate) fn session_cookie(headers: &HeaderMap) -> Result<String, AuthError> {
    let mut session = None;
    for value in headers.get_all(header::COOKIE) {
        let value = value.to_str().map_err(|_| AuthError::Unauthorized)?;
        for cookie in value.split(';') {
            if let Some((name, value)) = cookie.trim().split_once('=') {
                if name == COOKIE {
                    // Ambiguous duplicate session cookies fail closed.
                    if session.is_some() || !valid_cookie_value(value) {
                        return Err(AuthError::Unauthorized);
                    }
                    session = Some(value.to_owned());
                }
            }
        }
    }
    session.ok_or(AuthError::Unauthorized)
}

#[derive(Clone)]
pub struct AuthState {
    pub auth: Arc<dyn Authenticator>,
    pub allowed_origin: String,
}

/// Protects every route in this router, including future nested instance routes.
/// Merge public login and static routes *after* this call. Panics on invalid
/// origin (configuration must fail at startup, never silently disable CSRF).
pub fn protected_router(
    router: Router,
    auth: Arc<dyn Authenticator>,
    allowed_origin: String,
) -> Router {
    validate_origin(&allowed_origin).expect("invalid MCS allowed origin");
    router.layer(middleware::from_fn_with_state(
        AuthState {
            auth,
            allowed_origin,
        },
        require_auth,
    ))
}

pub async fn require_auth(
    State(state): State<AuthState>,
    mut request: Request,
    next: Next,
) -> Response {
    let session = match session_cookie(request.headers()) {
        Ok(session) => session,
        Err(error) => return error.into_response(),
    };
    let is_write = !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    let is_websocket = request
        .headers()
        .get(header::UPGRADE)
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket"));
    if (is_write && !write_headers(request.headers(), &state.allowed_origin))
        || (is_websocket && !origin_allowed(request.headers(), &state.allowed_origin))
    {
        return AuthError::Forbidden.into_response();
    }
    let actor = match state.auth.authenticate(&session).await {
        Ok(actor) => actor,
        Err(error) => return error.into_response(),
    };
    // Handlers must consume Extension<Actor>, never user-supplied identity headers.
    let untrusted: Vec<_> = request
        .headers()
        .keys()
        .filter(|name| name.as_str().starts_with("x-auth-"))
        .cloned()
        .collect();
    for name in untrusted {
        request.headers_mut().remove(name);
    }
    if is_websocket {
        request.extensions_mut().insert(SocketSession {
            auth: state.auth,
            token: session,
        });
    }
    request.extensions_mut().insert(actor);
    next.run(request).await
}

#[cfg(test)]
#[path = "auth/tests.rs"]
mod tests;
