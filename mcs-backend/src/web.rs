use axum::{body::Body, extract::State, http::{header, HeaderValue, StatusCode, Uri}, response::{IntoResponse, Json, Response}, routing::get, Router};
use mcs_backend::{application::Application, auth::{self,SessionAuth}};
use rust_embed::RustEmbed;
use serde::Serialize;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tower_http::trace::TraceLayer;
use tracing::warn;

pub fn router(app: Arc<Application>, authenticator: Arc<SessionAuth>, origin: String) -> Router {
    let health_route = Router::new()
        .route("/api/health", get(health_handler))
        .with_state(app.clone());
    Router::new()
        .merge(auth::session_routes(authenticator.clone(), origin.clone()))
        .merge(health_route)
        .merge(auth::protected_router(
            mcs_backend::api_modpack::router(
                mcs_backend::api_modpack::ModpackApiState::new(app.config_store())
                    .with_server_versions(app.server_versions()),
            ),
            authenticator.clone(),
            origin.clone(),
        ))
        .merge(mcs_backend::api_server_metadata::router(app.clone(), authenticator.clone(), origin.clone()))
        .merge(mcs_backend::api::router(app.clone(), authenticator.clone(), origin.clone()))
        .merge(mcs_backend::api_catalog::router(app.config_store(), authenticator.clone(), origin.clone()))
        .merge(mcs_backend::api_imports::router(app.clone(), authenticator.clone(), origin.clone()))
        .merge(mcs_backend::api_ops::router(app.clone(), authenticator.clone(), origin.clone()))
        .merge(mcs_backend::api_metrics::router(app.clone(), authenticator.clone(), origin.clone()))
        .merge(mcs_backend::api_console::router(app.clone(), authenticator.clone(), origin.clone()))
        .merge(mcs_backend::api_messages::router(app.clone(), authenticator.clone(), origin.clone()))
        .merge(mcs_backend::api_bridge::router(app.clone(), authenticator.clone(), origin.clone()))
        .merge(mcs_backend::api_logs::router(app.clone(), authenticator.clone(), origin.clone()))
        .merge(mcs_backend::api_data::router(app.clone(), authenticator.clone(), origin.clone()))
        .merge(mcs_backend::api_properties::router(app.clone(), authenticator.clone(), origin.clone()))
        .merge(mcs_backend::api_mods::router(app.clone(), authenticator.clone(), origin.clone()))
        .merge(mcs_backend::api_instance_files::router(app.clone(), authenticator.clone(), origin.clone()))
        .merge(mcs_backend::api_scan_logs::router(app.clone(), authenticator.clone(), origin.clone()))
        .merge(mcs_backend::api_events::router(app, authenticator, origin))
        .fallback(static_or_spa_handler)
        .layer(TraceLayer::new_for_http())
}

#[derive(RustEmbed)]
#[folder = "../mcs-web/dist"]
struct WebAssets;

#[derive(Serialize)]
struct HealthChecks {
    database: &'static str,
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    app: &'static str,
    version: &'static str,
    checks: HealthChecks,
}

async fn check_sqlite(database_path: PathBuf) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = rusqlite::Connection::open_with_flags(&database_path, flags)
            .map_err(|error| error.to_string())?;
        conn.busy_timeout(Duration::from_secs(2))
            .map_err(|error| error.to_string())?;
        conn.query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get::<_, i64>(0))
            .map_err(|error| error.to_string())?;
        Ok(())
    })
    .await
    .map_err(|error| error.to_string())?
}

async fn health_handler(State(app): State<Arc<Application>>) -> (StatusCode, Json<HealthResponse>) {
    let db_path = app.config().database_path.clone();
    let db_ok = match check_sqlite(db_path).await {
        Ok(()) => true,
        Err(error) => {
            warn!(%error, "Health check failed: SQLite database unavailable");
            false
        }
    };
    let (status_code, status, database) = if db_ok {
        (StatusCode::OK, "ok", "ok")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "error", "error")
    };
    (
        status_code,
        Json(HealthResponse {
            status,
            app: env!("CARGO_PKG_NAME"),
            version: env!("CARGO_PKG_VERSION"),
            checks: HealthChecks { database },
        }),
    )
}

async fn static_or_spa_handler(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path == "api" || path.starts_with("api/") {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({"error":"not_found","message":"API route not found"}))).into_response();
    }
    let target_path = if path.is_empty() { "index.html" } else { path };
    if let Some(file) = WebAssets::get(target_path) {
        let mime = mime_guess::from_path(target_path).first_or_octet_stream();
        return (StatusCode::OK, [
            (header::CONTENT_TYPE, HeaderValue::from_str(mime.as_ref()).unwrap()),
            (header::CACHE_CONTROL, HeaderValue::from_static(if target_path.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" })),
        ], Body::from(file.data)).into_response();
    }
    if let Some(index) = WebAssets::get("index.html") {
        return (StatusCode::OK, [
            (header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
        ], Body::from(index.data)).into_response();
    }
    warn!("index.html missing from embedded assets!");
    (StatusCode::INTERNAL_SERVER_ERROR, "Frontend assets not loaded").into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn application_routes_require_a_session_and_allow_normal_users() {
        use mcs_backend::application::{ApplicationConfig, SqliteStore};
        use tower::ServiceExt;
        let temp = tempfile::tempdir().unwrap();
        let config = ApplicationConfig {
            database_path: temp.path().join("state/test.sqlite"),
            instances_root: temp.path().join("instances"),
            java_roots: vec![temp.path().join("java")],
        };
        std::fs::create_dir_all(&config.instances_root).unwrap();
        std::fs::create_dir_all(&config.java_roots[0]).unwrap();
        let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
        // No public account-management API: install a normal account in this disposable fixture.
        let hash = auth::hash_password("normal-access-fixture").unwrap();
        rusqlite::Connection::open(&config.database_path).unwrap().execute(
            "INSERT INTO users(id,username,password_hash,usertype) VALUES ('normal-id','local',?1,'normal')", [hash],
        ).unwrap();
        let app = Application::initialize(config, store.clone()).await.unwrap();
        let routes = router(app.clone(), Arc::new(SessionAuth::new(store)), "http://localhost:3000".into());
        for path in [
            "/api/modpacks/search", "/api/mc/versions", "/api/instances/test/messages/ws", "/api/tasks/stream",
            "/api/catalog/mods/capabilities?provider=modrinth",
            "/api/catalog/mods/filters?provider=curseforge",
            "/api/catalog/mods/search?provider=modrinth",
            "/api/catalog/mods/modrinth/abcd",
            "/api/catalog/mods/modrinth/abcd/versions",
            "/api/catalog/mods/modrinth/abcd/versions/xyz",
            "/api/catalog/assets/abcd",
        ] {
            let response = routes.clone().oneshot(axum::http::Request::builder()
                .uri(path).body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        }
        let health = routes.clone().oneshot(axum::http::Request::get("/api/health").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(health.status(),StatusCode::OK);
        // Use only the server-issued cookie, never a fixture identity header.
        let login = routes.clone().oneshot(axum::http::Request::post("/api/auth/login")
            .header(header::ORIGIN, "http://localhost:3000").header("x-mcs-request", "1")
            .header(header::CONTENT_TYPE,"application/json")
            .body(Body::from(r#"{"username":"local","password":"normal-access-fixture"}"#)).unwrap()).await.unwrap();
        assert_eq!(login.status(), StatusCode::OK);
        let cookie = login.headers()[header::SET_COOKIE].to_str().unwrap().split(';').next().unwrap();
        for path in ["/api/instances", "/api/health", "/api/auth/me"] {
            let response = routes.clone().oneshot(axum::http::Request::get(path).header(header::COOKIE,cookie).body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
        }
        let bad_socket = routes.clone().oneshot(axum::http::Request::get("/api/instances/test/messages/ws")
            .header(header::COOKIE,cookie).header(header::UPGRADE,"websocket").header(header::ORIGIN,"https://evil.example").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(bad_socket.status(),StatusCode::FORBIDDEN);
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn health_uses_package_metadata_and_checks_database() {
        use mcs_backend::application::{ApplicationConfig, SqliteStore};
        let temp = tempfile::tempdir().unwrap();
        let config = ApplicationConfig {
            database_path: temp.path().join("state/test.sqlite"),
            instances_root: temp.path().join("instances"),
            java_roots: vec![temp.path().join("java")],
        };
        std::fs::create_dir_all(&config.instances_root).unwrap();
        std::fs::create_dir_all(&config.java_roots[0]).unwrap();
        let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
        let app = Application::initialize(config, store).await.unwrap();

        let (status, Json(health)) = health_handler(State(app.clone())).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(health.status, "ok");
        assert_eq!(health.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(health.app, env!("CARGO_PKG_NAME"));
        assert_eq!(health.checks.database, "ok");

        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn health_returns_service_unavailable_when_database_is_unreachable() {
        use mcs_backend::application::{ApplicationConfig, SqliteStore};
        let temp = tempfile::tempdir().unwrap();
        let config = ApplicationConfig {
            database_path: temp.path().join("state/test.sqlite"),
            instances_root: temp.path().join("instances"),
            java_roots: vec![temp.path().join("java")],
        };
        std::fs::create_dir_all(&config.instances_root).unwrap();
        std::fs::create_dir_all(&config.java_roots[0]).unwrap();
        let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
        let app = Application::initialize(config.clone(), store).await.unwrap();

        // Missing database file must fail readiness check with 503.
        std::fs::remove_file(&config.database_path).unwrap();
        let (status, Json(health)) = health_handler(State(app.clone())).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(health.status, "error");
        assert_eq!(health.app, env!("CARGO_PKG_NAME"));
        assert_eq!(health.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(health.checks.database, "error");

        // Corrupted/non-SQLite file must also fail readiness check with 503.
        let _ = std::fs::remove_file(format!("{}-wal", config.database_path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", config.database_path.display()));
        std::fs::write(&config.database_path, vec![b'!'; 4096]).unwrap();
        let (status, Json(health)) = health_handler(State(app.clone())).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(health.status, "error");
        assert_eq!(health.checks.database, "error");

        app.shutdown().await.unwrap();
    }
    #[tokio::test]
    async fn unknown_api_does_not_return_spa() {
        for path in ["/api", "/api/", "/api/unknown"] {
            let response = static_or_spa_handler(path.parse().unwrap()).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        }
        assert_eq!(static_or_spa_handler("/apiary".parse().unwrap()).await.status(), StatusCode::OK);
    }
}
