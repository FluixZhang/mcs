//! System-level server metadata synchronization coordinator, task projection hub,
//! background scheduler, and HTTP routes:
//! - `GET  /api/system/server-metadata/status`
//! - `POST /api/system/server-metadata/sync`
//! - `POST /api/system/server-metadata/sync/:task_id/cancel`

use crate::application::Application;
use crate::auth::{self, Actor, Authenticator};
use crate::server_metadata::{
    now_unix_secs, MetadataError, ServerMetadataService, SyncProgressEvent,
};
use axum::{
    extract::{DefaultBodyLimit, Path as AxumPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast;

const MAX_SYSTEM_TASKS: usize = 8;
const MAX_TASK_LOGS: usize = 200;
const BROADCAST_CAPACITY: usize = 128;
const TASKS_FILE: &str = "sync-tasks.json";

#[derive(Clone, Serialize, Deserialize)]
struct SyncTaskRecord {
    id: String,
    run_id: String,
    trigger: String,
    initiated_by: String,
    created: u64,
    next_seq: u64,
    status: String,
    stage: String,
    progress: f64,
    #[serde(default)]
    progress_detail: Option<Value>,
    #[serde(default)]
    logs: Vec<Value>,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<String>,
}

impl SyncTaskRecord {
    fn to_task_snapshot(&self) -> Value {
        let mut obj = json!({
            "id": self.id,
            "kind": "server_metadata_sync",
            "name": "同步服务端版本信息",
            "run_id": self.run_id,
            "trigger": self.trigger,
            "initiated_by": self.initiated_by,
            "status": self.status,
            "stage": self.stage,
            "progress": self.progress,
            "created": self.created,
            "logs": self.logs,
        });
        if let Some(detail) = &self.progress_detail {
            obj["progress_detail"] = detail.clone();
        }
        if let Some(res) = &self.result {
            obj["result"] = res.clone();
        }
        if let Some(err) = &self.error {
            obj["error"] = json!(err);
        }
        obj
    }

    fn push_log(&mut self, stage: &str, level: &str, message: &str) {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        if self.logs.len() >= MAX_TASK_LOGS {
            self.logs.remove(0);
        }
        self.logs.push(json!({
            "seq": seq,
            "stage": stage,
            "level": level,
            "message": message.chars().take(1000).collect::<String>(),
        }));
    }
}

/// Process-wide system task hub for `server_metadata_sync`.
/// Stored independently of user import/installation jobs so system sync tasks
/// never evict user imports and never leak another user's private jobs.
pub struct ServerMetadataTaskHub {
    metadata: Arc<ServerMetadataService>,
    persist_path: PathBuf,
    tasks: Mutex<Vec<SyncTaskRecord>>,
    broadcast: broadcast::Sender<Value>,
}

impl ServerMetadataTaskHub {
    pub fn open(data_root: &Path, metadata: Arc<ServerMetadataService>) -> Arc<Self> {
        let persist_path = data_root
            .join(crate::server_metadata::store::DIR_NAME)
            .join(TASKS_FILE);
        let mut loaded: Vec<SyncTaskRecord> = fs::read(&persist_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();

        // Reconcile any persisted active tasks against `server_metadata`'s durable `sync_run` table
        // so a backend restart never leaves zombie running tasks in `/api/tasks`.
        let mut changed = false;
        for task in &mut loaded {
            if matches!(task.status.as_str(), "running" | "cancelling") {
                changed = true;
                match metadata.get_run(&task.run_id).ok().flatten() {
                    Some(run) if !matches!(run.status.as_str(), "running" | "cancelling") => {
                        task.status = run.status.clone();
                        task.stage = run.stage.clone();
                        task.progress = 100.0;
                        task.progress_detail = None;
                        task.error = run.error.clone();
                        if run.status == "succeeded" {
                            task.result = Some(json!({
                                "run_id": run.run_id,
                                "generation": run.published_generation_id,
                                "prism_not_modified": run.prism_not_modified,
                                "bytes_read": run.bytes_read,
                                "entries_read": run.entries_read,
                                "supplemental_fetched": run.supplemental_fetched,
                            }));
                        }
                        task.push_log(
                            "reconcile",
                            if run.status == "succeeded" { "info" } else { "warn" },
                            &format!("服务重启后已按 run_id 对账收敛为 {}", run.status),
                        );
                    }
                    _ => {
                        task.status = "failed".into();
                        task.stage = "interrupted".into();
                        task.progress = 100.0;
                        task.progress_detail = None;
                        task.error = Some("服务重启前元数据同步被中断".into());
                        task.push_log("reconcile", "warn", "服务重启前元数据同步被中断");
                    }
                }
            }
        }

        loaded.sort_by(|a, b| b.created.cmp(&a.created));
        loaded.truncate(MAX_SYSTEM_TASKS);

        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let hub = Arc::new(Self {
            metadata,
            persist_path,
            tasks: Mutex::new(loaded),
            broadcast: tx,
        });
        if changed {
            hub.persist();
        }
        hub
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.broadcast.subscribe()
    }

    pub fn snapshot_tasks(&self) -> Vec<Value> {
        self.tasks
            .lock()
            .map(|list| list.iter().map(SyncTaskRecord::to_task_snapshot).collect())
            .unwrap_or_default()
    }

    pub fn active_task_id(&self) -> Option<String> {
        let active_run = self.metadata.active_run_id()?;
        self.tasks.lock().ok().and_then(|list| {
            list.iter()
                .find(|t| t.run_id == active_run && matches!(t.status.as_str(), "running" | "cancelling"))
                .map(|t| t.id.clone())
        })
    }

    fn persist(&self) {
        let Ok(list) = self.tasks.lock() else { return };
        let Ok(bytes) = serde_json::to_vec(&*list) else { return };
        drop(list);
        if let Some(parent) = self.persist_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = self.persist_path.with_extension("json.tmp");
        if let Ok(mut f) = File::create(&tmp) {
            if f.write_all(&bytes).is_ok() && f.sync_all().is_ok() {
                let _ = fs::rename(&tmp, &self.persist_path);
            }
        }
    }

    fn publish_task(&self, task: &SyncTaskRecord) {
        let _ = self.broadcast.send(json!({
            "type": "task",
            "task": task.to_task_snapshot(),
        }));
    }

    /// Start or join the active metadata sync run, returning `(task_id, run_id, joined)`.
    pub async fn trigger_sync(
        self: &Arc<Self>,
        trigger: &str,
        initiated_by: &str,
    ) -> Result<(String, String, bool), (StatusCode, String, String)> {
        let flags = self.metadata.feature_flags().await;
        if !flags.sync_enabled {
            return Err((
                StatusCode::CONFLICT,
                "sync_disabled".into(),
                "元数据同步开关（server_metadata.sync_enabled）当前已关闭，请在系统配置中开启后再同步。".into(),
            ));
        }

        // Subscribe BEFORE starting sync so no early progress event is missed.
        let rx = self.metadata.subscribe_progress();
        let (run_id, joined) = self.metadata.start_sync(trigger).map_err(|e| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "metadata_sync_unavailable".into(),
                e.to_string(),
            )
        })?;

        if joined {
            if let Ok(list) = self.tasks.lock() {
                if let Some(existing) = list.iter().find(|t| t.run_id == run_id) {
                    return Ok((existing.id.clone(), run_id, true));
                }
            }
        }

        let task_id = crate::operation_id("meta-task");
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let mut record = SyncTaskRecord {
            id: task_id.clone(),
            run_id: run_id.clone(),
            trigger: trigger.to_string(),
            initiated_by: initiated_by.to_string(),
            created: now_ms,
            next_seq: 1,
            status: "running".into(),
            stage: "check_prism".into(),
            progress: 2.0,
            progress_detail: None,
            logs: Vec::new(),
            result: None,
            error: None,
        };
        record.push_log(
            "start",
            "info",
            &format!("启动服务端版本元数据同步（触发方式：{trigger}，发起方：{initiated_by}）"),
        );

        let removed_ids: Vec<String> = {
            let mut list = self.tasks.lock().unwrap();
            list.insert(0, record.clone());
            let mut removed = Vec::new();
            while list.len() > MAX_SYSTEM_TASKS {
                if let Some(pos) = list
                    .iter()
                    .rposition(|t| !matches!(t.status.as_str(), "running" | "cancelling"))
                {
                    removed.push(list.remove(pos).id);
                } else {
                    break;
                }
            }
            removed
        };
        self.persist();
        self.publish_task(&record);
        for rem in removed_ids {
            let _ = self.broadcast.send(json!({ "type": "removed", "id": rem }));
        }

        if !joined {
            let hub = self.clone();
            let tid = task_id.clone();
            let rid = run_id.clone();
            tokio::spawn(async move {
                hub.forward_progress(tid, rid, rx).await;
            });
        }

        Ok((task_id, run_id, joined))
    }

    pub fn cancel_task(&self, task_id: &str) -> Result<Value, (StatusCode, String, String)> {
        let run_id = {
            let list = self.tasks.lock().unwrap();
            let Some(task) = list.iter().find(|t| t.id == task_id) else {
                return Err((
                    StatusCode::NOT_FOUND,
                    "unknown_sync_task".into(),
                    format!("未找到同步任务 {task_id}"),
                ));
            };
            if task.status == "cancelled" {
                return Ok(task.to_task_snapshot());
            }
            if !matches!(task.status.as_str(), "running" | "cancelling") {
                return Err((
                    StatusCode::CONFLICT,
                    "sync_already_finished".into(),
                    "同步任务已提交或已结束，无法取消".into(),
                ));
            }
            task.run_id.clone()
        };

        match self.metadata.cancel_sync(&run_id) {
            Ok(run) => {
                let updated = {
                    let mut list = self.tasks.lock().unwrap();
                    if let Some(task) = list.iter_mut().find(|t| t.id == task_id) {
                        task.status = run.status.clone();
                        task.push_log("cancel", "warn", "已请求取消元数据同步（提交前生效）");
                        Some(task.clone())
                    } else {
                        None
                    }
                };
                if let Some(task) = updated {
                    self.persist();
                    self.publish_task(&task);
                    return Ok(task.to_task_snapshot());
                }
                Err((
                    StatusCode::NOT_FOUND,
                    "unknown_sync_task".into(),
                    format!("未找到同步任务 {task_id}"),
                ))
            }
            Err(MetadataError::RunAlreadyCommitted(_)) => Err((
                StatusCode::CONFLICT,
                "sync_already_committed".into(),
                "元数据目录已进入提交或已结束，无法取消".into(),
            )),
            Err(MetadataError::RunNotFound(_)) => Err((
                StatusCode::NOT_FOUND,
                "unknown_sync_task".into(),
                format!("未找到同步任务 {task_id}"),
            )),
            Err(e) => Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "cancel_failed".into(),
                e.to_string(),
            )),
        }
    }

    async fn forward_progress(
        self: Arc<Self>,
        task_id: String,
        run_id: String,
        mut rx: broadcast::Receiver<SyncProgressEvent>,
    ) {
        loop {
            match rx.recv().await {
                Ok(ev) if ev.run_id == run_id => {
                    let is_terminal = !matches!(ev.status.as_str(), "running" | "cancelling");
                    let updated = {
                        let mut list = self.tasks.lock().unwrap();
                        if let Some(task) = list.iter_mut().find(|t| t.id == task_id) {
                            task.status = ev.status.clone();
                            task.stage = ev.stage.clone();
                            task.progress = ev.progress;
                            if is_terminal {
                                task.progress_detail = None;
                            } else if ev.entries_read > 0 {
                                task.progress_detail = Some(json!({
                                    "current": ev.entries_read,
                                    "total": 0,
                                    "unit": "entries",
                                    "label": ev.stage,
                                }));
                            } else if ev.bytes_read > 0 {
                                task.progress_detail = Some(json!({
                                    "current": ev.bytes_read,
                                    "total": 0,
                                    "unit": "bytes",
                                    "label": ev.stage,
                                }));
                            }
                            let level = match ev.status.as_str() {
                                "failed" => "error",
                                "cancelled" => "warn",
                                _ => "info",
                            };
                            task.push_log(&ev.stage, level, &ev.message);
                            task.error = ev.error.clone();
                            if ev.status == "succeeded" {
                                let run_detail = self.metadata.get_run(&run_id).ok().flatten();
                                let summary = run_detail
                                    .as_ref()
                                    .and_then(|r| r.summary_json.as_deref())
                                    .and_then(|s| serde_json::from_str::<Value>(s).ok());
                                task.result = Some(json!({
                                    "run_id": run_id,
                                    "generation": ev.published_generation_id,
                                    "prism_not_modified": ev.prism_not_modified,
                                    "bytes_read": ev.bytes_read,
                                    "entries_read": ev.entries_read,
                                    "supplemental_fetched": ev.supplemental_fetched,
                                    "summary": summary,
                                }));
                            }
                            Some(task.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(task) = updated {
                        self.persist();
                        self.publish_task(&task);
                    }
                    if is_terminal {
                        break;
                    }
                }
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // Check DB state in case terminal event was lagged out.
                    if let Ok(Some(run)) = self.metadata.get_run(&run_id) {
                        if !matches!(run.status.as_str(), "running" | "cancelling") {
                            let updated = {
                                let mut list = self.tasks.lock().unwrap();
                                if let Some(task) = list.iter_mut().find(|t| t.id == task_id) {
                                    task.status = run.status.clone();
                                    task.stage = run.stage.clone();
                                    task.progress = 100.0;
                                    task.progress_detail = None;
                                    task.error = run.error.clone();
                                    if run.status == "succeeded" {
                                        task.result = Some(json!({
                                            "run_id": run.run_id,
                                            "generation": run.published_generation_id,
                                            "prism_not_modified": run.prism_not_modified,
                                            "bytes_read": run.bytes_read,
                                            "entries_read": run.entries_read,
                                            "supplemental_fetched": run.supplemental_fetched,
                                        }));
                                    }
                                    Some(task.clone())
                                } else {
                                    None
                                }
                            };
                            if let Some(task) = updated {
                                self.persist();
                                self.publish_task(&task);
                            }
                            break;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }
}

/// Spawn startup check + periodic jittered sync loop (default 6h, honoring `sync_enabled`).
pub fn spawn_scheduler(app: Arc<Application>) -> tokio::task::JoinHandle<()> {
    let weak = Arc::downgrade(&app);
    tokio::spawn(async move {
        // Brief startup settle delay so HTTP server comes up immediately.
        tokio::time::sleep(Duration::from_secs(2)).await;
        if let Some(app) = weak.upgrade() {
            if !app.is_closing() {
                let flags = app.server_metadata().feature_flags().await;
                if flags.sync_enabled {
                    let _ = app
                        .server_metadata_tasks()
                        .trigger_sync("startup", "system")
                        .await;
                }
            }
        } else {
            return;
        }

        loop {
            let Some(app) = weak.upgrade() else { break };
            if app.is_closing() {
                break;
            }
            let flags = app.server_metadata().feature_flags().await;
            let base_secs = flags.sync_interval_secs.clamp(300, 86_400);
            // Small deterministic jitter (0..180s) based on current timestamp.
            let jitter = (now_unix_secs().unsigned_abs() % 180) as u64;
            tokio::time::sleep(Duration::from_secs(base_secs + jitter)).await;

            let Some(app) = weak.upgrade() else { break };
            if app.is_closing() {
                break;
            }
            let flags = app.server_metadata().feature_flags().await;
            if flags.sync_enabled {
                let _ = app
                    .server_metadata_tasks()
                    .trigger_sync("scheduled", "system")
                    .await;
            }
        }
    })
}

pub fn router(
    app: Arc<Application>,
    authenticator: Arc<dyn Authenticator>,
    origin: String,
) -> Router {
    let routes = Router::new()
        .route("/api/system/server-metadata/status", get(status_handler))
        .route("/api/system/server-metadata/sync", post(sync_handler))
        .route(
            "/api/system/server-metadata/sync/:task_id/cancel",
            post(cancel_handler),
        )
        .layer(DefaultBodyLimit::max(4 * 1024))
        .with_state(app.clone())
        .merge(crate::server_versions::api::routes(app.server_versions()));
    auth::protected_router(routes, authenticator, origin)
}

async fn status_handler(State(app): State<Arc<Application>>) -> Response {
    let flags = app.server_metadata().feature_flags().await;
    match app.server_metadata().status() {
        Ok(snapshot) => {
            let active_task_id = app.server_metadata_tasks().active_task_id();
            let recent_tasks = app.server_metadata_tasks().snapshot_tasks();
            (
                [(axum::http::header::CACHE_CONTROL, "private, no-store")],
                Json(json!({
                    "active_generation": snapshot.active_generation,
                    "sources": snapshot.sources,
                    "latest_run": snapshot.latest_run,
                    "active_run": snapshot.active_run,
                    "active_task_id": active_task_id,
                    "component_counts": snapshot.component_counts,
                    "mc_detail_stats": snapshot.mc_detail_stats,
                    "provider_answer_stats": snapshot.provider_answer_stats,
                    "feature_flags": flags,
                    "recent_tasks": recent_tasks,
                })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "metadata_status_unavailable",
                "message": e.to_string(),
            })),
        )
            .into_response(),
    }
}

async fn sync_handler(
    State(app): State<Arc<Application>>,
    Extension(actor): Extension<Actor>,
) -> Response {
    match app
        .server_metadata_tasks()
        .trigger_sync("manual", &actor.username)
        .await
    {
        Ok((task_id, run_id, joined)) => (
            StatusCode::ACCEPTED,
            Json(json!({
                "task_id": task_id,
                "run_id": run_id,
                "joined": joined,
            })),
        )
            .into_response(),
        Err((status, code, message)) => {
            (status, Json(json!({ "error": code, "message": message }))).into_response()
        }
    }
}

async fn cancel_handler(
    State(app): State<Arc<Application>>,
    AxumPath(task_id): AxumPath<String>,
) -> Response {
    match app.server_metadata_tasks().cancel_task(&task_id) {
        Ok(snapshot) => (StatusCode::OK, Json(snapshot)).into_response(),
        Err((status, code, message)) => {
            (status, Json(json!({ "error": code, "message": message }))).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{ApplicationConfig, SqliteStore};
    use crate::auth::{Actor, AuthError, Authenticator};
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{header, Request};
    use tower::ServiceExt;

    struct StaticAuth;
    #[async_trait]
    impl Authenticator for StaticAuth {
        async fn authenticate(&self, token: &str) -> Result<Actor, AuthError> {
            match token {
                "admin-a" => Ok(Actor { sub: "user-a".into(), username: "alice".into() }),
                "admin-b" => Ok(Actor { sub: "user-b".into(), username: "bob".into() }),
                _ => Err(AuthError::Unauthorized),
            }
        }
    }

    #[tokio::test]
    async fn status_sync_disabled_and_cancel_status_codes() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = ApplicationConfig {
            database_path: tmp.path().join("state/app.sqlite"),
            instances_root: tmp.path().join("instances"),
            java_roots: vec![tmp.path().join("java")],
        };
        std::fs::create_dir_all(&cfg.instances_root).unwrap();
        std::fs::create_dir_all(&cfg.java_roots[0]).unwrap();
        let store = Arc::new(SqliteStore::open(&cfg.database_path).await.unwrap());
        let app = Application::initialize(cfg, store).await.unwrap();
        let origin = "http://localhost:3000".to_string();
        let routes = router(app.clone(), Arc::new(StaticAuth), origin.clone());

        // 1. Status returns feature_flags all default true.
        let res = routes
            .clone()
            .oneshot(
                Request::get("/api/system/server-metadata/status")
                    .header(header::COOKIE, "mcs_session=admin-a")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["feature_flags"]["sync_enabled"], true);
        assert_eq!(body["feature_flags"]["use_local_catalog"], true);
        assert_eq!(body["feature_flags"]["use_manifest_installer"], true);

        // 2. Cancel unknown task returns 404.
        let res_404 = routes
            .clone()
            .oneshot(
                Request::post("/api/system/server-metadata/sync/nonexistent-task/cancel")
                    .header(header::COOKIE, "mcs_session=admin-a")
                    .header(header::ORIGIN, &origin)
                    .header("x-mcs-request", "1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_404.status(), StatusCode::NOT_FOUND);

        // 3. Disabling sync_enabled rejects manual sync with 409.
        app.config_store()
            .set(
                crate::server_metadata::CONFIG_NAMESPACE,
                crate::server_metadata::config::KEY_SYNC_ENABLED,
                crate::config::ConfigValue::Boolean(false),
            )
            .await
            .unwrap();
        let res_409 = routes
            .clone()
            .oneshot(
                Request::post("/api/system/server-metadata/sync")
                    .header(header::COOKIE, "mcs_session=admin-a")
                    .header(header::ORIGIN, &origin)
                    .header("x-mcs-request", "1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_409.status(), StatusCode::CONFLICT);
        app.shutdown().await.unwrap();
    }
}
