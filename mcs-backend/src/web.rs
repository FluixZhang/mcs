use axum::{
    body::Body,
    extract::Request,
    http::{header, HeaderValue, StatusCode, Uri},
    response::{IntoResponse, Json, Response},
    routing::get,
    Router,
};
use rust_embed::RustEmbed;
use serde::Serialize;
use tower_http::trace::TraceLayer;
use tracing::warn;

pub fn router() -> Router {
    Router::new()
        // API 路由
        .route("/api/health", get(health_handler))
        .route("/api/instances", get(instances_handler))
        .route("/api/me", get(me_handler))
        // 静态文件与 SPA 兜底路由
        .fallback(static_or_spa_handler)
        .layer(TraceLayer::new_for_http())
}

#[derive(RustEmbed)]
#[folder = "../mcs-web/dist"]
struct WebAssets;

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    app: &'static str,
    version: &'static str,
}

#[derive(Serialize)]
struct InstanceDto {
    id: &'static str,
    name: &'static str,
    loader: &'static str,
    mc_version: &'static str,
    status: &'static str,
    tps: f64,
    mspt: f64,
}

async fn health_handler() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        app: env!("CARGO_PKG_NAME"),
        version: env!("CARGO_PKG_VERSION"),
    })
}

async fn instances_handler() -> Json<Vec<InstanceDto>> {
    Json(vec![
        InstanceDto {
            id: "neoforge-1.20.4-s1",
            name: "NeoForge 1.20.4 - 生存一服 (主服)",
            loader: "NeoForge",
            mc_version: "1.20.4",
            status: "RUNNING",
            tps: 20.0,
            mspt: 14.2,
        },
        InstanceDto {
            id: "neoforge-1.20.1-create",
            name: "NeoForge 1.20.1 - 机械动力科技服",
            loader: "NeoForge",
            mc_version: "1.20.1",
            status: "STOPPED",
            tps: 0.0,
            mspt: 0.0,
        },
    ])
}

async fn me_handler(req: Request) -> Response {
    // 从网关透传的身份头中读取 (来自 Nginx auth_request)
    let identity_header = |name| {
        req.headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .filter(|value| !value.trim().is_empty())
    };
    let (Some(username), Some(user_id)) = (
        identity_header("x-auth-username"),
        identity_header("x-auth-user-id"),
    ) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        )
            .into_response();
    };

    Json(serde_json::json!({
        "authenticated": true,
        "username": username,
        "user_id": user_id,
        "role": "admin",
        "app": "mcs"
    }))
    .into_response()
}

// 静态文件与 SPA 路由处理器
async fn static_or_spa_handler(uri: Uri) -> impl IntoResponse {
    let path = uri.path().trim_start_matches('/');

    // 1. 如果请求以 api/ 开头且未被路由捕获，返回 404 JSON
    if path == "api" || path.starts_with("api/") {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "application/json")],
            r#"{"error":"not_found","message":"API route not found"}"#,
        )
            .into_response();
    }

    // 2. 尝试从内嵌静态资源中读取对应文件
    let target_path = if path.is_empty() { "index.html" } else { path };

    if let Some(file) = WebAssets::get(target_path) {
        let mime = mime_guess::from_path(target_path).first_or_octet_stream();
        return (
            StatusCode::OK,
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_str(mime.as_ref()).unwrap(),
                ),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static(if target_path.starts_with("assets/") {
                        "public, max-age=31536000, immutable"
                    } else {
                        "no-cache"
                    }),
                ),
            ],
            Body::from(file.data),
        )
            .into_response();
    }

    // 3. 其它所有非文件路径回退到 index.html (SPA Fallback)
    if let Some(index) = WebAssets::get("index.html") {
        return (
            StatusCode::OK,
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/html; charset=utf-8"),
                ),
                (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
            ],
            Body::from(index.data),
        )
            .into_response();
    }

    warn!("index.html missing from embedded assets!");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Frontend assets not loaded",
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use serde_json::{json, Value};

    async fn json_body(response: Response) -> Value {
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn identity_requires_both_nonempty_headers() {
        for (username, user_id) in [
            (None, None),
            (Some("alice"), None),
            (None, Some("42")),
            (Some(""), Some("42")),
            (Some("alice"), Some("")),
            (Some(" \t"), Some("42")),
            (Some("alice"), Some(" \t")),
        ] {
            let mut req = Request::new(Body::empty());
            if let Some(value) = username {
                req.headers_mut()
                    .insert("x-auth-username", value.parse().unwrap());
            }
            if let Some(value) = user_id {
                req.headers_mut()
                    .insert("x-auth-user-id", value.parse().unwrap());
            }
            let response = me_handler(req).await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(json_body(response).await, json!({"error": "unauthorized"}));
        }
        for invalid_header in ["x-auth-username", "x-auth-user-id"] {
            let mut req = Request::new(Body::empty());
            req.headers_mut()
                .insert("x-auth-username", HeaderValue::from_static("alice"));
            req.headers_mut()
                .insert("x-auth-user-id", HeaderValue::from_static("42"));
            req.headers_mut()
                .insert(invalid_header, HeaderValue::from_bytes(&[0xff]).unwrap());
            assert_eq!(me_handler(req).await.status(), StatusCode::UNAUTHORIZED);
        }
    }

    #[tokio::test]
    async fn valid_gateway_identity_preserves_response_shape() {
        let req = Request::builder()
            .header("x-auth-username", "alice")
            .header("x-auth-user-id", "42")
            .body(Body::empty())
            .unwrap();
        let response = me_handler(req).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            json_body(response).await,
            json!({
                "authenticated": true,
                "username": "alice",
                "user_id": "42",
                "role": "admin",
                "app": "mcs"
            })
        );
    }

    #[tokio::test]
    async fn router_health_and_unknown_api_boundary() {
        // Exercise the actual router without adding a tower dev dependency.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, router()).await.unwrap() });
        struct Server(tokio::task::JoinHandle<()>);
        impl Drop for Server {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let _server = Server(task);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{addr}");
        let health = client
            .get(format!("{base}/api/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::OK);
        assert_eq!(
            health.json::<Value>().await.unwrap(),
            json!({
                "status": "ok",
                "app": env!("CARGO_PKG_NAME"),
                "version": env!("CARGO_PKG_VERSION")
            })
        );
        for path in [
            "/api",
            "/api?test=1",
            "/api/",
            "/api/missing",
            "/api/missing/nested",
        ] {
            let response = client.get(format!("{base}{path}")).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
            assert_eq!(
                response.json::<Value>().await.unwrap(),
                json!({
                    "error": "not_found", "message": "API route not found"
                })
            );
        }
        for path in ["/", "/instances/example", "/apiary", "/api-other"] {
            let response = client.get(format!("{base}{path}")).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert!(response.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/html"));
        }
        assert_eq!(
            client
                .get(format!("{base}/api/me"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
}
