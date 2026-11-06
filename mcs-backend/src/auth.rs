//! Online, application-scoped session authorization. No identity headers or local cache.
//!
//! Mount only protected routes with `protected_router`, then merge public routes.
//! Configuration is required at startup: MCS_AUTH_VERIFY_URL, MCS_AUTH_CLIENT_ID,
//! MCS_ALLOWED_ORIGIN. Call `AuthConfig::from_env()` and `SessionAuth::new()` before
//! binding the listener, propagating errors. JSON handlers must use `axum::Json`.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_CONCURRENT: usize = 32;
const MAX_RESPONSE_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct AuthConfig {
    pub verify_url: String,
    pub client_id: String,
    pub allowed_origin: String,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(&'static str);

impl AuthConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        let required = |key| {
            std::env::var(key).map_err(|_| ConfigError("missing required auth configuration"))
        };
        let config = Self {
            verify_url: required("MCS_AUTH_VERIFY_URL")?,
            client_id: required("MCS_AUTH_CLIENT_ID")?,
            allowed_origin: required("MCS_ALLOWED_ORIGIN")?,
        };
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let url = reqwest::Url::parse(&self.verify_url)
            .map_err(|_| ConfigError("invalid auth verification URL"))?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(ConfigError(
                "auth URL must be http(s), without credentials, query or fragment",
            ));
        }
        // `auth` selects global roles in mini-auth, never permit that scope.
        if self.client_id.trim().is_empty()
            || self.client_id.trim() != self.client_id
            || self.client_id == "auth"
            || HeaderValue::from_str(&self.client_id).is_err()
        {
            return Err(ConfigError("invalid application-scoped auth client ID"));
        }
        validate_origin(&self.allowed_origin)
    }
}

fn validate_origin(origin: &str) -> Result<(), ConfigError> {
    let url = reqwest::Url::parse(origin).map_err(|_| ConfigError("invalid allowed origin"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || url.origin().ascii_serialization() != origin
        || HeaderValue::from_str(origin).is_err()
    {
        return Err(ConfigError(
            "allowed origin must be an exact http(s) origin without a path",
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

/// Implementations must perform application-scoped admin authorization, not only login.
/// `session` is the value of auth_session only; never log or persist it.
#[async_trait]
pub trait Authenticator: Send + Sync {
    async fn authenticate(&self, session: &str) -> Result<Actor, AuthError>;
}
pub use Authenticator as AuthService;

pub struct SessionAuth {
    client: reqwest::Client,
    verify_url: String,
    client_id: HeaderValue,
    permits: Semaphore,
    timeout: Duration,
}

impl SessionAuth {
    pub fn new(config: AuthConfig) -> Result<Self, ConfigError> {
        Self::with_limits(config, REQUEST_TIMEOUT, MAX_CONCURRENT)
    }

    /// Explicit trusted startup limits, also useful for deterministic tests.
    pub fn with_limits(
        config: AuthConfig,
        timeout: Duration,
        concurrency: usize,
    ) -> Result<Self, ConfigError> {
        config.validate()?;
        if timeout.is_zero() || concurrency == 0 {
            return Err(ConfigError("auth timeout and concurrency must be positive"));
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(timeout)
            .connect_timeout(timeout)
            .build()
            .map_err(|_| ConfigError("cannot build auth HTTP client"))?;
        Ok(Self {
            client,
            verify_url: config.verify_url,
            client_id: HeaderValue::from_str(&config.client_id)
                .map_err(|_| ConfigError("invalid client ID"))?,
            permits: Semaphore::new(concurrency),
            timeout,
        })
    }

    async fn verify(&self, session: &str) -> Result<Actor, AuthError> {
        if !valid_cookie_value(session) {
            return Err(AuthError::Unauthorized);
        }
        let _permit = self
            .permits
            .try_acquire()
            .map_err(|_| AuthError::Unavailable)?;
        let mut response = self
            .client
            .get(&self.verify_url)
            .header(header::COOKIE, format!("auth_session={session}"))
            .header("X-App-Client-ID", self.client_id.clone())
            .send()
            .await
            .map_err(|_| AuthError::Unavailable)?;
        match response.status() {
            StatusCode::UNAUTHORIZED => return Err(AuthError::Unauthorized),
            StatusCode::FORBIDDEN => return Err(AuthError::Forbidden),
            StatusCode::OK => {}
            _ => return Err(AuthError::Unavailable),
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| AuthError::Unavailable)? {
            if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err(AuthError::Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        let result: VerifyResponse =
            serde_json::from_slice(&bytes).map_err(|_| AuthError::Unavailable)?;
        if !result.valid || result.sub.trim().is_empty() {
            return Err(AuthError::Unauthorized);
        }
        if !result
            .roles
            .unwrap_or_default()
            .iter()
            .any(|role| role == "admin")
        {
            return Err(AuthError::Forbidden);
        }
        Ok(Actor {
            sub: result.sub,
            username: result.username,
        })
    }
}

#[derive(Deserialize)]
struct VerifyResponse {
    valid: bool,
    sub: String,
    username: String,
    // Go serializes a nil []string as null. Both null and absent roles deny access.
    roles: Option<Vec<String>>,
}

#[async_trait]
impl Authenticator for SessionAuth {
    async fn authenticate(&self, session: &str) -> Result<Actor, AuthError> {
        tokio::time::timeout(self.timeout, self.verify(session))
            .await
            .unwrap_or(Err(AuthError::Unavailable))
    }
}

fn valid_cookie_value(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| matches!(c, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e))
}

fn session_cookie(headers: &HeaderMap) -> Result<String, AuthError> {
    let mut session = None;
    for value in headers.get_all(header::COOKIE) {
        let value = value.to_str().map_err(|_| AuthError::Unauthorized)?;
        for cookie in value.split(';') {
            if let Some((name, value)) = cookie.trim().split_once('=') {
                if name == "auth_session" {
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
/// Merge public /api/health and static routes *after* this call. Panics on invalid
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
    let csrf_rejected = {
        let exact_header = |name: &str, expected: &str| {
            let mut values = request.headers().get_all(name).iter();
            matches!((values.next(), values.next()), (Some(value), None) if value.as_bytes() == expected.as_bytes())
        };
        ((is_write || is_websocket) && !exact_header("origin", &state.allowed_origin))
            || (is_write && !exact_header("x-mcs-request", "1"))
    };
    if csrf_rejected {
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
    request.extensions_mut().insert(actor);
    next.run(request).await
}

#[cfg(test)]
#[path = "auth/tests.rs"]
mod tests;
