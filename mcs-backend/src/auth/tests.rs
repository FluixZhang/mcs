use super::*;
use axum::{
    body::{to_bytes, Body},
    http::Request as HttpRequest,
};
use tower::ServiceExt;

const ORIGIN: &str = "https://mcs.example";
const PASSWORD: &str = "not-a-real-password";
fn request(
    method: &str,
    path: &str,
    cookie: Option<&str>,
    origin: Option<&str>,
    marker: bool,
    body: &str,
) -> HttpRequest<Body> {
    let mut builder = HttpRequest::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie)
    }
    if let Some(origin) = origin {
        builder = builder.header(header::ORIGIN, origin)
    }
    if marker {
        builder = builder.header("x-mcs-request", "1")
    }
    builder.body(Body::from(body.to_owned())).unwrap()
}
async fn send(router: &Router, req: HttpRequest<Body>) -> Response {
    router.clone().oneshot(req).await.unwrap()
}
fn credentials(username: &str, password: &str) -> String {
    serde_json::json!({"username":username,"password":password}).to_string()
}
#[tokio::test]
async fn local_login_cookie_identity_logout_and_reset() {
    let store = Arc::new(SqliteStore::open(":memory:").await.unwrap());
    store.init_admin("admin", PASSWORD).await.unwrap();
    let auth = Arc::new(SessionAuth::new(store.clone()));
    let router = session_routes(auth.clone(), ORIGIN.into());
    let login = |name, pwd| {
        request(
            "POST",
            "/api/auth/login",
            None,
            Some(ORIGIN),
            true,
            &credentials(name, pwd),
        )
    };
    let me = |cookie: Option<&str>| request("GET", "/api/auth/me", cookie, None, false, "");
    for bad in [None, Some("auth_session=admin"), Some("mcs_session=fake")] {
        assert_eq!(send(&router, me(bad)).await.status(), 401)
    }
    let mut responses = vec![];
    for (user, pwd) in [("admin", "wrong"), ("unknown", "wrong")] {
        let response = send(&router, login(user, pwd)).await;
        assert_eq!(response.status(), 401);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        responses.push(to_bytes(response.into_body(), 1024).await.unwrap());
    }
    assert_eq!(responses[0], responses[1]);
    let mut cookies = vec![];
    for _ in 0..2 {
        let response = send(&router, login("admin", PASSWORD)).await;
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(cookie.starts_with("mcs_session="));
        for attr in [
            "Path=/",
            "Max-Age=43200",
            "HttpOnly",
            "SameSite=Strict",
            "Secure",
        ] {
            assert!(cookie.split("; ").any(|p| p == attr))
        }
        assert!(!cookie.contains("Domain="));
        cookies.push(cookie.split(';').next().unwrap().to_owned());
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        let actor: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(actor["username"], "admin");
        assert!(!actor["sub"].as_str().unwrap().is_empty());
        assert_eq!(actor.as_object().unwrap().len(), 2);
        let mut req = me(cookies.last().map(String::as_str));
        req.headers_mut()
            .insert("x-auth-sub", "forged".parse().unwrap());
        assert_eq!(
            to_bytes(send(&router, req).await.into_body(), 1024)
                .await
                .unwrap(),
            body
        );
    }
    assert_ne!(cookies[0], cookies[1]);
    let duplicate = format!("{}; {}", cookies[0], cookies[1]);
    assert_eq!(send(&router, me(Some(&duplicate))).await.status(), 401);
    for (origin, marker) in [
        (None, true),
        (Some("https://elsewhere.example"), true),
        (Some(ORIGIN), false),
    ] {
        for path in ["/api/auth/login", "/api/auth/logout"] {
            assert_eq!(
                send(
                    &router,
                    request("POST", path, Some(&cookies[0]), origin, marker, "{}")
                )
                .await
                .status(),
                403
            );
        }
    }
    let logout = send(
        &router,
        request(
            "POST",
            "/api/auth/logout",
            Some(&cookies[0]),
            Some(ORIGIN),
            true,
            "",
        ),
    )
    .await;
    assert_eq!(logout.status(), 204);
    assert!(logout.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .contains("Max-Age=0"));
    assert_eq!(send(&router, me(Some(&cookies[0]))).await.status(), 401);
    assert_eq!(send(&router, me(Some(&cookies[1]))).await.status(), 200);
    store
        .reset_admin("admin", "different-password")
        .await
        .unwrap();
    assert_eq!(send(&router, me(Some(&cookies[1]))).await.status(), 401);
}
#[test]
fn validates_origin_and_salted_password_record() {
    for origin in [
        "",
        "null",
        "https://mcs.example/",
        "https://mcs.example/a",
        "ftp://mcs.example",
    ] {
        assert!(validate_origin(origin).is_err(), "{origin}");
    }
    assert!(validate_origin(ANY_ORIGIN).is_ok());
    assert!(validate_origin(ORIGIN).is_ok());
    assert!(!cookie(false, "abc", TTL).contains("Secure"));
    assert!(cookie(true, "abc", TTL).contains("Secure"));
    assert!(hash_password("short").is_err());
    let a = hash_password(PASSWORD).unwrap();
    let b = hash_password(PASSWORD).unwrap();
    assert_ne!(a, b);
    assert!(!a.contains(PASSWORD));
    assert!(verify_password(PASSWORD, Some(&a)));
    assert!(!verify_password(PASSWORD, Some("invalid")));
}
#[tokio::test]
async fn wildcard_origin_allows_any_http_or_https_origin_and_sets_secure_per_request() {
    let store = Arc::new(SqliteStore::open(":memory:").await.unwrap());
    store.init_admin("admin", PASSWORD).await.unwrap();
    let auth = Arc::new(SessionAuth::new(store.clone()));
    let router = session_routes(auth.clone(), ANY_ORIGIN.into());

    // Direct HTTP IP access: succeeds and omits Secure on Set-Cookie.
    let http_origin = "http://192.168.1.50:8080";
    let http_login = send(
        &router,
        request(
            "POST",
            "/api/auth/login",
            None,
            Some(http_origin),
            true,
            &credentials("admin", PASSWORD),
        ),
    )
    .await;
    assert_eq!(http_login.status(), 200);
    let http_set_cookie = http_login.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(!http_set_cookie.contains("Secure"));
    assert!(http_set_cookie.contains("HttpOnly"));
    assert!(http_set_cookie.contains("SameSite=Strict"));
    let http_cookie = http_set_cookie.split(';').next().unwrap().to_owned();

    // Arbitrary HTTPS domain access: succeeds and sets Secure on Set-Cookie.
    let https_origin = "https://mc.other.example";
    let https_login = send(
        &router,
        request(
            "POST",
            "/api/auth/login",
            None,
            Some(https_origin),
            true,
            &credentials("admin", PASSWORD),
        ),
    )
    .await;
    assert_eq!(https_login.status(), 200);
    assert!(https_login.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .contains("Secure"));

    // Missing/null Origin or missing X-MCS-Request header is still rejected.
    for (origin, marker) in [
        (None, true),
        (Some("null"), true),
        (Some(http_origin), false),
    ] {
        assert_eq!(
            send(
                &router,
                request("POST", "/api/auth/logout", Some(&http_cookie), origin, marker, "")
            )
            .await
            .status(),
            403
        );
    }

    // Logout over HTTP clears cookie without Secure flag.
    let logout = send(
        &router,
        request(
            "POST",
            "/api/auth/logout",
            Some(&http_cookie),
            Some(http_origin),
            true,
            "",
        ),
    )
    .await;
    assert_eq!(logout.status(), 204);
    let clear = logout.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(clear.contains("Max-Age=0"));
    assert!(!clear.contains("Secure"));
}
#[tokio::test(start_paused = true)]
async fn socket_session_drops_stream_when_revoked() {
    struct Revoked;
    #[async_trait]
    impl Authenticator for Revoked {
        async fn authenticate(&self, _: &str) -> Result<Actor, AuthError> {
            Err(AuthError::Unauthorized)
        }
    }
    let state = SocketSession {
        auth: Arc::new(Revoked),
        token: "fixture".into(),
    };
    tokio::time::timeout(Duration::from_secs(16), state.guard(std::future::pending()))
        .await
        .unwrap();
}
