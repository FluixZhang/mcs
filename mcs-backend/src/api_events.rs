//! Instance lifecycle event timeline.
//!
//! `GET /api/instances/:id/events?limit=100` returns the durable, newest-first
//! event timeline for one instance, so the UI can render a lifecycle history and
//! a `crash` event can link to the run's process log through `log_id`.
//!
//! The single route is mounted behind [`crate::auth::protected_router`]. An
//! unknown instance is a `404`; the limit is clamped to `1..=500` (default 100).
use crate::application::{AppError, Application, InstanceEvent, MAX_EVENT_LIMIT};
use crate::auth::{self, Authenticator};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

/// Events returned when `limit` is absent.
const DEFAULT_LIMIT: u32 = 100;

struct EventsState {
    app: Arc<Application>,
}

#[derive(Debug, Deserialize)]
struct EventsQuery {
    limit: Option<u32>,
}

/// One timeline event. `details` is passed through as stored JSON; `log_id` is
/// `null` when no run log is linked. `created_at` is kept verbatim for
/// compatibility; `created_at_ms` is the numeric epoch-millis form the UI needs
/// to render the timestamp in the browser's local time.
#[derive(Debug, Serialize)]
struct EventView {
    id: i64,
    kind: String,
    created_at: String,
    /// Numeric epoch millis parsed from the stored zero-padded decimal
    /// `created_at`; omitted when the value is not a plain integer so the UI can
    /// fall back to parsing `created_at` as a date string.
    #[serde(skip_serializing_if = "Option::is_none")]
    created_at_ms: Option<i64>,
    log_id: Option<String>,
    /// Which endpoint serves `log_id`: `"scan"` for a mod scan/refresh log
    /// (`GET /api/instances/:id/mod-scans/:scan_id/log`). Omitted for a normal
    /// supervised run log, which the existing `logs/:log_id` endpoint serves, so
    /// the existing wire shape is unchanged for run events.
    #[serde(skip_serializing_if = "Option::is_none")]
    log_kind: Option<String>,
    message: String,
    details: serde_json::Value,
}

impl EventView {
    /// Epoch millis for a stored `created_at`, which the application writes as a
    /// zero-padded decimal epoch-millis string (e.g. `"00000001793922824003"`).
    /// Returns `None` when the value is not a plain integer; a timestamp is never
    /// invented.
    fn parse_created_at_ms(created_at: &str) -> Option<i64> {
        created_at.trim().parse::<i64>().ok()
    }

    /// Explicit routing wins. Older mod events omitted it; recognize only
    /// known operation namespaces with a valid ID, without probing the filesystem.
    fn log_kind_for(kind: &str, details: &serde_json::Value, id: Option<&str>) -> Option<String> {
        use crate::application::model::{event_kind, log_kind};
        match details.get("log_kind").and_then(serde_json::Value::as_str) {
            Some(value) if !value.is_empty() => Some(value.to_owned()),
            _ if kind == event_kind::MOD_SCAN || kind == event_kind::MOD_REFRESH => {
                Some(log_kind::SCAN.to_owned())
            }
            _ if kind.starts_with("mod_") && id.is_some_and(|id| {
                crate::application::model::valid_scan_log_id(id)
                    && matches!(id.split('-').next(), Some("scan" | "refresh" | "modadd" | "modupload" | "modinstall" | "modrecover" | "modsync" | "moddiagnose" | "modimpact" | "modchange" | "modclear" | "moddel" | "moddis" | "modbulk" | "modenable" | "modupgrade"))
            }) => Some(log_kind::SCAN.to_owned()),
            _ => None,
        }
    }
}

impl From<InstanceEvent> for EventView {
    fn from(event: InstanceEvent) -> Self {
        let log_kind = EventView::log_kind_for(&event.kind, &event.details, event.log_id.as_deref());
        Self {
            id: event.id,
            kind: event.kind,
            created_at_ms: EventView::parse_created_at_ms(&event.created_at),
            created_at: event.created_at,
            log_id: event.log_id,
            log_kind,
            message: event.message,
            details: event.details,
        }
    }
}

#[derive(Debug, Serialize)]
struct EventsView {
    events: Vec<EventView>,
}

struct ApiError(AppError);
impl std::fmt::Debug for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ApiError").field(&self.0).finish()
    }
}
impl From<AppError> for ApiError {
    fn from(error: AppError) -> Self {
        Self(error)
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self.0 {
            AppError::Invalid(_) => (StatusCode::BAD_REQUEST, "invalid_request"),
            AppError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            AppError::Conflict(_) => (StatusCode::CONFLICT, "state_conflict"),
            AppError::Preflight(_) => (StatusCode::UNPROCESSABLE_ENTITY, "preflight_failed"),
            AppError::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "application_unavailable"),
        };
        (status, Json(json!({"error": code, "message": self.0.to_string()}))).into_response()
    }
}

/// `GET /api/instances/:id/events`: newest-first lifecycle timeline.
async fn get_events(
    State(state): State<Arc<EventsState>>,
    Path(id): Path<String>,
    Query(query): Query<EventsQuery>,
) -> Result<Json<EventsView>, ApiError> {
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_EVENT_LIMIT);
    let events = state.app.events(&id, limit).await?;
    Ok(Json(EventsView {
        events: events.into_iter().map(EventView::from).collect(),
    }))
}

/// Protected event-timeline route. The parent router mounts this.
pub fn router(
    app: Arc<Application>,
    authenticator: Arc<dyn Authenticator>,
    origin: String,
) -> Router {
    let state = Arc::new(EventsState { app });
    routes(state, authenticator, origin)
}

fn routes(
    state: Arc<EventsState>,
    authenticator: Arc<dyn Authenticator>,
    origin: String,
) -> Router {
    let routes = Router::new()
        .route("/api/instances/:id/events", get(get_events))
        .with_state(state);
    auth::protected_router(routes, authenticator, origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{
        ApplicationConfig, ApplicationStore, InstanceEvent, ProcessInspector, SqliteStore,
        StoredInstance,
    };
    use crate::auth::{Actor, AuthError};
    use crate::installer::types::LaunchSpec;
    use crate::instance::{InstanceMetadata, InstanceState};
    use std::collections::HashMap;

    struct NoopInspector;
    impl ProcessInspector for NoopInspector {
        fn ensure_stopped(&self, _: &std::path::Path) -> Result<(), AppError> {
            Ok(())
        }
        fn identity(&self, _: u32) -> Option<String> {
            None
        }
    }

    fn metadata(id: &str, dir: &std::path::Path, java: &std::path::Path) -> InstanceMetadata {
        InstanceMetadata {
            id: id.into(),
            name: id.into(),
            mc_version: "1.20.1".into(),
            loader: None,
            loader_version: None,
            instance_dir: dir.to_path_buf(),
            launch_spec: LaunchSpec {
                working_dir: dir.to_path_buf(),
                java_path: java.to_path_buf(),
                jvm_args: vec!["-jar".into(), "server.jar".into()],
                env: HashMap::new(),
            },
            jvm_options: None,
            state: InstanceState::Stopped,
            pid: None,
            modpack_info: None,
            created_at: "1".into(),
            updated_at: "1".into(),
        }
    }

    fn event(instance_id: &str, kind: &str, log_id: Option<&str>) -> InstanceEvent {
        InstanceEvent {
            id: 0,
            instance_id: instance_id.into(),
            kind: kind.into(),
            created_at: "2026-11-05T18:48:19Z".into(),
            log_id: log_id.map(str::to_owned),
            message: format!("message {kind}"),
            details: serde_json::json!({"k": kind}),
        }
    }

    /// An application with a `srv` instance, seeded directly so no Java or
    /// network is needed. Returns the store as well so tests can append more
    /// events through the repository boundary.
    async fn application_with_instance() -> (Arc<Application>, Arc<SqliteStore>, tempfile::TempDir) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let instances_root = root.join("instances");
        let java_root = root.join("java");
        std::fs::create_dir_all(&instances_root).unwrap();
        std::fs::create_dir_all(&java_root).unwrap();
        let java = java_root.join("java");
        std::fs::write(&java, b"#!/bin/sh\nexit 0\n").unwrap();
        let config = ApplicationConfig {
            database_path: root.join("state/db.sqlite"),
            instances_root: instances_root.clone(),
            java_roots: vec![java_root],
        };
        let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
        let dir = instances_root.join("srv");
        std::fs::create_dir_all(&dir).unwrap();
        store
            .insert_instance(StoredInstance {
                metadata: metadata("srv", &dir, &java),
                last_error: None,
                recovery_required: false,
            })
            .await
            .unwrap();
        let app =
            Application::initialize_with_inspector(config, store.clone(), Arc::new(NoopInspector))
                .await
                .unwrap();
        // Seed the timeline directly through the repository boundary.
        for (kind, log_id) in [("start", Some("1000")), ("stop", None), ("crash", Some("2000"))] {
            store
                .append_event(event("srv", kind, log_id))
                .await
                .unwrap();
        }
        (app, store, temp)
    }

    fn state(app: Arc<Application>) -> Arc<EventsState> {
        Arc::new(EventsState { app })
    }

    #[test]
    fn legacy_operation_log_routing_is_narrow_and_explicit_metadata_wins() {
        for prefix in ["modadd", "modupload", "modinstall", "modrecover", "modsync", "moddiagnose", "modimpact", "modchange", "modclear"] {
            let id = format!("{prefix}-1700000000000-1");
            assert_eq!(EventView::log_kind_for("mod_install", &json!({}), Some(&id)).as_deref(), Some("scan"));
            assert_eq!(EventView::log_kind_for("mod_install", &json!({"log_kind":"run"}), Some(&id)).as_deref(), Some("run"));
            assert_eq!(EventView::log_kind_for("crash", &json!({}), Some(&id)), None);
        }
        for id in ["123", "run-1-2", "unknown-1-2", "modinstall-1-2.log", "../modinstall-1-2", "modinstall-1-2/secret"] {
            assert_eq!(EventView::log_kind_for("mod_install", &json!({}), Some(id)), None, "{id}");
        }
        assert_eq!(EventView::log_kind_for("mod_install", &json!({}), None), None);
    }

    #[tokio::test]
    async fn addition_events_route_to_real_operation_logs_without_rewriting_history() {
        let (app, store, _temp) = application_with_instance().await;
        let mut expected = Vec::new();
        for (index, (kind, prefix)) in [
            ("mod_add_prepare", "modadd"), ("mod_upload_inspect", "modupload"),
            ("mod_install", "modinstall"), ("mod_install_success", "modinstall"),
            ("mod_recovery_confirmed", "modrecover"),
        ].into_iter().enumerate() {
            let id = format!("{prefix}-1700000000000-{index}");
            app.begin_scan_log("srv", &id, "fixture operation\n").await.unwrap();
            app.finish_scan_log("srv", &id, &["fixture complete".into()]).await.unwrap();
            // Legacy producer omitted log_kind. Read must repair routing, not history.
            store.append_event(event("srv", kind, Some(&id))).await.unwrap();
            expected.push((kind, id));
        }
        let new_id = "modinstall-1700000000000-99";
        app.begin_scan_log("srv", new_id, "new operation\n").await.unwrap();
        app.record_mod_event("srv", "mod_install", "new install", Some(new_id.into()), json!({"changed_files":["fixture.jar"]})).await.unwrap();
        let before = serde_json::to_value(app.events("srv", 100).await.unwrap()).unwrap();
        assert_eq!(before[0]["details"]["log_kind"], "scan");
        assert_eq!(before[0]["details"]["changed_files"], json!(["fixture.jar"]));
        let auth: Arc<dyn Authenticator> = Arc::new(StubAuth);
        let origin = "http://localhost:3000".to_string();
        let router = routes(state(app.clone()), auth.clone(), origin.clone())
            .merge(crate::api_scan_logs::router(app.clone(), auth, origin));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap(); });
        let client = reqwest::Client::new();
        let response = client.get(format!("{base}/api/instances/srv/events?limit=100"))
            .header("Cookie", "mcs_session=test").send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = response.json().await.unwrap();
        for (kind, id) in expected {
            let row = body["events"].as_array().unwrap().iter().find(|e| e["log_id"] == id).unwrap();
            assert_eq!(row["kind"], kind);
            assert_eq!(row["log_kind"], "scan");
            let url = format!("{base}/api/instances/srv/mod-scans/{id}/log?tail=100");
            assert_eq!(client.get(&url).send().await.unwrap().status(), reqwest::StatusCode::UNAUTHORIZED);
            let log = client.get(&url).header("Cookie", "mcs_session=test").send().await.unwrap();
            assert_eq!(log.status(), reqwest::StatusCode::OK);
            let log: serde_json::Value = log.json().await.unwrap();
            assert!(log["lines"].as_array().unwrap().iter().any(|line| line.as_str().unwrap().contains("fixture complete")));
        }
        assert_eq!(serde_json::to_value(app.events("srv", 100).await.unwrap()).unwrap(), before);
        server.abort();
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn events_are_newest_first_with_exact_json_shape() {
        let (app, _store, _temp) = application_with_instance().await;
        let Json(view) = get_events(
            State(state(app)),
            Path("srv".into()),
            Query(EventsQuery { limit: None }),
        )
        .await
        .unwrap();
        let kinds: Vec<&str> = view.events.iter().map(|event| event.kind.as_str()).collect();
        assert_eq!(kinds, vec!["crash", "stop", "start"]);
        assert_eq!(view.events[0].log_id.as_deref(), Some("2000"));
        assert_eq!(view.events[1].log_id, None);
        assert_eq!(view.events[2].log_id.as_deref(), Some("1000"));
        assert_eq!(
            serde_json::to_string(&view.events[0]).unwrap(),
            r#"{"id":3,"kind":"crash","created_at":"2026-11-05T18:48:19Z","log_id":"2000","message":"message crash","details":{"k":"crash"}}"#
        );
        let body = serde_json::to_value(EventsView { events: view.events }).unwrap();
        assert!(body["events"].is_array());
        assert_eq!(body["events"].as_array().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn created_at_ms_is_the_numeric_epoch_millis_for_a_stored_event() {
        let (app, store, _temp) = application_with_instance().await;
        // The application writes `created_at` as a zero-padded decimal
        // epoch-millis string; `created_at_ms` must surface the numeric value.
        store
            .append_event(InstanceEvent {
                id: 0,
                instance_id: "srv".into(),
                kind: "start".into(),
                created_at: "00000001793922824003".into(),
                log_id: None,
                message: "epoch".into(),
                details: serde_json::json!({}),
            })
            .await
            .unwrap();

        let Json(view) = get_events(
            State(state(app.clone())),
            Path("srv".into()),
            Query(EventsQuery { limit: Some(1) }),
        )
        .await
        .unwrap();
        assert_eq!(view.events[0].created_at, "00000001793922824003");
        assert_eq!(view.events[0].created_at_ms, Some(1_793_922_824_003));
        let value = serde_json::to_value(&view.events[0]).unwrap();
        assert_eq!(value["created_at_ms"], serde_json::json!(1_793_922_824_003i64));

        // The ISO-seeded events are not numeric, so no value is invented and
        // `created_at_ms` is omitted from their JSON.
        let Json(all) = get_events(
            State(state(app)),
            Path("srv".into()),
            Query(EventsQuery { limit: None }),
        )
        .await
        .unwrap();
        assert_eq!(
            all.events
                .iter()
                .filter(|event| event.created_at_ms.is_some())
                .count(),
            1
        );
        assert!(all
            .events
            .iter()
            .filter(|event| event.created_at == "2026-11-05T18:48:19Z")
            .all(|event| event.created_at_ms.is_none()));
        let iso = all
            .events
            .iter()
            .find(|event| event.created_at == "2026-11-05T18:48:19Z")
            .unwrap();
        assert!(!serde_json::to_string(iso).unwrap().contains("created_at_ms"));
    }

    #[tokio::test]
    async fn limit_is_clamped_and_missing_instance_is_not_found() {
        let (app, _store, _temp) = application_with_instance().await;
        // limit=0 clamps up to 1: the single newest event.
        let Json(view) = get_events(
            State(state(app.clone())),
            Path("srv".into()),
            Query(EventsQuery { limit: Some(0) }),
        )
        .await
        .unwrap();
        assert_eq!(view.events.len(), 1);
        assert_eq!(view.events[0].kind, "crash");

        let error = get_events(
            State(state(app)),
            Path("ghost".into()),
            Query(EventsQuery { limit: Some(10) }),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ApiError(AppError::NotFound)));
        assert_eq!(error.into_response().status(), StatusCode::NOT_FOUND);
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
    async fn route_is_mounted_behind_auth() {
        let (app, _store, _temp) = application_with_instance().await;
        let router = routes(
            state(app),
            Arc::new(StubAuth),
            "http://localhost:3000".into(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        let unauth = client
            .get(format!("{base}/api/instances/srv/events"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        let ok = client
            .get(format!("{base}/api/instances/srv/events?limit=2"))
            .header("Cookie", "mcs_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = ok.json().await.unwrap();
        assert_eq!(body["events"].as_array().unwrap().len(), 2);
        assert_eq!(body["events"][0]["kind"], "crash");

        let missing = client
            .get(format!("{base}/api/instances/ghost/events"))
            .header("Cookie", "mcs_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn mod_scan_event_advertises_the_scan_log_endpoint() {
        let (app, store, _temp) = application_with_instance().await;
        store
            .append_event(InstanceEvent {
                id: 0,
                instance_id: "srv".into(),
                kind: "mod_scan".into(),
                created_at: "00000001793922824003".into(),
                log_id: Some("scan-1793922824003-0".into()),
                message: "scan done".into(),
                details: serde_json::json!({"mode":"incremental","scan_id":"scan-1793922824003-0"}),
            })
            .await
            .unwrap();
        let Json(view) = get_events(
            State(state(app)),
            Path("srv".into()),
            Query(EventsQuery { limit: Some(1) }),
        )
        .await
        .unwrap();
        assert_eq!(view.events[0].log_kind.as_deref(), Some("scan"));
        let value = serde_json::to_value(&view.events[0]).unwrap();
        assert_eq!(value["log_kind"], "scan");
        // The scan id is carried verbatim as `log_id`, never rewritten.
        assert_eq!(value["log_id"], "scan-1793922824003-0");
    }

    #[tokio::test]
    async fn run_events_keep_the_historical_wire_shape() {
        let (app, _store, _temp) = application_with_instance().await;
        let Json(view) = get_events(
            State(state(app)),
            Path("srv".into()),
            Query(EventsQuery { limit: None }),
        )
        .await
        .unwrap();
        // No run event gains a `log_kind`, so old clients are unaffected.
        assert!(view.events.iter().all(|event| event.log_kind.is_none()));
        let crash = view.events.iter().find(|event| event.kind == "crash").unwrap();
        assert!(!serde_json::to_string(crash).unwrap().contains("log_kind"));
    }
}
