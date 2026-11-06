use super::*;
use axum::{extract::Extension, routing::get};
use std::sync::atomic::{AtomicUsize, Ordering};

async fn serve(router: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (format!("http://{address}"), task)
}
fn config(url: String) -> AuthConfig {
    AuthConfig {
        verify_url: url,
        client_id: "mcs".into(),
        allowed_origin: "https://mcs.example.com".into(),
    }
}
fn success() -> serde_json::Value {
    serde_json::json!({"valid":true,"sub":"42","username":"alice","roles":["admin"]})
}

#[tokio::test]
async fn cookie_isolation_and_identity_spoofing() {
    let hits = Arc::new(AtomicUsize::new(0));
    let observed = hits.clone();
    let (upstream, upstream_task) = serve(Router::new().route(
        "/verify",
        get(move |headers: HeaderMap| {
            let observed = observed.clone();
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
                assert_eq!(headers[header::COOKIE], "auth_session=secret");
                assert_eq!(headers["x-app-client-id"], "mcs");
                assert!(!headers.contains_key("x-auth-username"));
                assert!(!headers.contains_key("x-forwarded-host"));
                Json(success())
            }
        }),
    ))
    .await;
    let auth = Arc::new(SessionAuth::new(config(format!("{upstream}/verify"))).unwrap());
    let router = protected_router(
        Router::new().route(
            "/api/me",
            get(
                |Extension(actor): Extension<Actor>, headers: HeaderMap| async move {
                    assert!(!headers.contains_key("x-auth-username"));
                    Json(actor)
                },
            ),
        ),
        auth,
        "https://mcs.example.com".into(),
    );
    let (base, task) = serve(router).await;
    let client = reqwest::Client::new();
    let missing = client
        .get(format!("{base}/api/me"))
        .header("x-auth-username", "admin")
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    let response = client
        .get(format!("{base}/api/me"))
        .header(
            header::COOKIE,
            "tracking=private; auth_session=secret; other=private",
        )
        .header("x-auth-username", "forged")
        .header("x-app-client-id", "auth")
        .header("x-forwarded-host", "evil.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap()["sub"],
        "42"
    );
    let duplicate = client
        .get(format!("{base}/api/me"))
        .header(header::COOKIE, "auth_session=one; auth_session=two")
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    task.abort();
    upstream_task.abort();
}

#[tokio::test]
async fn upstream_denials_malformed_responses_and_redirects_fail_closed() {
    let cases = [
        (401, "{}".to_owned(), AuthError::Unauthorized),
        (403, "{}".to_owned(), AuthError::Forbidden),
        (500, "{}".to_owned(), AuthError::Unavailable),
        (302, "{}".to_owned(), AuthError::Unavailable),
        (200, "not json".to_owned(), AuthError::Unavailable),
        (
            200,
            r#"{"valid":true,"sub":42,"username":"x","roles":["admin"]}"#.into(),
            AuthError::Unavailable,
        ),
        (
            200,
            r#"{"valid":false,"sub":"42","username":"x","roles":["admin"]}"#.into(),
            AuthError::Unauthorized,
        ),
        (
            200,
            r#"{"valid":true,"sub":" ","username":"x","roles":["admin"]}"#.into(),
            AuthError::Unauthorized,
        ),
        (
            200,
            r#"{"valid":true,"sub":"42","username":"x","roles":null,"isAdmin":true}"#.into(),
            AuthError::Forbidden,
        ),
        (
            200,
            r#"{"valid":true,"sub":"42","username":"x","roles":["viewer"],"isAdmin":true}"#.into(),
            AuthError::Forbidden,
        ),
    ];
    for (status, body, expected) in cases {
        let (url, task) = serve(Router::new().route(
            "/",
            get(move || {
                let body = body.clone();
                async move {
                    (
                        StatusCode::from_u16(status).unwrap(),
                        [(header::LOCATION, "/")],
                        body,
                    )
                }
            }),
        ))
        .await;
        let auth = SessionAuth::new(config(url)).unwrap();
        assert_eq!(auth.authenticate("secret").await, Err(expected));
        task.abort();
    }
}

#[tokio::test]
async fn timeout_and_concurrency_limit() {
    let (url, task) = serve(Router::new().route(
        "/",
        get(|| async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            Json(success())
        }),
    ))
    .await;
    let auth = SessionAuth::with_limits(config(url), Duration::from_millis(40), 1).unwrap();
    // Occupying all slots must reject immediately, not queue without a bound.
    let permit = auth.permits.acquire().await.unwrap();
    assert_eq!(
        auth.authenticate("secret").await,
        Err(AuthError::Unavailable)
    );
    drop(permit);
    assert_eq!(
        auth.authenticate("secret").await,
        Err(AuthError::Unavailable)
    );
    task.abort();
}

#[tokio::test]
async fn writes_require_exact_origin_and_marker_and_json_extractor() {
    let (upstream, upstream_task) =
        serve(Router::new().route("/", get(|| async { Json(success()) }))).await;
    let auth = Arc::new(SessionAuth::new(config(upstream)).unwrap());
    let router = protected_router(
        Router::new().route(
            "/api/instances",
            get(|| async { "ok" }).post(|Json(_): Json<serde_json::Value>| async { "ok" }),
        ),
        auth,
        "https://mcs.example.com".into(),
    );
    let (url, task) = serve(router).await;
    let client = reqwest::Client::new();
    for (origin, marker, expected) in [
        (None, None, StatusCode::FORBIDDEN),
        (
            Some("https://evil.example.com"),
            Some("1"),
            StatusCode::FORBIDDEN,
        ),
        (
            Some("https://mcs.example.com/"),
            Some("1"),
            StatusCode::FORBIDDEN,
        ),
        (Some("https://mcs.example.com"), None, StatusCode::FORBIDDEN),
        (
            Some("https://mcs.example.com"),
            Some("true"),
            StatusCode::FORBIDDEN,
        ),
        (Some("https://mcs.example.com"), Some("1"), StatusCode::OK),
    ] {
        let mut request = client
            .post(format!("{url}/api/instances"))
            .header(header::COOKIE, "auth_session=secret")
            .json(&serde_json::json!({}));
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        if let Some(marker) = marker {
            request = request.header("x-mcs-request", marker);
        }
        assert_eq!(request.send().await.unwrap().status(), expected);
    }
    let response = client
        .post(format!("{url}/api/instances"))
        .header(header::COOKIE, "auth_session=secret")
        .header(header::ORIGIN, "https://mcs.example.com")
        .header("x-mcs-request", "1")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let response = client
        .get(format!("{url}/api/instances"))
        .header(header::COOKIE, "auth_session=secret")
        .header(header::UPGRADE, "websocket")
        .header(header::ORIGIN, "https://evil.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    task.abort();
    upstream_task.abort();
}

#[test]
fn trusted_configuration_is_validated() {
    for url in [
        "http://auth/verify?client_id=auth",
        "http://user:pass@auth/verify",
        "file:///verify",
    ] {
        assert!(config(url.into()).validate().is_err());
    }
    let mut c = config("http://auth/verify".into());
    c.client_id = "auth".into();
    assert!(c.validate().is_err());
    c.client_id = "mcs".into();
    for origin in [
        "",
        "null",
        "*",
        "https://mcs.example.com/",
        "https://mcs.example.com/path",
    ] {
        c.allowed_origin = origin.into();
        assert!(c.validate().is_err());
    }
}
