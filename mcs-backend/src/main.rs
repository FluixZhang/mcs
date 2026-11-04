pub mod modpack;
pub mod jvm;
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
use std::net::SocketAddr;
use tower_http::trace::TraceLayer;
use tracing::{info, warn};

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

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,mcs_backend=debug".into()),
        )
        .init();

    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);

    let app = Router::new()
        // API 路由
        .route("/api/health", get(health_handler))
        .route("/api/instances", get(instances_handler))
        .route("/api/me", get(me_handler))
        // 静态文件与 SPA 兜底路由
        .fallback(static_or_spa_handler)
        .layer(TraceLayer::new_for_http());

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    info!("MCS Backend & Web starting on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("Failed to bind TCP listener");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("Server failed to run");
}

async fn health_handler() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        app: "mcs-backend",
        version: "0.1.0",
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
    let username = req
        .headers()
        .get("x-auth-username")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("admin");

    let user_id = req
        .headers()
        .get("x-auth-user-id")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("2");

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
    if path.starts_with("api/") {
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
                (header::CONTENT_TYPE, HeaderValue::from_str(mime.as_ref()).unwrap()),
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
                (header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8")),
                (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
            ],
            Body::from(index.data),
        )
            .into_response();
    }

    warn!("index.html missing from embedded assets!");
    (StatusCode::INTERNAL_SERVER_ERROR, "Frontend assets not loaded").into_response()
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("Shutting down MCS backend gracefully...");
}
