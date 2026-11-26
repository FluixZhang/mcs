//! Protected managed-bridge lifecycle API for a single instance, plus the
//! protected bridge-artifact store browser.
//!
//! All routes are mounted behind [`crate::auth::protected_router`]:
//!
//! * `GET    /api/instances/:id/bridge` — read-only lifecycle status.
//! * `POST   /api/instances/:id/bridge` — install/update the managed bridge.
//! * `DELETE /api/instances/:id/bridge` — remove the managed bridge.
//! * `GET    /api/bridge/artifacts` — list the private artifact store.
//! * `DELETE /api/bridge/artifacts/:artifact_id` — remove one stored artifact.
//!
//! POST and DELETE are writes, so the shared middleware also requires the exact
//! `Origin` and `X-MCS-Request: 1` CSRF pair. An incompatible instance is
//! reported as `422` carrying the status view's reason so the client learns why,
//! never a fabricated success. `404` is reserved for an unknown instance and
//! `409` for an instance that is not stopped. The artifact-store routes use the
//! distinct `/api/bridge/artifacts` prefix and can never be confused with
//! `DELETE /api/instances/:id/bridge`.
use crate::application::{AppError, Application, BridgeStatusView};
use crate::auth::{self, Authenticator};
use crate::bridge::artifact::{safe_artifact_id, BridgeArtifactManifest, BridgeInstallReceipt};
use axum::{
    extract::{DefaultBodyLimit, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get},
    Json, Router,
};
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;

/// Bridge lifecycle bodies are tiny; keep the default small.
const JSON_BODY_LIMIT: usize = 64 * 1024;

struct BridgeState {
    app: Arc<Application>,
}

/// A structured API error: a stable machine code plus a human-readable message.
struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({"error": self.code, "message": self.message})),
        )
            .into_response()
    }
}

fn from_app_error(error: AppError) -> ApiError {
    match error {
        AppError::NotFound => ApiError {
            status: StatusCode::NOT_FOUND,
            code: "not_found",
            message: "Instance not found".into(),
        },
        AppError::Conflict(message) => ApiError {
            status: StatusCode::CONFLICT,
            code: "state_conflict",
            message,
        },
        AppError::Invalid(message) => ApiError {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            code: "incompatible_bridge",
            message,
        },
        AppError::Preflight(_) => ApiError {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            code: "preflight_failed",
            message: "Preflight checks failed".into(),
        },
        AppError::Unavailable => ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "application_unavailable",
            message: "Application storage or supervision unavailable".into(),
        },
    }
}

async fn recommendations(State(state): State<Arc<BridgeState>>, Path(id): Path<String>) -> Result<Json<serde_json::Value>, ApiError> {
    let (artifacts, mc_policy) = state.app.bridge_recommendations(&id).await.map_err(from_app_error)?;
    Ok(Json(json!({"artifacts": artifacts, "mc_policy": mc_policy})))
}

async fn get_bridge(
    State(state): State<Arc<BridgeState>>,
    Path(id): Path<String>,
) -> Result<Json<BridgeStatusView>, ApiError> {
    Ok(Json(state.app.bridge_status(&id).await.map_err(from_app_error)?))
}

#[derive(serde::Deserialize, Default)]
struct PostBridgeBody {
    #[serde(default)]
    artifact_id: Option<String>,
}

async fn post_bridge(
    State(state): State<Arc<BridgeState>>,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<Json<BridgeInstallReceipt>, ApiError> {
    let parsed: PostBridgeBody = if body.is_empty() {
        PostBridgeBody::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| ApiError {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_request",
            message: "Invalid JSON body".into(),
        })?
    };
    let artifact_id = parsed.artifact_id.as_deref().map(str::trim)
        .filter(|s| !s.is_empty()).map(str::to_owned);
    let selected = artifact_id.clone();
    let app = state.app.clone();
    let instance_id = id.clone();
    let install_result = tokio::spawn(async move {
        app.get(&instance_id).await?;
        let mut operation = crate::short_operation::ShortOperation::begin(&app, &instance_id, "bridge_install").await?;
        let result = match selected.as_deref() {
            Some(chosen) => app.install_bridge_artifact_with_operation(&instance_id, chosen, Some(&mut operation)).await,
            None => app.install_bridge_with_operation(&instance_id, Some(&mut operation)).await,
        };
        let outcome = match &result {
            Ok(receipt) => crate::short_operation::Outcome::succeeded(json!({
                "selection": if selected.is_some() { "explicit" } else { "preferred" },
                "artifact_id": receipt.artifact_id, "bridge_version": receipt.bridge_version,
            })),
            Err(AppError::Invalid(_)) => crate::short_operation::Outcome::failed(
                if selected.is_some() { "bridge_selection_rejected" } else { "bridge_incompatible" },
                json!({"http_status": 422}),
            ),
            Err(error) => crate::short_operation::Outcome::app_error(error),
        };
        operation.finish(&app, outcome).await;
        result
    }).await.map_err(|_| from_app_error(AppError::Unavailable))?;
    match install_result {
        Ok(receipt) => Ok(Json(receipt)),
        // An incompatible instance is reported with the status view's reason
        // rather than the opaque install error. Other failures keep their own
        // status (409/404/503) and are never rewritten as a 422.
        Err(error @ AppError::Invalid(_)) => {
            if artifact_id.is_none() {
                if let Ok(view) = state.app.bridge_status(&id).await {
                    if !view.compatible {
                        return Err(ApiError {
                            status: StatusCode::UNPROCESSABLE_ENTITY,
                            code: "incompatible_bridge",
                            message: view.reason.unwrap_or_else(|| error.to_string()),
                        });
                    }
                }
            }
            Err(from_app_error(error))
        }
        Err(error) => Err(from_app_error(error)),
    }
}

async fn delete_bridge(
    State(state): State<Arc<BridgeState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let removed = tokio::spawn(async move {
        state.app.get(&id).await?;
        let mut operation = crate::short_operation::ShortOperation::begin(&state.app, &id, "bridge_uninstall").await?;
        let observed_before = state.app.bridge_status(&id).await.ok();
        let result = state.app.uninstall_bridge_with_operation(&id, Some(&mut operation)).await;
        let outcome = match &result {
            Ok(removed) => crate::short_operation::Outcome::succeeded(json!({
                "removed": removed,
                "observed_before": observed_before.as_ref().map(|view| json!({"artifact_id": view.artifact_id, "bridge_version": view.bridge_version})),
            })),
            Err(AppError::Invalid(_)) => crate::short_operation::Outcome::failed("bridge_uninstall_rejected", json!({"http_status": 422})),
            Err(error) => crate::short_operation::Outcome::app_error(error),
        };
        operation.finish(&state.app, outcome).await;
        result
    }).await.map_err(|_| from_app_error(AppError::Unavailable))?.map_err(from_app_error)?;
    Ok(Json(json!({"removed": removed})))
}

/// Stable JSON projection of a stored manifest for the artifact browser. Mirrors
/// [`BridgeArtifactManifest`] without the internal `schema` field.
#[derive(Serialize)]
struct BridgeArtifactView {
    verification_required: bool,
    artifact_id: String,
    bridge_version: String,
    protocol: u32,
    loader: String,
    mc_versions: Vec<String>,
    loader_versions: Vec<String>,
    java_major: u32,
    sha256: String,
    size: u64,
    file: String,
}

impl From<BridgeArtifactManifest> for BridgeArtifactView {
    fn from(manifest: BridgeArtifactManifest) -> Self {
        Self {
            verification_required: manifest.validation_only(),
            artifact_id: manifest.artifact_id,
            bridge_version: manifest.bridge_version,
            protocol: manifest.protocol,
            loader: manifest.loader,
            mc_versions: manifest.mc_versions,
            loader_versions: manifest.loader_versions,
            java_major: manifest.java_major,
            sha256: manifest.sha256,
            size: manifest.size,
            file: manifest.file,
        }
    }
}

#[derive(Default, serde::Deserialize)]
struct CatalogQuery {
    #[serde(default)]
    inventory: bool,
}

/// The install picker omits completely superseded packages. Administrative
/// inventory (including rollback packages) remains available with ?inventory=true.
async fn list_artifacts(
    State(state): State<Arc<BridgeState>>,
    axum::extract::Query(query): axum::extract::Query<CatalogQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let all = state.app.list_bridge_artifacts().await.map_err(from_app_error)?;
    let listed = if query.inventory { all } else { crate::bridge::artifact::installation_catalog(all) };
    let artifacts: Vec<BridgeArtifactView> = listed.into_iter()
        .map(BridgeArtifactView::from)
        .collect();
    Ok(Json(json!({"artifacts": artifacts})))
}

/// `DELETE /api/bridge/artifacts/:artifact_id` — remove one stored artifact.
/// An unsafe id is a `400`; a well-formed but absent id is an idempotent
/// `200 {"removed": false}`.
async fn delete_artifact(
    State(state): State<Arc<BridgeState>>,
    Path(artifact_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // Reject a path, `..` or empty id before it can reach the store, using the
    // exact `safe_token` rule manifest validation enforces.
    if !safe_artifact_id(&artifact_id) {
        return Err(ApiError {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_artifact_id",
            message: "Invalid bridge artifact id".into(),
        });
    }
    let removed = state
        .app
        .remove_bridge_artifact(&artifact_id)
        .await
        .map_err(from_app_error)?;
    Ok(Json(json!({"removed": removed})))
}

/// Build the protected managed-bridge router. The parent router mounts this.
pub fn router(app: Arc<Application>, authenticator: Arc<dyn Authenticator>, origin: String) -> Router {
    let state = Arc::new(BridgeState { app });
    let routes = Router::new()
        .route(
            "/api/instances/:id/bridge",
            get(get_bridge).post(post_bridge).delete(delete_bridge),
        )
        .route("/api/instances/:id/bridge/recommendations", get(recommendations))
        .route("/api/bridge/artifacts", get(list_artifacts))
        .route("/api/bridge/artifacts/:artifact_id", delete(delete_artifact))
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
        .with_state(state);
    auth::protected_router(routes, authenticator, origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{ApplicationConfig, ProcessInspector, SqliteStore};
    use crate::auth::{Actor, AuthError};
    use std::sync::Arc;

    struct NoopInspector;
    impl ProcessInspector for NoopInspector {
        fn ensure_stopped(&self, _: &std::path::Path) -> Result<(), AppError> {
            Ok(())
        }
        fn identity(&self, _: u32) -> Option<String> {
            None
        }
    }

    async fn empty_application() -> (Arc<Application>, tempfile::TempDir) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let instances_root = root.join("instances");
        let java_root = root.join("java");
        std::fs::create_dir_all(&instances_root).unwrap();
        std::fs::create_dir_all(&java_root).unwrap();
        let config = ApplicationConfig {
            database_path: root.join("state/db.sqlite"),
            instances_root,
            java_roots: vec![java_root],
        };
        let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
        let app = Application::initialize_with_inspector(config, store, Arc::new(NoopInspector))
            .await
            .unwrap();
        (app, temp)
    }

    struct StubAuth;
    #[async_trait::async_trait]
    impl Authenticator for StubAuth {
        async fn authenticate(&self, _session: &str) -> Result<Actor, AuthError> {
            Ok(Actor {
                sub: "user:test".into(),
                username: "test".into(),
            })
        }
    }

    #[tokio::test]
    async fn bridge_routes_require_auth_and_404_for_unknown_instance() {
        let (app, _temp) = empty_application().await;
        let router = router(app, Arc::new(StubAuth), "http://localhost:3000".into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // No session cookie: the shared auth middleware rejects the request.
        let unauth = client
            .get(format!("{base}/api/instances/ghost/bridge"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        // Authenticated but unknown instance: every verb is a 404.
        let get = client
            .get(format!("{base}/api/instances/ghost/bridge"))
            .header("Cookie", "mcs_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(get.status(), reqwest::StatusCode::NOT_FOUND);

        let post = client
            .post(format!("{base}/api/instances/ghost/bridge"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .send()
            .await
            .unwrap();
        assert_eq!(post.status(), reqwest::StatusCode::NOT_FOUND);

        let delete = client
            .delete(format!("{base}/api/instances/ghost/bridge"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .send()
            .await
            .unwrap();
        assert_eq!(delete.status(), reqwest::StatusCode::NOT_FOUND);
    }

    fn seed_artifact(root: &std::path::Path, artifact_id: &str, bridge_version: &str) {
        let manifests = root.join("bridge-artifacts/manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        let manifest = json!({
            "schema": 1,
            "artifact_id": artifact_id,
            "bridge_version": bridge_version,
            "protocol": 1,
            "loader": "neoforge",
            "mc_versions": ["1.20.4"],
            "loader_versions": ["20.4.237"],
            "java_major": 17,
            "sha256": "a".repeat(64),
            "size": 16,
            "file": format!("{artifact_id}.jar"),
        });
        std::fs::write(
            manifests.join(format!("{artifact_id}.json")),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn wildcard_release_api_requires_current_evidence_for_both_install_routes() {
        use sha2::{Digest, Sha256};
        use std::{fs, io::Write, os::unix::fs::PermissionsExt};
        use tower::ServiceExt;
        let (app, temp) = empty_application().await;
        let dir = app.config().instances_root.join("trial");
        let build = "20.4.999-beta.7";
        let args = format!("libraries/net/neoforged/neoforge/{build}/unix_args.txt");
        fs::create_dir_all(dir.join(&args).parent().unwrap()).unwrap();
        fs::write(dir.join(&args), "").unwrap();
        let java = app.config().java_roots[0].join("java");
        fs::write(&java, "#!/bin/sh\necho 'openjdk version \"17.0.12\"' >&2\n").unwrap();
        fs::set_permissions(&java, fs::Permissions::from_mode(0o700)).unwrap();
        app.register(serde_json::from_value(json!({"id":"trial","name":"Trial","mc_version":"1.20.4",
            "loader":"neoforge","instance_dir":dir,"java_path":java,"entrypoint":{"kind":"args_file","path":args}})).unwrap()).await.unwrap();
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("META-INF/mods.toml", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"[[mods]]\nmodId='mcs_bridge'\nversion='0.3.0'\n").unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let manifest = temp.path().join("trial.json");
        let jar = temp.path().join("trial.jar");
        fs::write(&manifest, json!({"schema":4,"artifact_id":"trial","bridge_version":"0.3.0","protocol":1,
            "loader":"neoforge","mc_versions":["1.20.4"],"loader_versions":["*"],"java_major":17,
            "sha256":sha,"size":bytes.len(),"file":"trial.jar"}).to_string()).unwrap();
        fs::write(&jar, bytes).unwrap();
        let store = app.bridge_store();
        store.import(manifest, jar).unwrap();
        let routes = router(app, Arc::new(StubAuth), "http://localhost:3000".into());
        let request = |suffix: &str, payload: Option<&str>| {
            let mut req = axum::http::Request::builder().uri(format!("/api/instances/trial/bridge{suffix}"))
                .header("cookie", "mcs_session=test");
            if payload.is_some() {
                req = req.method("POST").header("origin", "http://localhost:3000").header("x-mcs-request", "1");
            }
            routes.clone().oneshot(req.body(axum::body::Body::from(payload.unwrap_or_default().to_owned())).unwrap())
        };
        let edge = crate::bridge::artifact::VerifiedTarget::direct("1.20.4", "neoforge", build);
        for state in [None, Some(true), Some(false)] {
            // Unit fixture evidence only: never exported to a release or a game store.
            if let Some(passed) = state { store.record_evidence("trial", &sha, &edge, passed).unwrap(); }
            let response = request("/recommendations", None).await.unwrap();
            let v: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
            assert_eq!(v["artifacts"][0]["verified"], json!(state == Some(true)));
            for body in ["{}", r#"{"artifact_id":"trial"}"#] {
                let status = request("", Some(body)).await.unwrap().status();
                assert_eq!(status.as_u16(), if state == Some(true) { 200 } else { 422 });
            }
            if state.is_none() { assert!(!dir.join("mods").join(crate::bridge::artifact::MANAGED_JAR).exists()); }
        }
    }

    #[tokio::test]
    async fn artifact_store_routes_list_newest_first_and_delete_idempotently() {
        let (app, temp) = empty_application().await;
        let root = temp.path().canonicalize().unwrap();
        seed_artifact(&root, "bridge-1", "0.1.0");
        seed_artifact(&root, "bridge-2", "0.2.0");
        let router = router(app, Arc::new(StubAuth), "http://localhost:3000".into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // GET is read-only: no CSRF headers required.
        let list = client
            .get(format!("{base}/api/bridge/artifacts"))
            .header("Cookie", "mcs_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(list.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = list.json().await.unwrap();
        let artifacts = body["artifacts"].as_array().unwrap();
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0]["artifact_id"], "bridge-2");
        let inventory: serde_json::Value = client.get(format!("{base}/api/bridge/artifacts?inventory=true"))
            .header("Cookie", "mcs_session=test").send().await.unwrap().json().await.unwrap();
        assert_eq!(inventory["artifacts"][1]["artifact_id"], "bridge-1");
        assert!(artifacts[0].get("schema").is_none());
        assert_eq!(artifacts[0]["loader"], "neoforge");

        // An unsafe id is rejected with 400 before touching the store.
        let unsafe_id = client
            .delete(format!("{base}/api/bridge/artifacts/bad~id"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .send()
            .await
            .unwrap();
        assert_eq!(unsafe_id.status(), reqwest::StatusCode::BAD_REQUEST);

        // Removing an existing artifact reports true, then is idempotent.
        for expected in [true, false] {
            let removed = client
                .delete(format!("{base}/api/bridge/artifacts/bridge-1"))
                .header("Cookie", "mcs_session=test")
                .header("Origin", "http://localhost:3000")
                .header("X-MCS-Request", "1")
                .send()
                .await
                .unwrap();
            assert_eq!(removed.status(), reqwest::StatusCode::OK);
            let body: serde_json::Value = removed.json().await.unwrap();
            assert_eq!(body["removed"], expected);
        }
    }

    #[tokio::test]
    async fn legacy_mc_instance_reports_unsupported_policy_and_degrades_recommendations_gracefully() {
        use sha2::{Digest, Sha256};
        use std::{fs, io::Write, os::unix::fs::PermissionsExt};
        use tower::ServiceExt;
        let (app, temp) = empty_application().await;
        // Seed newer-MC Forge & Fabric artifacts in the store to confirm recommendations do NOT
        // leak unrelated `loader_only` artifacts for legacy < 1.20.2 instances.
        let root = app.config().data_root().to_path_buf();
        let manifests = root.join("bridge-artifacts/manifests");
        fs::create_dir_all(&manifests).unwrap();
        for (id, loader, mc, lv, fill) in [
            ("modern-forge", "forge", "1.20.4", "49.0.30", "b"),
            ("modern-fabric", "fabric", "1.20.4", "0.15.11", "c"),
        ] {
            fs::write(
                manifests.join(format!("{id}.json")),
                json!({
                    "schema": 1,
                    "artifact_id": id,
                    "bridge_version": "1.0.0",
                    "protocol": 1,
                    "loader": loader,
                    "mc_versions": [mc],
                    "loader_versions": [lv],
                    "java_major": 17,
                    "sha256": fill.repeat(64),
                    "size": 16,
                    "file": format!("{id}.jar")
                })
                .to_string(),
            )
            .unwrap();
        }
        // Import a real historical Forge artifact so manual `POST /api/instances/:id/bridge {"artifact_id": ...}`
        // can be verified end-to-end on the legacy < 1.20.2 instance.
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("META-INF/mods.toml", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"[[mods]]\nmodId='mcs_bridge'\nversion='0.9.0'\n").unwrap();
        let jar_bytes = zip.finish().unwrap().into_inner();
        let sha = format!("{:x}", Sha256::digest(&jar_bytes));
        let legacy_manifest_path = temp.path().join("legacy-forge.json");
        let legacy_jar_path = temp.path().join("legacy-forge.jar");
        fs::write(
            &legacy_manifest_path,
            json!({
                "schema": 1,
                "artifact_id": "legacy-forge",
                "bridge_version": "0.9.0",
                "protocol": 1,
                "loader": "forge",
                "mc_versions": ["1.19.4"],
                "loader_versions": ["45.2.0"],
                "java_major": 17,
                "sha256": sha,
                "size": jar_bytes.len(),
                "file": "legacy-forge.jar"
            })
            .to_string(),
        )
        .unwrap();
        fs::write(&legacy_jar_path, &jar_bytes).unwrap();
        app.bridge_store()
            .import(legacy_manifest_path, legacy_jar_path)
            .unwrap();

        let java = app.config().java_roots[0].join("java");
        fs::write(&java, "#!/bin/sh\necho 'openjdk version \"17.0.12\"' >&2\n").unwrap();
        fs::set_permissions(&java, fs::Permissions::from_mode(0o700)).unwrap();

        // Register a legacy 1.19.4 Forge instance.
        let forge_dir = app.config().instances_root.join("legacy-1194-forge");
        let forge_args = "libraries/net/minecraftforge/forge/1.19.4-45.2.0/unix_args.txt";
        fs::create_dir_all(forge_dir.join(forge_args).parent().unwrap()).unwrap();
        fs::write(forge_dir.join(forge_args), "").unwrap();
        app.register(
            serde_json::from_value(json!({
                "id": "legacy-1194-forge",
                "name": "Legacy 1.19.4 Forge",
                "mc_version": "1.19.4",
                "loader": "forge",
                "instance_dir": forge_dir,
                "java_path": java,
                "entrypoint": {"kind": "args_file", "path": forge_args}
            }))
            .unwrap(),
        )
        .await
        .unwrap();

        // Register a legacy 1.19.4 Fabric instance.
        let fabric_dir = app.config().instances_root.join("legacy-1194-fabric");
        fs::create_dir_all(&fabric_dir).unwrap();
        fs::write(fabric_dir.join("fabric-server-launch.jar"), b"stub").unwrap();
        app.register(
            serde_json::from_value(json!({
                "id": "legacy-1194-fabric",
                "name": "Legacy 1.19.4 Fabric",
                "mc_version": "1.19.4",
                "loader": "fabric",
                "instance_dir": fabric_dir,
                "java_path": java,
                "entrypoint": {"kind": "jar", "path": "fabric-server-launch.jar"}
            }))
            .unwrap(),
        )
        .await
        .unwrap();

        let routes = router(app, Arc::new(StubAuth), "http://localhost:3000".into());

        for id in ["legacy-1194-forge", "legacy-1194-fabric"] {
            // GET /api/instances/:id/bridge exposes clear policy metadata.
            let status_resp = routes
                .clone()
                .oneshot(
                    axum::http::Request::get(format!("/api/instances/{id}/bridge"))
                        .header("cookie", "mcs_session=test")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(status_resp.status(), StatusCode::OK);
            let status_json: serde_json::Value = serde_json::from_slice(
                &axum::body::to_bytes(status_resp.into_body(), 16 * 1024)
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(status_json["compatible"], false, "{id}: {status_json}");
            assert_eq!(status_json["mc_supported"], false, "{id}: {status_json}");
            assert_eq!(status_json["bridge_supported"], false, "{id}: {status_json}");
            assert_eq!(status_json["policy_reason_code"], "mc_below_min_supported");

            // GET /api/instances/:id/bridge/recommendations degrades gracefully (200 with empty artifacts + mc_policy).
            let rec_resp = routes
                .clone()
                .oneshot(
                    axum::http::Request::get(format!("/api/instances/{id}/bridge/recommendations"))
                        .header("cookie", "mcs_session=test")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(rec_resp.status(), StatusCode::OK);
            let rec_json: serde_json::Value = serde_json::from_slice(
                &axum::body::to_bytes(rec_resp.into_body(), 16 * 1024)
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(rec_json["artifacts"], json!([]), "{id}: {rec_json}");
            assert_eq!(rec_json["mc_policy"]["supported"], false);
            assert_eq!(rec_json["mc_policy"]["bridge_supported"], false);
            assert_eq!(rec_json["mc_policy"]["min_supported_version"], "1.20");

            // Automatic POST /api/instances/:id/bridge {} is rejected with 422.
            let auto_resp = routes
                .clone()
                .oneshot(
                    axum::http::Request::post(format!("/api/instances/{id}/bridge"))
                        .header("cookie", "mcs_session=test")
                        .header("origin", "http://localhost:3000")
                        .header("x-mcs-request", "1")
                        .body(axum::body::Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(auto_resp.status(), StatusCode::UNPROCESSABLE_ENTITY, "{id}");
        }

        // Manual POST /api/instances/:id/bridge {"artifact_id": "legacy-forge"} still works!
        let manual_resp = routes
            .clone()
            .oneshot(
                axum::http::Request::post("/api/instances/legacy-1194-forge/bridge")
                    .header("cookie", "mcs_session=test")
                    .header("origin", "http://localhost:3000")
                    .header("x-mcs-request", "1")
                    .body(axum::body::Body::from(r#"{"artifact_id":"legacy-forge"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(manual_resp.status(), StatusCode::OK);
        let receipt_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(manual_resp.into_body(), 16 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(receipt_json["artifact_id"], "legacy-forge");
        assert!(forge_dir.join("mods").join(crate::bridge::artifact::MANAGED_JAR).exists());
    }
}
