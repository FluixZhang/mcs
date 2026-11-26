//! Protected, actor-scoped archive analysis and durable installer coordination.
//!
//! Archives never come from request paths; analysis and installation share the
//! same service-owned bytes. Uploaded scripts are inspected as data, never
//! executed. All routes are mounted behind [`crate::auth::protected_router`],
//! requiring an online admin session, an exact `Origin` and `X-MCS-Request: 1`
//! for writes. Jobs are persisted atomically next to their archives and expired
//! or interrupted jobs are reconciled on startup.
mod archive;
mod remote;
mod worker;
mod java_runtime;
mod installation_operation;

use crate::application::Application;
use crate::auth::{self, Actor, Authenticator};
use crate::config::ConfigStore;
use crate::fetcher::{ArtifactCacheStore, ArtifactFetcher, DiskCasArtifactCache, ReqwestModpackFetcher};
use crate::instance::ModpackOriginInfo;
use crate::modpack::ModLoaderType;
use crate::jvm::{
    AdoptiumReleaseProvider, ArchiveDownloader, DefaultJvmRuleEngine, InMemoryJvmStore, JvmDownloader,
    JvmManager, JvmProbe, JvmReleaseProvider, JvmStore, SystemProcessProbe,
};
use axum::{
    body::Body,
    extract::{rejection::JsonRejection, ws::{Message, WebSocket, WebSocketUpgrade}, DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Write},
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::io::AsyncWriteExt;
use tokio::sync::{broadcast, Semaphore};

/// Transport safety ceiling. Config Store MB limits are enforced per request.
const UPLOAD_LIMIT: usize = 8192 * 1024 * 1024; // Transport safety ceiling; actual limit is Config Store MB.
/// JSON request bodies (remote import / installation) are capped at 64 KiB.
const JSON_BODY_LIMIT: usize = 64 * 1024;
/// A single upload must make progress and finish within this window.
const UPLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);
/// Retain at most 16 jobs; stored bytes are separately bounded by Config Store.
const MAX_JOBS: usize = 16;
/// Per-owner active-job ceiling, separate from the configured storage quota.
const MAX_ACTIVE_PER_OWNER: usize = 4;
const MAX_LOGS: usize = 500;
const TTL: u64 = 24 * 3600;
const USER_AGENT: &str = crate::fetcher::sources::UA.1;
/// Per-owner live-update fan-out capacity. A subscriber that falls further
/// behind than this is re-synchronized with a fresh `snapshot` frame.
const BROADCAST_CAPACITY: usize = 256;
/// Minimum spacing between coalesced `task` flushes (~5 frames/second).
const STREAM_FLUSH: Duration = Duration::from_millis(200);

type ApiResult<T> = Result<T, ApiError>;

#[derive(Debug)]
struct ApiError(StatusCode, String);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}
fn invalid(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, message.into())
}
fn unavailable(_: impl std::fmt::Display) -> ApiError {
    ApiError(StatusCode::SERVICE_UNAVAILABLE, "Import storage unavailable".into())
}

fn epoch() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}
fn random_id() -> std::io::Result<String> {
    let mut bytes = [0u8; 20];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}
fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 200 && !name.chars().any(char::is_control)
}
/// Base-server version identifiers: 1..64 chars of `[0-9A-Za-z._+-]`.
fn valid_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-'))
}
/// Canonical lowercase loader family used in the API and loader identity.
fn loader_slug(loader: ModLoaderType) -> &'static str {
    match loader {
        ModLoaderType::NeoForge => "neoforge",
        ModLoaderType::Forge => "forge",
        ModLoaderType::Fabric => "fabric",
        ModLoaderType::Quilt => "quilt",
    }
}
fn truncate(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_value(bytes[index + 1]), hex_value(bytes[index + 2])) {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    owner: String,
    kind: String,
    created: u64,
    #[serde(default = "one")]
    next_seq: u64,
    snapshot: Value,
    #[serde(default)]
    origin: Option<ModpackOriginInfo>,
    #[serde(default)]
    in_use: bool,
    /// True while an upload/analysis/installation task still owns the job's
    /// files. Reset to false on restart (no worker survives a restart).
    #[serde(default)]
    worker_active: bool,
}
fn one() -> u64 {
    1
}
impl Record {
    fn active(&self) -> bool {
        self.worker_active
            || self.in_use
            || matches!(self.snapshot.get("status").and_then(Value::as_str), Some("running" | "blocked"))
    }
}

/// Removal priority when reclaiming capacity: installations (no archive) first,
/// then failed/cancelled imports, then the oldest succeeded imports.
fn kind_rank(record: &Record) -> u8 {
    let status = record.snapshot.get("status").and_then(Value::as_str).unwrap_or("");
    match record.kind.as_str() {
        "installation" => 0,
        _ if status == "succeeded" => 2,
        _ => 1,
    }
}

/// Remove idle cancelled tombstones and expired inactive jobs. Active jobs (a
/// live worker, an installation in use, or a running status) are never touched.
/// Returns the `(id, owner)` of every job actually removed so callers can
/// announce `removed` frames to connected streams.
fn sweep(jobs: &mut HashMap<String, Record>, root: &FsPath) -> Vec<(String, String)> {
    let now = epoch();
    let removable: Vec<String> = jobs
        .iter()
        .filter(|(_, record)| {
            if record.active() {
                return false;
            }
            let cancelled = record.snapshot.get("status").and_then(Value::as_str) == Some("cancelled");
            cancelled || now.saturating_sub(record.created) > TTL
        })
        .map(|(id, _)| id.clone())
        .collect();
    let mut removed = Vec::new();
    for id in removable {
        if std::fs::remove_dir_all(root.join(&id)).is_ok() {
            if let Some(record) = jobs.remove(&id) {
                removed.push((id, record.owner));
            }
        }
    }
    removed
}

/// Reclaim capacity so a new job can be created, evicting the lowest-priority
/// inactive jobs. Stops once below [`MAX_JOBS`] or when only active jobs remain.
/// Returns the `(id, owner)` of every job actually evicted.
fn evict_for_capacity(jobs: &mut HashMap<String, Record>, root: &FsPath) -> Vec<(String, String)> {
    let mut removed = Vec::new();
    while jobs.len() >= MAX_JOBS {
        let victim = jobs
            .iter()
            .filter(|(_, record)| !record.active())
            .min_by_key(|(_, record)| (kind_rank(record), record.created))
            .map(|(id, _)| id.clone());
        match victim {
            Some(id) => {
                let _ = std::fs::remove_dir_all(root.join(&id));
                if let Some(record) = jobs.remove(&id) {
                    removed.push((id, record.owner));
                }
            }
            None => break,
        }
    }
    removed
}

/// Append a bounded, sequenced log line. Extracted so it can be unit tested
/// without a full coordinator.
fn push_log(record: &mut Record, stage: &str, level: &str, message: &str) {
    let seq = record.next_seq;
    record.next_seq = record.next_seq.saturating_add(1);
    let Some(logs) = record.snapshot.get_mut("logs").and_then(Value::as_array_mut) else {
        return;
    };
    if logs.len() >= MAX_LOGS {
        logs.remove(0);
    }
    logs.push(json!({
        "seq": seq,
        "stage": stage,
        "level": level,
        "message": truncate(message, 2000),
    }));
}

mod manual;

struct Coordinator {
    app: Arc<Application>,
    root: PathBuf,
    jobs: Mutex<HashMap<String, Record>>,
    /// Per-owner live-update fan-out. Each connected stream subscribes to its
    /// actor's sender, so an event for one actor is never delivered to another
    /// actor's receiver. Bounded; lagged subscribers get a fresh snapshot.
    broadcasts: Mutex<HashMap<String, broadcast::Sender<Value>>>,
    install_gate: Arc<Semaphore>,
    analysis_gate: Arc<Semaphore>,
    http: reqwest::Client,
    /// Mojang version-manifest endpoint. Injectable so offline tests never call
    /// the network; production uses the real launcher metadata endpoint.
    fetcher: Arc<dyn ArtifactFetcher>,
    config_store: Arc<dyn ConfigStore>,
    jvm_store: Arc<dyn JvmStore>,
    jvm_probe: Arc<dyn JvmProbe>,
    jvm_release: Arc<dyn JvmReleaseProvider>,
    jvm_downloader: Arc<dyn JvmDownloader>,
    runtimes_root: PathBuf,
}

impl Coordinator {
    async fn manifest_url(&self) -> String {
        crate::fetcher::sources::MOJANG.read(Some(self.config_store.as_ref())).await
    }
    fn dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }
    /// Fan an already-built client frame out to every stream of `owner`. Only
    /// owners with a live sender are touched; the send itself never blocks.
    fn publish(&self, owner: &str, event: Value) {
        let sender = self
            .broadcasts
            .lock()
            .ok()
            .and_then(|broadcasts| broadcasts.get(owner).cloned());
        if let Some(sender) = sender {
            let _ = sender.send(event);
        }
    }
    /// Announce swept/evicted jobs to their owners' streams.
    fn publish_removed(&self, removed: Vec<(String, String)>) {
        for (id, owner) in removed {
            self.publish(&owner, json!({"type": "removed", "id": id}));
        }
    }
    /// Subscribe to `owner`'s live updates. Dead senders are pruned so the
    /// registry cannot grow without bound as actors come and go.
    fn subscribe(&self, owner: &str) -> broadcast::Receiver<Value> {
        let mut broadcasts = self.broadcasts.lock().expect("task broadcast registry");
        broadcasts.retain(|_, sender| sender.receiver_count() > 0);
        broadcasts
            .entry(owner.to_string())
            .or_insert_with(|| broadcast::channel(BROADCAST_CAPACITY).0)
            .subscribe()
    }
    /// Sweep, then project the actor's jobs plus global system metadata sync tasks
    /// into the task-list shape (newest first, with `kind` and `created`).
    /// Another actor's private import/installation jobs are never included.
    fn actor_snapshot(&self, owner: &str) -> Result<Vec<Value>, String> {
        let (mut tasks, removed) = {
            let mut jobs = self.jobs.lock().map_err(|_| "Job lock unavailable".to_string())?;
            let removed = sweep(&mut jobs, &self.root);
            (task_snapshots(&jobs, owner), removed)
        };
        self.publish_removed(removed);
        tasks.extend(
            self.app
                .server_metadata_tasks()
                .snapshot_tasks()
                .into_iter()
                .map(enrich_metadata_task),
        );
        tasks.extend(self.app.system_tasks().snapshot_tasks());
        tasks.sort_by(|left, right| {
            let l_ts = left.get("created").and_then(Value::as_u64).unwrap_or(0);
            let r_ts = right.get("created").and_then(Value::as_u64).unwrap_or(0);
            r_ts.cmp(&l_ts).then_with(|| {
                right
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .cmp(left.get("id").and_then(Value::as_str).unwrap_or(""))
            })
        });
        Ok(tasks)
    }
    fn persist(&self, id: &str, record: &Record) -> Result<(), String> {
        let dir = self.dir(id);
        std::fs::create_dir_all(&dir).map_err(|_| "Cannot create the job directory")?;
        let bytes = serde_json::to_vec(record).map_err(|_| "Cannot serialize the job")?;
        let temp = dir.join("job.json.tmp");
        {
            let mut file = File::create(&temp).map_err(|_| "Cannot persist the job")?;
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| "Cannot persist the job")?;
        }
        std::fs::rename(&temp, dir.join("job.json")).map_err(|_| "Cannot commit the job")?;
        if let Ok(handle) = File::open(&dir) {
            let _ = handle.sync_all();
        }
        Ok(())
    }
    fn mutate(&self, id: &str, update: impl FnOnce(&mut Record)) -> Result<(), String> {
        let (owner, event) = {
            let mut jobs = self.jobs.lock().map_err(|_| "Job lock unavailable")?;
            let record = jobs.get_mut(id).ok_or("Job not found")?;
            update(record);
            self.persist(id, record)?;
            (record.owner.clone(), json!({"type": "task", "task": task_snapshot(record)}))
        };
        // The jobs mutex is released before the (non-blocking) broadcast so no
        // socket work ever happens while the map is locked.
        self.publish(&owner, event);
        Ok(())
    }
    fn log(&self, id: &str, stage: &str, progress: f64, message: &str) -> Result<(), String> {
        self.mutate(id, |record| {
            if record.snapshot.get("status").and_then(Value::as_str) != Some("running") {
                return;
            }
            // A semantic line that moves to a new stage retires the previous
            // stage's byte/entry detail so the UI never shows a stale counter.
            if record.snapshot.get("stage").and_then(Value::as_str) != Some(stage) {
                if let Some(map) = record.snapshot.as_object_mut() {
                    map.remove("progress_detail");
                }
            }
            record.snapshot["stage"] = json!(stage);
            record.snapshot["progress"] = json!(progress);
            push_log(record, stage, "info", message);
        })
    }
    /// Stream structured progress (`{current, total, unit, label}`) into the
    /// snapshot without appending a log line. `progress` stays the 0..100 bar
    /// value. The extraction/download workers call this at a throttled cadence
    /// so a fast job never floods the socket with per-entry or per-chunk frames.
    fn progress_detail(&self, id: &str, stage: &str, progress: f64, detail: Value) -> Result<(), String> {
        self.mutate(id, |record| {
            if record.snapshot.get("status").and_then(Value::as_str) != Some("running") {
                return;
            }
            record.snapshot["stage"] = json!(stage);
            record.snapshot["progress"] = json!(progress);
            record.snapshot["progress_detail"] = detail;
        })
    }
    fn cancelled(&self, id: &str) -> bool {
        self.jobs
            .lock()
            .ok()
            .and_then(|jobs| {
                jobs.get(id)
                    .map(|record| record.snapshot.get("status").and_then(Value::as_str) == Some("cancelled"))
            })
            .unwrap_or(true)
    }
    fn finish(&self, id: &str, result: Result<Value, String>) {
        let update = self.mutate(id, |record| {
            record.worker_active = false;
            if let Some(map) = record.snapshot.as_object_mut() {
                map.remove("progress_detail");
            }
            if record.snapshot.get("status").and_then(Value::as_str) == Some("cancelled") {
                return;
            }
            if record.snapshot.get("status").and_then(Value::as_str) == Some("blocked") {
                return;
            }
            match &result {
                Ok(value) => {
                    record.snapshot["status"] = json!("succeeded");
                    record.snapshot["stage"] = json!("complete");
                    record.snapshot["progress"] = json!(100);
                    record.snapshot["result"] = value.clone();
                }
                Err(error) => {
                    record.snapshot["status"] = json!("failed");
                    record.snapshot["error"] = json!(truncate(error, 3000));
                }
            }
        });
        if let Err(error) = update {
            tracing::error!(%error, "Cannot persist import completion");
        }
        if self.cancelled(id) {
            cleanup_artifacts(&self.dir(id));
        }
    }
    /// Complete installation durably before starting independent optional work.
    async fn finish_pack_install(self: &Arc<Self>, id: &str, request: &InstallInput, result: Result<Value, String>) {
        self.finish(id, result);
        let succeeded = self.jobs.lock().ok().and_then(|jobs| jobs.get(id).map(|record| record.snapshot["status"] == "succeeded")).unwrap_or(false);
        if !request.sync_mod_info || !succeeded { return; }
        let follow_up = self.app.request_mod_operation(&request.instance_id, crate::mod_operations::Kind::Sync, "install").await;
        let _ = self.mutate(id, |record| {
            match &follow_up {
                Ok(task) => record.snapshot["mod_info_sync"] = json!({"operation_id":task.id,"instance_id":request.instance_id}),
                Err(error) => record.snapshot["mod_info_sync_error"] = json!(format!("安装已完成，模组信息同步未能启动：{error}")),
            }
        });
    }
    fn create(&self, owner: String, kind: &str, extra: Value) -> ApiResult<Value> {
        let mut jobs = self.jobs.lock().map_err(unavailable)?;
        let mut removed = sweep(&mut jobs, &self.root);
        removed.extend(evict_for_capacity(&mut jobs, &self.root));
        self.publish_removed(removed);
        if jobs.len() >= MAX_JOBS {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "Job retention limit reached; delete completed jobs or retry after expiry".into(),
            ));
        }
        if jobs
            .values()
            .filter(|record| record.owner == owner && record.active())
            .count()
            >= MAX_ACTIVE_PER_OWNER
        {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "Too many active jobs".into()));
        }
        let id = random_id().map_err(unavailable)?;
        let dir = self.dir(&id);
        // Never reuse or write through a pre-planted path: the job directory must
        // be a fresh real directory, not a symlink or an existing collision.
        match std::fs::symlink_metadata(&dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => return Err(unavailable("Job identifier collision")),
            Err(error) => return Err(unavailable(error)),
        }
        private_dir(&dir).map_err(unavailable)?;
        let mut snapshot = json!({"id": id, "status": "running", "stage": "queued", "progress": 0, "logs": []});
        if let Value::Object(extra) = extra {
            for (key, value) in extra {
                snapshot[key] = value;
            }
        }
        let record = Record {
            owner,
            kind: kind.into(),
            created: epoch(),
            next_seq: 1,
            snapshot: snapshot.clone(),
            origin: None,
            in_use: false,
            worker_active: true,
        };
        self.persist(&id, &record).map_err(unavailable)?;
        let event = json!({"type": "task", "task": task_snapshot(&record)});
        let event_owner = record.owner.clone();
        jobs.insert(id, record);
        drop(jobs);
        self.publish(&event_owner, event);
        Ok(snapshot)
    }
    fn owned(&self, id: &str, owner: &str, kind: &str) -> ApiResult<Record> {
        let mut jobs = self.jobs.lock().map_err(unavailable)?;
        let removed = sweep(&mut jobs, &self.root);
        let record = jobs
            .get(id)
            .filter(|record| record.owner == owner && record.kind == kind)
            .cloned()
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Job not found".into()));
        drop(jobs);
        self.publish_removed(removed);
        record
    }
    /// Total bytes of retained archives, used to enforce the global disk quota.
    fn retained_archive_bytes(&self) -> u64 {
        let Ok(jobs) = self.jobs.lock() else {
            return u64::MAX;
        };
        manual::retained_bytes(&jobs, &self.root)
    }
    /// Remaining archive budget for a new job; `None` when the quota is exhausted.
    async fn archive_budget(&self) -> Option<u64> {
        let limits = crate::installer::file_limits::FileLimits::from_store(self.config_store.as_ref()).await;
        let retained = self.retained_archive_bytes();
        limits.retained.checked_sub(retained).map(|v| v.min(limits.archive)).filter(|budget| *budget > 0)
    }
}

/// Removes a partially written archive and fails the job if the upload future is
/// dropped (client disconnect) before analysis is scheduled.
struct UploadGuard {
    state: Arc<Coordinator>,
    id: String,
    armed: bool,
}
impl UploadGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}
impl Drop for UploadGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let _ = std::fs::remove_file(self.state.dir(&self.id).join("archive.zip"));
        let _ = self.state.mutate(&self.id, |record| {
            if record.snapshot.get("status").and_then(Value::as_str) == Some("running") {
                record.snapshot["status"] = json!("failed");
                record.snapshot["error"] = json!("Upload interrupted before completion");
            }
        });
    }
}

fn cleanup_artifacts(dir: &FsPath) {
    let _ = std::fs::remove_file(dir.join("archive.zip"));
    let _ = std::fs::remove_dir_all(dir.join("inspection"));
}

fn private_dir(path: &FsPath) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn import_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(std::time::Duration::from_secs(30))
        .read_timeout(std::time::Duration::from_secs(120))
        .user_agent(USER_AGENT)
        .build()
        .expect("import HTTP client")
}


fn load_jobs(root: &FsPath) -> HashMap<String, Record> {
    let mut jobs = HashMap::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return jobs;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(file_type) = entry.file_type() else { continue };
        if file_type.is_symlink()
            || !file_type.is_dir()
            || name.len() != 40
            || !name.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            continue;
        }
        let Ok(bytes) = std::fs::read(entry.path().join("job.json")) else {
            continue;
        };
        if bytes.len() > 4 * 1024 * 1024 {
            continue;
        }
        let Ok(mut record) = serde_json::from_slice::<Record>(&bytes) else {
            continue;
        };
        if record.snapshot.get("status").and_then(Value::as_str) == Some("running") {
            record.snapshot["status"] = json!("failed");
            record.snapshot["error"] = json!("Service restarted before the job completed");
        }
        record.in_use = false;
        if record.snapshot["modrinth_sync"]["running"] == true {
            record.snapshot["modrinth_sync"]["running"] = json!(false);
            if let Some(attempt) = record.snapshot["modrinth_sync_history"].as_array_mut().and_then(|rows| rows.last_mut()) { attempt["status"] = json!("interrupted"); attempt["finished_ms"] = json!(epoch() * 1000); }
            push_log(&mut record, "modrinth_sync", "warn", "服务重启，同步已中断；已保存文件仍保留，可重新点击同步。");
        }
        // No worker survives a restart: any job is idle until a new task owns it.
        record.worker_active = false;
        jobs.insert(name, record);
    }
    let pinned: Vec<String> = jobs.values()
        .filter(|r| r.snapshot["status"] == "blocked")
        .filter_map(|r| r.snapshot["import_id"].as_str().map(str::to_owned)).collect();
    for id in pinned { if let Some(record) = jobs.get_mut(&id) { record.in_use = true; } }
    jobs
}

/// All endpoints share the same online admin/Origin/CSRF policy as instances.
/// The parent router mounts this; handlers only ever see service-owned paths.
pub fn router(app: Arc<Application>, authenticator: Arc<dyn Authenticator>, origin: String) -> Router {
    let data_root = app.config().data_root();
    let root = data_root.join("imports");
    private_dir(&root).expect("Cannot initialize private import storage");
    let root_meta = std::fs::symlink_metadata(&root).expect("import storage metadata");
    assert!(
        root_meta.file_type().is_dir(),
        "import storage root must be a real directory, not a symlink"
    );
    let jobs = load_jobs(&root);

    let config_store: Arc<dyn ConfigStore> = app.config_store();
    let cache = Arc::new(DiskCasArtifactCache::new(data_root.join("cache/cas")));
    let fetcher: Arc<dyn ArtifactFetcher> = Arc::new(ReqwestModpackFetcher::new(
        config_store.clone(),
        Some(cache as Arc<dyn ArtifactCacheStore>),
    ).with_foundation_data_root(data_root.to_path_buf()));
    let jvm_store: Arc<dyn JvmStore> = Arc::new(InMemoryJvmStore::new());
    let jvm_probe: Arc<dyn JvmProbe> = Arc::new(SystemProcessProbe::new());
    let jvm_release: Arc<dyn JvmReleaseProvider> = Arc::new(AdoptiumReleaseProvider::configured(config_store.clone()));
    let jvm_downloader: Arc<dyn JvmDownloader> = Arc::new(ArchiveDownloader::new());
    let runtimes_root = data_root.join("runtimes/java");
    // Shared manager used only to discover already-installed managed JVMs
    // into the shared store. Installation builds a per-job manager whose rule
    // engine is pinned to the Mojang-declared Java major (see worker.rs).
    let scan_manager = Arc::new(JvmManager::new(
        jvm_store.clone(),
        jvm_probe.clone(),
        Arc::new(DefaultJvmRuleEngine::new()),
        jvm_release.clone(),
        jvm_downloader.clone(),
        runtimes_root.clone(),
    ));
    {
        let scan_manager = scan_manager.clone();
        tokio::spawn(async move {
            scan_manager.scan_managed().await;
        });
    }

    let state = Arc::new(Coordinator {
        app,
        root,
        jobs: Mutex::new(jobs),
        broadcasts: Mutex::new(HashMap::new()),
        install_gate: Arc::new(Semaphore::new(1)),
        analysis_gate: Arc::new(Semaphore::new(2)),
        http: import_http_client(),
        fetcher,
        config_store,
        jvm_store,
        jvm_probe,
        jvm_release,
        jvm_downloader,
        runtimes_root,
    });
    {
        let mut jobs = state.jobs.lock().expect("import jobs");
        sweep(&mut jobs, &state.root);
        for (id, record) in jobs.iter() {
            state.persist(id, record).expect("Cannot recover import jobs");
        }
    }

    let routes = Router::new()
        .route("/api/instances/:id/java-runtime", get(java_runtime::info))
        .route("/api/instances/:id/java-runtime/recommended", post(java_runtime::apply))
        .route("/api/imports", post(upload).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)))
        .route("/api/imports/remote", post(remote_import))
        .route("/api/imports/:id", get(get_import).delete(delete_import))
        .route("/api/tasks", get(list_tasks))
        .route("/api/tasks/stream", get(tasks_stream))
        .route("/api/installations", post(install))
        .route("/api/installations/base", post(install_base))
        .route("/api/installations/:id", get(get_installation).delete(manual::cancel))
        .route("/api/installations/:id/resume", post(manual::resume))
        .route("/api/installations/:id/manual-mods", post(manual::upload_matching_limited).layer(DefaultBodyLimit::disable()))
        .route("/api/installations/:id/manual-mods/refresh", post(manual::refresh_links))
        .route("/api/installations/:id/manual-mods/sync-modrinth", post(manual::sync_modrinth))
        .route("/api/installations/:id/manual-mods/:file_id", post(manual::upload_limited).layer(DefaultBodyLimit::disable()))
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
        .with_state(state);
    auth::protected_router(routes, authenticator, origin)
}

async fn get_import(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(state.owned(&id, &actor.sub, "import")?.snapshot))
}

async fn get_installation(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(state.owned(&id, &actor.sub, "installation")?.snapshot))
}

async fn delete_import(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let _ = state.owned(&id, &actor.sub, "import")?;
    let (snapshot, event, was_running) = {
        let mut jobs = state.jobs.lock().map_err(unavailable)?;
        let record = jobs
            .get_mut(&id)
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Job not found".into()))?;
        if record.in_use {
            return Err(ApiError(StatusCode::CONFLICT, "Import is in use by an installation".into()));
        }
        let was_running = record.snapshot.get("status").and_then(Value::as_str) == Some("running");
        record.snapshot["status"] = json!("cancelled");
        record.snapshot["stage"] = json!("cancelled");
        state.persist(&id, record).map_err(unavailable)?;
        (record.snapshot.clone(), task_snapshot(record), was_running)
    };
    state.publish(&actor.sub, json!({"type": "task", "task": event}));
    // A running worker still owns its archive/inspection files: it observes the
    // cancellation flag and cleans up after its own writes stop. Only delete
    // immediately when the job is idle, so we never announce cleanup while a
    // write is still in flight.
    if !was_running {
        cleanup_artifacts(&state.dir(&id));
    }
    Ok(Json(snapshot))
}

fn enrich_metadata_task(mut task: Value) -> Value {
    if let Value::Object(map) = &mut task {
        map.entry("scope".to_string()).or_insert_with(|| json!("system"));
        let status = map.get("status").and_then(Value::as_str).unwrap_or("");
        if status == "running" {
            if let Some(id) = map.get("id").and_then(Value::as_str).map(str::to_owned) {
                map.entry("cancel_url".to_string())
                    .or_insert_with(|| json!(format!("/api/system/server-metadata/sync/{id}/cancel")));
                map.entry("cancel_method".to_string()).or_insert_with(|| json!("POST"));
            }
        }
    }
    task
}

/// Project one job into the task-list snapshot: the per-id shape plus `kind` and
/// `created`. Shared by `/api/tasks`, the initial stream frame and every pushed
/// `task` frame so all three are byte-for-byte the same shape.
fn task_snapshot(record: &Record) -> Value {
    let mut snapshot = record.snapshot.clone();
    if let Value::Object(map) = &mut snapshot {
        map.insert("kind".into(), json!(record.kind));
        map.insert("scope".into(), json!("user"));
        map.insert("created".into(), json!(record.created));
        if record.kind == "installation" {
            if let Some(import_id) = map
                .get("import_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
            {
                map.entry("depends_on".to_string())
                    .or_insert_with(|| json!([import_id]));
            }
        }
        let status = map.get("status").and_then(Value::as_str).unwrap_or("");
        if matches!(status, "running" | "blocked") {
            if let Some(id) = map.get("id").and_then(Value::as_str).map(str::to_owned) {
                let cancel_url = match record.kind.as_str() {
                    "import" if !record.in_use => Some(format!("/api/imports/{id}")),
                    "installation" => Some(format!("/api/installations/{id}")),
                    _ => None,
                };
                if let Some(url) = cancel_url {
                    map.insert("cancel_url".into(), json!(url));
                    map.insert("cancel_method".into(), json!("DELETE"));
                }
            }
        }
    }
    snapshot
}

/// Project each job into the task-list snapshot: the same per-id shape plus
/// `kind` and `created`, newest first. Only the calling actor's jobs are shown.
fn task_snapshots(jobs: &HashMap<String, Record>, owner: &str) -> Vec<Value> {
    let mut records: Vec<&Record> = jobs.values().filter(|record| record.owner == owner).collect();
    records.sort_by(|left, right| {
        right
            .created
            .cmp(&left.created)
            .then_with(|| {
                right
                    .snapshot
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .cmp(left.snapshot.get("id").and_then(Value::as_str).unwrap_or(""))
            })
    });
    records.into_iter().map(task_snapshot).collect()
}

/// `GET /api/tasks`: every retained job owned by the caller, newest first, with
/// `kind` and `created` added to the same snapshot shape the per-id routes use.
async fn list_tasks(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
) -> ApiResult<Json<Value>> {
    let tasks = state.actor_snapshot(&actor.sub).map_err(unavailable)?;
    Ok(Json(json!({ "tasks": tasks })))
}

/// `GET /api/tasks/stream`: actor-scoped WebSocket live updates. The first frame
/// is a `snapshot` of every retained job owned by the caller (identical to the
/// `/api/tasks` body); afterwards `task` frames carry each changed job and
/// `removed` frames announce swept/evicted jobs. Changes are coalesced per
/// flush (~5 frames/second) so a fast extraction cannot flood the socket.
async fn tasks_stream(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    axum::Extension(session): axum::Extension<auth::SocketSession>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| session.guard(stream_tasks(socket, state, actor.sub)))
}

async fn stream_tasks(mut socket: WebSocket, state: Arc<Coordinator>, owner: String) {
    // Subscribe before snapshotting so no event between the two is lost; a
    // duplicate frame is harmless because every frame is a full snapshot.
    let mut receiver = state.subscribe(&owner);
    let mut system_receiver = state.app.server_metadata_tasks().subscribe();
    let mut hub_receiver = state.app.system_tasks().subscribe();
    let initial = match state.actor_snapshot(&owner) {
        Ok(tasks) => tasks,
        Err(_) => return,
    };
    let snapshot = json!({"type": "snapshot", "tasks": initial});
    if socket.send(Message::Text(snapshot.to_string())).await.is_err() {
        return;
    }
    // Coalesce per job: only the newest snapshot of each job is kept, and the
    // outbox is flushed at most once per [`STREAM_FLUSH`].
    let mut pending: HashMap<String, Value> = HashMap::new();
    let mut removed: Vec<String> = Vec::new();
    let mut dirty = false;
    let mut ticker = tokio::time::interval(STREAM_FLUSH);
    // Do not burst-flush missed ticks after an idle period: skip them so the
    // 5 frames/second cap is never exceeded.
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // nginx closes an upstream WebSocket after 60s without upstream traffic.
    // Keep an idle task drawer connected without a fake application-level update.
    let period = Duration::from_secs(20);
    let mut heartbeat = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let mut outbox: Vec<Message> = Vec::new();
        tokio::select! {
            _ = heartbeat.tick() => outbox.push(Message::Ping(Vec::new())),
            incoming = socket.recv() => match incoming {
                // A clean close or a dropped client ends the stream.
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                _ => {}
            },
            event = receiver.recv() => match event {
                Ok(value) => match value.get("type").and_then(Value::as_str) {
                    Some("task") => {
                        if let Some(task) = value.get("task") {
                            if let Some(id) = task.get("id").and_then(Value::as_str) {
                                pending.insert(id.to_string(), task.clone());
                                dirty = true;
                            }
                        }
                    }
                    Some("removed") => {
                        if let Some(id) = value.get("id").and_then(Value::as_str) {
                            pending.remove(id);
                            removed.push(id.to_string());
                            dirty = true;
                        }
                    }
                    _ => {}
                },
                // Too far behind: drop the backlog and resynchronize.
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    pending.clear();
                    removed.clear();
                    dirty = false;
                    match state.actor_snapshot(&owner) {
                        Ok(tasks) => outbox.push(Message::Text(
                            json!({"type": "snapshot", "tasks": tasks}).to_string(),
                        )),
                        Err(_) => break,
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            sys_event = system_receiver.recv() => match sys_event {
                Ok(value) => match value.get("type").and_then(Value::as_str) {
                    Some("task") => {
                        if let Some(task) = value.get("task") {
                            let enriched = enrich_metadata_task(task.clone());
                            if let Some(id) = enriched.get("id").and_then(Value::as_str) {
                                pending.insert(id.to_string(), enriched);
                                dirty = true;
                            }
                        }
                    }
                    Some("removed") => {
                        if let Some(id) = value.get("id").and_then(Value::as_str) {
                            pending.remove(id);
                            removed.push(id.to_string());
                            dirty = true;
                        }
                    }
                    _ => {}
                },
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    pending.clear();
                    removed.clear();
                    dirty = false;
                    match state.actor_snapshot(&owner) {
                        Ok(tasks) => outbox.push(Message::Text(
                            json!({"type": "snapshot", "tasks": tasks}).to_string(),
                        )),
                        Err(_) => break,
                    }
                }
                Err(broadcast::error::RecvError::Closed) => {}
            },
            hub_event = hub_receiver.recv() => match hub_event {
                Ok(value) => match value.get("type").and_then(Value::as_str) {
                    Some("task") => {
                        if let Some(task) = value.get("task") {
                            if let Some(id) = task.get("id").and_then(Value::as_str) {
                                pending.insert(id.to_string(), task.clone());
                                dirty = true;
                            }
                        }
                    }
                    Some("removed") => {
                        if let Some(id) = value.get("id").and_then(Value::as_str) {
                            pending.remove(id);
                            removed.push(id.to_string());
                            dirty = true;
                        }
                    }
                    _ => {}
                },
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    pending.clear();
                    removed.clear();
                    dirty = false;
                    match state.actor_snapshot(&owner) {
                        Ok(tasks) => outbox.push(Message::Text(
                            json!({"type": "snapshot", "tasks": tasks}).to_string(),
                        )),
                        Err(_) => break,
                    }
                }
                Err(broadcast::error::RecvError::Closed) => {}
            },
            _ = ticker.tick(), if dirty => {
                dirty = false;
                for id in removed.drain(..) {
                    outbox.push(Message::Text(json!({"type": "removed", "id": id}).to_string()));
                }
                for task in pending.drain().map(|(_, task)| task) {
                    outbox.push(Message::Text(json!({"type": "task", "task": task}).to_string()));
                }
            }
        }
        // Sends happen only after the jobs mutex has been released and outside
        // the `select!` borrow of the socket.
        for message in outbox {
            if socket.send(message).await.is_err() {
                return;
            }
        }
    }
    let _ = socket.send(Message::Close(None)).await;
}

/// `POST /api/installations/base` body. `loader_version` is a precise loader
/// build for the non-vanilla families and must be null for vanilla. Java is
/// resolved server-side from `mc_version`/`kind`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BaseInstallInput {
    kind: String,
    mc_version: String,
    #[serde(default)]
    loader_version: Option<String>,
    name: String,
    instance_id: String,
    #[serde(default)]
    agree_eula: bool,
}

/// Validate a base-server request. Returns the mapped loader (None for vanilla)
/// and the normalized loader version (None for vanilla).
fn validate_base(request: &BaseInstallInput) -> Result<(Option<ModLoaderType>, Option<String>), String> {
    let loader = match request.kind.as_str() {
        "vanilla" => None,
        "neoforge" => Some(ModLoaderType::NeoForge),
        "forge" => Some(ModLoaderType::Forge),
        "fabric" => Some(ModLoaderType::Fabric),
        _ => return Err("kind must be one of vanilla, neoforge, forge, fabric".into()),
    };
    if !valid_id(&request.instance_id) || !valid_name(&request.name) {
        return Err(
            "instance_id must be 1..64 ASCII letters/digits/-/_ and name 1..200 characters without control characters"
                .into(),
        );
    }
    if !valid_version(&request.mc_version) {
        return Err("mc_version must be 1..64 characters of [0-9A-Za-z._+-]".into());
    }
    let loader_version = match loader {
        None => None,
        Some(_) => {
            let version = request.loader_version.as_deref().unwrap_or("");
            if !valid_version(version) {
                return Err(
                    "loader_version is required for non-vanilla kinds and must be 1..64 characters of [0-9A-Za-z._+-]"
                        .into(),
                );
            }
            if loader == Some(ModLoaderType::NeoForge) {
                crate::installer::loader::validate_neoforge_release(&request.mc_version, version)?;
            }
            Some(version.to_string())
        }
    };
    Ok((loader, loader_version))
}

async fn install_base(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<BaseInstallInput>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let Json(request) = payload.map_err(|error| invalid(error.body_text()))?;
    let (loader, loader_version) = validate_base(&request).map_err(invalid)?;
    // Re-check interactive selection against the active metadata catalog to prevent
    // installing stale or unselectable combinations after a catalog update.
    let versions_svc = state.app.server_versions();
    if versions_svc.feature_flags().await.use_local_catalog
        && versions_svc.metadata().active_generation().is_ok()
    {
        if let Err(err) = versions_svc
            .validate_base_selection(&request.mc_version, loader, loader_version.as_deref())
            .await
        {
            return match err {
                crate::server_versions::CatalogError::SelectionStale(msg) => Err(ApiError(
                    StatusCode::CONFLICT,
                    format!("selection_stale: {msg}"),
                )),
                crate::server_versions::CatalogError::BadRequest(msg) => Err(invalid(msg)),
                other => Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, other.to_string())),
            };
        }
    }
    // One installation at a time, held for the whole durable commit.
    let permit = state
        .install_gate
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::CONFLICT, "Another installation is active".into()))?;
    if state
        .app
        .list()
        .await
        .map_err(unavailable)?
        .iter()
        .any(|instance| instance.metadata.id == request.instance_id)
    {
        return Err(ApiError(StatusCode::CONFLICT, "Instance ID already exists".into()));
    }
    if state
        .app
        .config()
        .instances_root
        .join(&request.instance_id)
        .try_exists()
        .map_err(unavailable)?
    {
        return Err(ApiError(StatusCode::CONFLICT, "Instance destination directory already exists".into()));
    }
    let snapshot = state.create(
        actor.sub,
        "installation",
        json!({
            "name": request.name,
            "mc_version": request.mc_version,
            "loader": loader.map(loader_slug),
            "loader_version": loader_version,
        }),
    )?;
    let id = snapshot.get("id").and_then(Value::as_str).unwrap().to_string();
    let task = state.clone();
    tokio::spawn(async move {
        let result = task.run_base_install(&id, request, loader, loader_version).await;
        task.finish(&id, result);
        drop(permit);
    });
    Ok((StatusCode::ACCEPTED, Json(snapshot)))
}

async fn upload(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let content = headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !matches!(content.as_str(), "application/zip" | "application/octet-stream") {
        return Err(ApiError(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Expected a ZIP binary body (application/zip or application/octet-stream)".into(),
        ));
    }
    let limits = crate::installer::file_limits::FileLimits::from_store(state.config_store.as_ref()).await;
    if headers
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > limits.archive)
    {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("整合包超过配置上限 {} MB", limits.archive / 1024 / 1024),
        ));
    }
    // Filename is a display hint only; it is never used as a filesystem path.
    let raw_name = headers
        .get("x-mcs-filename")
        .and_then(|value| value.to_str().ok())
        .map(percent_decode)
        .unwrap_or_else(|| "archive.zip".into());
    let base_name: String = raw_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("archive.zip")
        .chars()
        .take(200)
        .collect();
    let filename = if base_name.trim().is_empty() { "archive.zip".to_string() } else { base_name };

    let snapshot = state.create(actor.sub, "import", json!({"filename": filename}))?;
    let id = snapshot.get("id").and_then(Value::as_str).unwrap().to_string();
    let Some(budget) = state.archive_budget().await else {
        state.finish(&id, Err("Retained archive quota reached".into()));
        return Err(ApiError(
            StatusCode::INSUFFICIENT_STORAGE,
            "导入包与人工上传缓存已达到配置的总量上限；请清理已完成任务".into(),
        ));
    };
    let allowed = budget.min(limits.archive) as usize;
    let mut guard = UploadGuard { state: state.clone(), id: id.clone(), armed: true };
    let archive = state.dir(&id).join("archive.zip");
    let streamed = tokio::time::timeout(UPLOAD_TIMEOUT, async {
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&archive)
            .await
            .map_err(|_| "Cannot create the archive file".to_string())?;
        let mut stream = body.into_data_stream();
        let mut size = 0usize;
        while let Some(chunk) = stream.next().await {
            if state.cancelled(&id) {
                return Err("Upload cancelled".to_string());
            }
            let chunk = chunk.map_err(|_| "Upload body interrupted".to_string())?;
            size = size
                .checked_add(chunk.len())
                .ok_or("Archive byte count overflow")?;
            if size > allowed {
                return Err(format!("整合包超过本次上传或剩余缓存配额（{} MB）", allowed / 1024 / 1024));
            }
            file.write_all(&chunk)
                .await
                .map_err(|_| "Cannot write the archive file".to_string())?;
        }
        if size == 0 {
            return Err("Empty archive".to_string());
        }
        file.sync_all().await.map_err(|_| "Cannot sync the archive file".to_string())?;
        Ok(())
    })
    .await;
    let result = match streamed {
        Ok(inner) => inner,
        Err(_) => Err("Upload timed out before completion".to_string()),
    };
    if let Err(error) = result {
        state.finish(&id, Err(error.clone()));
        let _ = std::fs::remove_file(&archive);
        guard.disarm();
        return Err(invalid(error));
    }
    guard.disarm();
    let task = state.clone();
    let job = id.clone();
    tokio::spawn(async move {
        task.analyze_job(job, None).await;
    });
    Ok((StatusCode::ACCEPTED, Json(snapshot)))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemoteRequest {
    pub(crate) provider: String,
    pub(crate) project_id: String,
    pub(crate) version_id: String,
    #[serde(default)]
    pub(crate) name: Option<String>,
}

async fn remote_import(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<RemoteRequest>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let Json(mut request) = payload.map_err(|error| invalid(error.body_text()))?;
    // Accept both `curseforge` and the `curse_forge` spelling used by some clients.
    request.provider = remote::normalize_provider(&request.provider);
    remote::validate(&request).map_err(invalid)?;
    let Some(budget) = state.archive_budget().await else {
        return Err(ApiError(
            StatusCode::INSUFFICIENT_STORAGE,
            "导入包与人工上传缓存已达到配置的总量上限；请清理已完成任务".into(),
        ));
    };
    let snapshot = state.create(
        actor.sub,
        "import",
        json!({"filename": format!("{}-{}.zip", request.provider, request.version_id), "remote_request": &request}),
    )?;
    let id = snapshot.get("id").and_then(Value::as_str).unwrap().to_string();
    let task = state.clone();
    tokio::spawn(async move {
        task.analyze_job(id, Some((request, budget))).await;
    });
    Ok((StatusCode::ACCEPTED, Json(snapshot)))
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallInput {
    import_id: String,
    name: String,
    instance_id: String,
    #[serde(default)]
    agree_eula: bool,
    #[serde(default = "default_sync_mod_info")]
    sync_mod_info: bool,
}

fn default_sync_mod_info() -> bool { true }
async fn install(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<InstallInput>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let Json(request) = payload.map_err(|error| invalid(error.body_text()))?;
    if !valid_id(&request.instance_id) || !valid_name(&request.name) {
        return Err(invalid(
            "instance_id must be 1..64 ASCII letters/digits/-/_ and name 1..200 characters without control characters",
        ));
    }
    let import = state.owned(&request.import_id, &actor.sub, "import")?;
    if import.snapshot.get("status").and_then(Value::as_str) != Some("succeeded") {
        return Err(ApiError(StatusCode::CONFLICT, "Import is not ready for installation".into()));
    }
    // One installation at a time, held for the whole durable commit.
    let permit = state
        .install_gate
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::CONFLICT, "Another installation is active".into()))?;
    if state
        .app
        .list()
        .await
        .map_err(unavailable)?
        .iter()
        .any(|instance| instance.metadata.id == request.instance_id)
    {
        return Err(ApiError(StatusCode::CONFLICT, "Instance ID already exists".into()));
    }
    if state
        .app
        .config()
        .instances_root
        .join(&request.instance_id)
        .try_exists()
        .map_err(unavailable)?
    {
        return Err(ApiError(StatusCode::CONFLICT, "Instance destination directory already exists".into()));
    }
    {
        let mut jobs = state.jobs.lock().map_err(unavailable)?;
        let record = jobs
            .get_mut(&request.import_id)
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Import not found".into()))?;
        if record.snapshot.get("status").and_then(Value::as_str) != Some("succeeded") || record.in_use {
            return Err(ApiError(StatusCode::CONFLICT, "Import is unavailable".into()));
        }
        record.in_use = true;
        state.persist(&request.import_id, record).map_err(unavailable)?;
    }
    let snapshot = match state.create(
        actor.sub.clone(),
        "installation",
        json!({"import_id": request.import_id, "name": request.name, "install_request": &request}),
    ) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let _ = state.mutate(&request.import_id, |record| record.in_use = false);
            return Err(error);
        }
    };
    let id = snapshot.get("id").and_then(Value::as_str).unwrap().to_string();
    let task = state.clone();
    tokio::spawn(async move {
        let result = task.run_install(&id, &request, import).await;
        task.finish_pack_install(&id, &request, result).await;
        let blocked = task.jobs.lock().ok()
            .and_then(|jobs| jobs.get(&id).map(|r| r.snapshot["status"] == "blocked"))
            .unwrap_or(false);
        let _ = task.mutate(&request.import_id, |record| record.in_use = blocked);
        if !blocked { let _ = std::fs::remove_dir_all(task.dir(&id).join("installer")); }
        drop(permit);
    });
    Ok((StatusCode::ACCEPTED, Json(snapshot)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AuthError;

    fn running_record() -> Record {
        Record {
            owner: "user:test".into(),
            kind: "import".into(),
            created: 0,
            next_seq: 1,
            snapshot: json!({"id": "x", "status": "running", "stage": "queued", "progress": 0, "logs": []}),
            origin: None,
            in_use: false,
            worker_active: true,
        }
    }

    fn idle_record(id: &str, kind: &str, status: &str, created: u64) -> Record {
        Record {
            owner: "user:test".into(),
            kind: kind.into(),
            created,
            next_seq: 1,
            snapshot: json!({"id": id, "status": status, "stage": "complete", "progress": 100, "logs": []}),
            origin: None,
            in_use: false,
            worker_active: false,
        }
    }

    #[test]
    fn repeated_cancel_and_reopen_never_exhausts_capacity() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mut jobs: HashMap<String, Record> = HashMap::new();
        // 17 cancel/reopen cycles: each cycle creates one job, then cancels it.
        // Idle tombstones must be swept so the next create is never a 429.
        for cycle in 0..17u64 {
            sweep(&mut jobs, root);
            evict_for_capacity(&mut jobs, root);
            assert!(jobs.len() < MAX_JOBS, "cycle {cycle} would return 429");
            let id = format!("{cycle:040x}");
            private_dir(&root.join(&id)).unwrap();
            jobs.insert(id.clone(), running_record());
            // Worker finishes; client cancels the finished job.
            let record = jobs.get_mut(&id).unwrap();
            record.worker_active = false;
            record.snapshot["status"] = json!("cancelled");
            record.snapshot["stage"] = json!("cancelled");
        }
        // The final sweep leaves no cancelled tombstones behind.
        sweep(&mut jobs, root);
        assert!(jobs.is_empty());
    }

    #[test]
    fn sweep_and_eviction_never_touch_active_jobs() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mut jobs: HashMap<String, Record> = HashMap::new();
        // A cancelled job whose worker is still writing must survive cleanup.
        let writing = format!("{:040x}", 1);
        private_dir(&root.join(&writing)).unwrap();
        let mut record = idle_record(&writing, "import", "cancelled", 1);
        record.worker_active = true;
        jobs.insert(writing.clone(), record);
        // An in-use import must survive too.
        let in_use = format!("{:040x}", 2);
        private_dir(&root.join(&in_use)).unwrap();
        let mut record = idle_record(&in_use, "import", "succeeded", 2);
        record.in_use = true;
        jobs.insert(in_use.clone(), record);
        // Fill the rest with idle tombstones.
        for index in 3..(MAX_JOBS as u64 + 5) {
            let id = format!("{index:040x}");
            private_dir(&root.join(&id)).unwrap();
            jobs.insert(id.clone(), idle_record(&format!("{index:040x}"), "import", "cancelled", index));
        }
        assert!(jobs.len() > MAX_JOBS);
        sweep(&mut jobs, root);
        evict_for_capacity(&mut jobs, root);
        assert!(jobs.contains_key(&writing), "worker-owned job must survive");
        assert!(jobs.contains_key(&in_use), "in-use job must survive");
        assert!(jobs.len() <= MAX_JOBS);
    }

    #[test]
    fn logs_are_sequenced_and_bounded() {
        let mut record = running_record();
        for index in 0..(MAX_LOGS + 50) {
            push_log(&mut record, "identify", "info", &format!("line {index}"));
        }
        let logs = record.snapshot["logs"].as_array().unwrap();
        assert_eq!(logs.len(), MAX_LOGS);
        assert_eq!(logs.first().unwrap()["seq"], json!(51));
        assert_eq!(logs.last().unwrap()["seq"], json!(MAX_LOGS + 50));
        assert!(logs
            .last()
            .unwrap()["message"]
            .as_str()
            .unwrap()
            .contains("line"));
    }

    #[test]
    fn filename_hint_is_sanitized() {
        assert_eq!(percent_decode("pack%20v2.zip"), "pack v2.zip");
        assert_eq!(percent_decode("bad%zz.zip"), "bad%zz.zip");
    }

    /// Builds a ZIP with `entries` tiny files so extraction progress can be
    /// observed deterministically without depending on wall-clock timing.
    fn write_entry_zip(path: &std::path::Path, entries: usize) {
        use std::io::Write as _;
        let file = std::fs::File::create(path).unwrap();
        let mut writer = zip::write::ZipWriter::new(file);
        for index in 0..entries {
            writer
                .start_file(
                    format!("mods/mod-{index}.jar"),
                    zip::write::FileOptions::<()>::default(),
                )
                .unwrap();
            writer.write_all(b"x").unwrap();
        }
        writer.finish().unwrap();
    }

    /// Extraction advances `progress_detail.current` while emitting only the
    /// semantic start/completion log lines (previously it logged one line per
    /// 64 entries).
    #[tokio::test]
    async fn extraction_progress_uses_few_log_lines() {
        let harness = base_harness().await;
        let state = harness.coordinator.clone();
        let snapshot = state
            .create("user:test".into(), "import", json!({"filename": "many.zip"}))
            .unwrap();
        let id = snapshot["id"].as_str().unwrap().to_string();
        let archive = harness._temp.path().join("many.zip");
        let dest = harness._temp.path().join("many-out");
        const ENTRIES: usize = 500;
        write_entry_zip(&archive, ENTRIES);

        // The two semantic lines `analyze` emits around extraction; the
        // extraction worker itself must not append any log line.
        state
            .log(&id, "extraction", 28.0, "Extracting archive into the private inspection directory")
            .unwrap();
        let (entries, bytes) = worker::extract_with_progress(state.clone(), &id, &archive, &dest)
            .await
            .unwrap();
        state
            .log(
                &id,
                "extraction",
                46.0,
                &format!("Archive extracted within the bounded limits ({entries} entries, {bytes} bytes)"),
            )
            .unwrap();

        assert_eq!(entries, ENTRIES);
        assert!(bytes > 0);
        let record = state.owned(&id, "user:test", "import").unwrap();
        let logs = record.snapshot["logs"].as_array().unwrap();
        assert_eq!(logs.len(), 2, "only the start and completion lines are logged");
        let detail = &record.snapshot["progress_detail"];
        assert_eq!(detail["unit"], "entries");
        assert_eq!(detail["current"], ENTRIES as u64);
        assert_eq!(detail["total"], ENTRIES as u64);
        // The task-list projection (and therefore every WS `task` frame) carries
        // the structured detail alongside `progress`.
        let projected = task_snapshot(&record);
        assert_eq!(projected["progress_detail"], *detail);
        assert_eq!(projected["progress"], 46.0);
    }

    /// Byte progress is streamed into `progress_detail` without appending a log
    /// line per chunk; the start/completion lines remain the only log output.
    #[tokio::test]
    async fn download_progress_updates_detail_without_logs() {
        let harness = base_harness().await;
        let state = harness.coordinator.clone();
        let snapshot = state
            .create("user:test".into(), "import", json!({"filename": "pack.zip"}))
            .unwrap();
        let id = snapshot["id"].as_str().unwrap().to_string();
        state
            .log(&id, "download", 8.0, "Downloading the selected provider archive")
            .unwrap();

        let log_count = state.owned(&id, "user:test", "import").unwrap().snapshot["logs"]
            .as_array()
            .unwrap()
            .len();
        let total = 4 * 1024 * 1024u64;
        for current in [1024u64, 256 * 1024, 1024 * 1024, total] {
            state
                .progress_detail(
                    &id,
                    "download",
                    8.0 + 14.0 * (current as f64 / total as f64),
                    json!({"current": current, "total": total, "unit": "bytes", "label": "downloading"}),
                )
                .unwrap();
        }

        let after = state.owned(&id, "user:test", "import").unwrap();
        assert_eq!(
            after.snapshot["logs"].as_array().unwrap().len(),
            log_count,
            "streaming byte progress must not append log lines"
        );
        assert_eq!(after.snapshot["progress_detail"]["unit"], "bytes");
        assert_eq!(after.snapshot["progress_detail"]["current"], total);
        assert_eq!(after.snapshot["progress_detail"]["total"], total);
    }

    #[tokio::test]
    async fn stream_broadcasts_log_and_finish_snapshots() {
        let harness = base_harness().await;
        let state = harness.coordinator.clone();
        let mut receiver = state.subscribe("user:test");

        // Creating a job announces it with the task-list shape (kind + created).
        let snapshot = state
            .create("user:test".into(), "import", json!({"filename": "pack.zip"}))
            .unwrap();
        let id = snapshot["id"].as_str().unwrap().to_string();
        let event = receiver.try_recv().unwrap();
        assert_eq!(event["type"], "task");
        assert_eq!(event["task"]["id"], id);
        assert_eq!(event["task"]["kind"], "import");
        assert!(event["task"]["created"].as_u64().unwrap() > 0);

        // A log line broadcasts the updated snapshot (stage/progress/logs).
        state.log(&id, "extraction", 46.0, "Archive extracted").unwrap();
        let event = receiver.try_recv().unwrap();
        assert_eq!(event["type"], "task");
        assert_eq!(event["task"]["id"], id);
        assert_eq!(event["task"]["stage"], "extraction");
        assert_eq!(event["task"]["progress"], 46.0);
        assert_eq!(event["task"]["kind"], "import");
        assert_eq!(
            event["task"]["logs"].as_array().unwrap().last().unwrap()["message"],
            "Archive extracted"
        );

        // Completion broadcasts the terminal snapshot with its result.
        state.finish(&id, Ok(json!({"instance": {"metadata": {"id": "done"}}})));
        let event = receiver.try_recv().unwrap();
        assert_eq!(event["type"], "task");
        assert_eq!(event["task"]["status"], "succeeded");
        assert_eq!(event["task"]["progress"], 100);
        assert_eq!(event["task"]["result"]["instance"]["metadata"]["id"], "done");
    }

    #[tokio::test]
    async fn stream_is_actor_scoped() {
        let harness = base_harness().await;
        let state = harness.coordinator.clone();
        let mut receiver_a = state.subscribe("user:a");
        let mut receiver_b = state.subscribe("user:b");

        // An event for actor A reaches A's receiver but never B's receiver.
        state.create("user:a".into(), "import", json!({"filename": "a.zip"})).unwrap();
        let event = receiver_a.try_recv().unwrap();
        assert_eq!(event["type"], "task");
        assert_eq!(event["task"]["kind"], "import");
        assert!(
            matches!(receiver_b.try_recv(), Err(broadcast::error::TryRecvError::Empty)),
            "actor B must not receive actor A's jobs"
        );
    }

    #[test]
    fn stream_initial_snapshot_is_newest_first_with_kind() {
        let mut jobs: HashMap<String, Record> = HashMap::new();
        let mut older = idle_record("older", "import", "succeeded", 10);
        older.owner = "user:a".into();
        let mut newer = idle_record("newer", "installation", "running", 20);
        newer.owner = "user:a".into();
        let mut other = idle_record("other", "import", "succeeded", 30);
        other.owner = "user:b".into();
        jobs.insert("older".into(), older);
        jobs.insert("newer".into(), newer);
        jobs.insert("other".into(), other);

        let tasks = task_snapshots(&jobs, "user:a");
        assert_eq!(tasks.len(), 2, "only the calling actor's jobs are listed");
        // Newest first, with the per-id snapshot shape plus kind/created.
        assert_eq!(tasks[0]["id"], "newer");
        assert_eq!(tasks[0]["kind"], "installation");
        assert_eq!(tasks[0]["created"], 20);
        assert!(tasks[0]["logs"].is_array());
        assert_eq!(tasks[1]["id"], "older");
        assert_eq!(tasks[1]["kind"], "import");
        assert_eq!(tasks[1]["created"], 10);
    }

    #[test]
    fn pack_install_defaults_to_post_install_sync_but_accepts_opt_out() {
        let base = json!({"import_id":"import","name":"Pack","instance_id":"pack","agree_eula":true});
        let default: InstallInput = serde_json::from_value(base.clone()).unwrap();
        assert!(default.sync_mod_info);
        let mut opted_out = base;
        opted_out["sync_mod_info"] = json!(false);
        assert!(!serde_json::from_value::<InstallInput>(opted_out).unwrap().sync_mod_info);
    }

    #[test]
    fn base_install_validation_rejects_bad_inputs() {
        let base = |kind: &str, mc: &str, loader: Option<&str>| BaseInstallInput {
            kind: kind.into(),
            mc_version: mc.into(),
            loader_version: loader.map(str::to_string),
            name: "My Server".into(),
            instance_id: "my-server".into(),
            agree_eula: false,
        };

        let (loader, version) = validate_base(&base("vanilla", "1.20.4", None)).unwrap();
        assert_eq!(loader, None);
        assert_eq!(version, None);
        // A stray loader_version is ignored for vanilla.
        assert!(validate_base(&base("vanilla", "1.20.4", Some("1.2.3"))).is_ok());
        let (loader, version) =
            validate_base(&base("neoforge", "1.20.4", Some("20.4.237"))).unwrap();
        assert_eq!(loader, Some(ModLoaderType::NeoForge));
        assert_eq!(version.as_deref(), Some("20.4.237"));

        // A stale picker or a direct client cannot register a 26.1.2 server as 26.1.
        assert!(validate_base(&base("neoforge", "26.1", Some("26.1.2.127"))).is_err());
        assert!(validate_base(&base("neoforge", "26.1.2", Some("26.1.2.127"))).is_ok());
        assert!(validate_base(&base("neoforge", "26.1", Some("26.1.0.19-beta"))).is_ok());
        assert!(validate_base(&base("neoforge", "26.1", Some("26.1.0.0-alpha.15+pre-3"))).is_err());

        // Unknown / unsupported kinds.
        for kind in ["paper", "", "NeoForge", "modded", "quilt"] {
            assert!(
                validate_base(&base(kind, "1.20.4", Some("1.0"))).is_err(),
                "kind {kind} must be rejected"
            );
        }
        // A non-vanilla kind requires a non-empty loader version.
        assert!(validate_base(&base("neoforge", "1.20.4", None)).is_err());
        assert!(validate_base(&base("forge", "1.20.4", Some(""))).is_err());
        assert!(validate_base(&base("fabric", "1.20.4", Some("bad version"))).is_err());
        // Bad mc_version: empty, traversal, illegal chars, too long.
        for mc in ["", "../etc", "1.20.4; rm", &"x".repeat(65)] {
            assert!(validate_base(&base("vanilla", mc, None)).is_err(), "mc {mc} must be rejected");
        }
    }

    struct NoopInspector;
    impl crate::application::ProcessInspector for NoopInspector {
        fn ensure_stopped(&self, _: &std::path::Path) -> Result<(), crate::application::AppError> {
            Ok(())
        }
        fn identity(&self, _: u32) -> Option<String> {
            None
        }
    }

    pub(super) struct BaseHarness {
        pub(super) coordinator: Arc<Coordinator>,
        pub(super) fetcher: Arc<crate::fetcher::MockModpackFetcher>,
        _temp: tempfile::TempDir,
    }

    pub(super) async fn base_harness() -> BaseHarness {
        use crate::application::{Application, ApplicationConfig, SqliteStore};
        use crate::fetcher::types::VanillaServerMeta;
        use crate::fetcher::MockModpackFetcher;
        use crate::jvm::{
            InMemoryJvmStore, JvmRuntime, JvmSource, JvmVendor, MockJvmDownloader, MockProbe,
            MockReleaseProvider,
        };

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let config = ApplicationConfig {
            database_path: root.join("state/db.sqlite"),
            instances_root: root.join("instances"),
            java_roots: vec![root.join("java")],
        };
        std::fs::create_dir_all(&config.java_roots[0]).unwrap();
        let java = config.java_roots[0].join("java");
        std::fs::write(
            &java,
            b"#!/bin/sh\nfor arg in \"$@\"; do if [ \"$arg\" = -version ]; then echo 'openjdk version \"17.0.10\" 2024-01-16' >&2; exit 0; fi; done\nmkdir -p libraries/net/neoforged/neoforge/20.4.237\nprintf '%s\\n' '-cp fixture' > libraries/net/neoforged/neoforge/20.4.237/unix_args.txt\nexit 0\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
        let app =
            Application::initialize_with_inspector(config.clone(), store, Arc::new(NoopInspector))
                .await
                .unwrap();

        let jvm_store = Arc::new(InMemoryJvmStore::new());
        jvm_store
            .save(&JvmRuntime {
                id: "system:java-17".into(),
                display_name: "Java 17".into(),
                source: JvmSource::System,
                java_path: java.clone(),
                home_path: config.java_roots[0].clone(),
                major_version: 17,
                full_version: "17.0.10".into(),
                vendor: JvmVendor::EclipseAdoptium,
                architecture: std::env::consts::ARCH.to_string(),
                is_jdk: true,
                detected_at: "now".into(),
            })
            .await
            .unwrap();
        let jvm_probe = Arc::new(MockProbe::new());
        jvm_probe
            .register_mock_output(
                java.clone(),
                "openjdk version \"17.0.10\" 2024-01-16\n".to_string(),
            )
            .await;

        let fetcher = Arc::new(MockModpackFetcher::new());
        fetcher
            .register_vanilla_meta(
                "1.20.4",
                VanillaServerMeta {
                    mc_version: "1.20.4".into(),
                    download_url: "https://mock.mojang/server.jar".into(),
                    sha1: "0123456789abcdef0123456789abcdef01234567".into(),
                    size_bytes: Some(100),
                },
            )
            .await;

        let config_store = app.config_store();
        config_store.set("fetcher", "mojang_manifest_url", crate::config::ConfigValue::String("http://127.0.0.1:1/mojang/manifest.json".into())).await.unwrap();
        let coordinator = Arc::new(Coordinator {
            app,
            root: root.join("imports"),
            jobs: Mutex::new(HashMap::new()),
            broadcasts: Mutex::new(HashMap::new()),
            install_gate: Arc::new(Semaphore::new(1)),
            analysis_gate: Arc::new(Semaphore::new(2)),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_millis(500))
                .build()
                .unwrap(),
            fetcher: fetcher.clone(),
            config_store,
            jvm_store,
            jvm_probe,
            jvm_release: Arc::new(MockReleaseProvider::new()),
            jvm_downloader: Arc::new(MockJvmDownloader::new()),
            runtimes_root: root.join("runtimes"),
        });
        BaseHarness { coordinator, fetcher, _temp: temp }
    }

    async fn wait_for_task(state: &Arc<Coordinator>, id: &str) -> Value {
        for _ in 0..400 {
            let record = state.owned(id, "user:test", "installation").unwrap();
            match record.snapshot.get("status").and_then(Value::as_str) {
                Some("succeeded") => return record.snapshot["result"].clone(),
                Some("failed") => panic!("job failed: {}", record.snapshot["error"]),
                _ => tokio::time::sleep(std::time::Duration::from_millis(25)).await,
            }
        }
        panic!("installation job did not finish in time");
    }

    async fn wait_gate_free(state: &Arc<Coordinator>) {
        for _ in 0..400 {
            if state.install_gate.available_permits() > 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("install gate was never released");
    }

    #[tokio::test]
    async fn pack_upgrade_cannot_replace_an_existing_instance_directory() {
        let harness = base_harness().await;
        let state = &harness.coordinator;
        let existing = state.app.config().instances_root.join("source-pack");
        std::fs::create_dir_all(&existing).unwrap();
        std::fs::write(existing.join("level.dat"), b"original").unwrap();
        let analysis = state.create("user:test".into(), "import", json!({})).unwrap();
        let id = analysis["id"].as_str().unwrap();
        state.mutate(id, |record| record.snapshot["status"] = json!("succeeded")).unwrap();

        let rejected = install(
            State(state.clone()),
            Extension(Actor { sub: "user:test".into(), username: "test".into() }),
            Ok(Json(InstallInput { import_id: id.into(), name: "New pack".into(), instance_id: "source-pack".into(), agree_eula: true, sync_mod_info: false })),
        ).await.unwrap_err();
        assert_eq!(rejected.0, StatusCode::CONFLICT);
        assert_eq!(std::fs::read(existing.join("level.dat")).unwrap(), b"original");
        assert!(!state.jobs.lock().unwrap()[id].in_use, "user can retry with a fresh ID");
    }

    #[tokio::test]
    async fn post_install_sync_runs_only_after_success_and_respects_opt_out() {
        let harness = base_harness().await;
        let state = &harness.coordinator;
        for (instance_id, automatic) in [("auto-sync", true), ("no-sync", false)] {
            let created = state.create("user:test".into(), "installation", json!({})).unwrap();
            let id = created["id"].as_str().unwrap();
            let installed = state.run_base_install(id, base_input("vanilla", None, instance_id), None, None).await.unwrap();
            let request = InstallInput { import_id: "source".into(), name: instance_id.into(), instance_id: instance_id.into(), agree_eula: true, sync_mod_info: automatic };
            state.finish_pack_install(id, &request, Ok(installed)).await;
            assert_eq!(state.jobs.lock().unwrap()[id].snapshot["status"], "succeeded");
            let operations = state.app.mod_operations();
            tokio::time::timeout(std::time::Duration::from_secs(10), operations.tasks.wait_idle()).await.unwrap();
            assert_eq!(operations.tasks.current(instance_id, crate::mod_operations::Kind::Sync).is_some(), automatic);
            let stored = state.app.get(instance_id).await.unwrap();
            let install_events = state.app.events(instance_id, 100).await.unwrap();
            let event = install_events.iter().find(|event| event.kind == "installation").unwrap();
            assert_eq!(event.details["log_kind"], "scan");
            let path = stored.metadata.instance_dir.join(".mcs/operations/install").join(format!("{}.log", event.log_id.as_ref().unwrap()));
            let log = std::fs::read_to_string(path).unwrap();
            assert!(log.contains("Registering the instance durably"));
            assert!(log.contains("实例注册已完成"));
            assert_eq!(stored.metadata.state, crate::instance::InstanceState::Stopped);
            assert!(stored.metadata.pid.is_none());
            if automatic {
                assert!(state.jobs.lock().unwrap()[id].snapshot["mod_info_sync"]["operation_id"].is_string());
                assert_eq!(operations.tasks.current(instance_id, crate::mod_operations::Kind::Sync).unwrap().status, crate::mod_operations::Status::Succeeded);
                assert_eq!(state.app.events(instance_id, 100).await.unwrap().iter().filter(|event| event.kind == "mod_sync").count(), 1);
            } else {
                assert!(!stored.metadata.instance_dir.join(".mcs/mod-metadata").exists());
                assert!(!stored.metadata.instance_dir.join(".mcs/operations/diagnose/report.json").exists());
            }
        }
        let created = state.create("user:test".into(), "installation", json!({})).unwrap();
        let id = created["id"].as_str().unwrap();
        let request = InstallInput { import_id: "source".into(), name: "failed".into(), instance_id: "failed".into(), agree_eula: true, sync_mod_info: true };
        state.finish_pack_install(id, &request, Err("installation failed".into())).await;
        assert_eq!(state.jobs.lock().unwrap()[id].snapshot["status"], "failed");
        assert!(state.app.mod_operations().tasks.current("failed", crate::mod_operations::Kind::Sync).is_none());
    }

    fn base_input(kind: &str, loader: Option<&str>, instance_id: &str) -> BaseInstallInput {
        BaseInstallInput {
            kind: kind.into(),
            mc_version: "1.20.4".into(),
            loader_version: loader.map(str::to_string),
            name: format!("Base {instance_id}"),
            instance_id: instance_id.into(),
            agree_eula: true,
        }
    }

    async fn submit(state: &Arc<Coordinator>, input: BaseInstallInput) -> Result<String, ApiError> {
        let (status, Json(snapshot)) = install_base(
            State(state.clone()),
            Extension(Actor { sub: "user:test".into(), username: "test".into() }),
            Ok(Json(input)),
        )
        .await?;
        assert_eq!(status, StatusCode::ACCEPTED);
        Ok(snapshot["id"].as_str().unwrap().to_string())
    }

    #[tokio::test]
    async fn base_install_vanilla_and_modded_reach_success_and_register() {
        let harness = base_harness().await;
        let state = harness.coordinator.clone();

        // Vanilla base server: real installer pipeline, durable registration.
        let vanilla_id = submit(&state, base_input("vanilla", None, "vanilla-one")).await.unwrap();
        let result = wait_for_task(&state, &vanilla_id).await;
        assert_eq!(result["instance"]["metadata"]["id"], "vanilla-one");
        assert!(state.app.config().instances_root.join("vanilla-one/server.jar").is_file());
        assert!(state.app.config().instances_root.join("vanilla-one/eula.txt").is_file());
        assert!(state.app.get("vanilla-one").await.is_ok());
        wait_gate_free(&state).await;

        // Modded base server (NeoForge 1.20.4).
        let modded_id = submit(&state, base_input("neoforge", Some("20.4.237"), "neoforge-one"))
            .await
            .unwrap();
        let result = wait_for_task(&state, &modded_id).await;
        assert_eq!(result["instance"]["metadata"]["id"], "neoforge-one");
        assert_eq!(result["instance"]["metadata"]["loader"], "neoforge");
        assert_eq!(result["instance"]["metadata"]["mc_version"], "1.20.4");
        assert!(state.app.get("neoforge-one").await.is_ok());
        wait_gate_free(&state).await;

        // A duplicate registered instance_id is rejected with 409.
        let error = submit(&state, base_input("vanilla", None, "vanilla-one")).await.unwrap_err();
        assert_eq!(error.0, StatusCode::CONFLICT);

        // A pre-existing destination directory is rejected with 409 too.
        std::fs::create_dir_all(state.app.config().instances_root.join("reserved-dir")).unwrap();
        let error = submit(&state, base_input("vanilla", None, "reserved-dir")).await.unwrap_err();
        assert_eq!(error.0, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn base_install_jobs_appear_in_the_task_list() {
        let harness = base_harness().await;
        let state = harness.coordinator.clone();
        let id = submit(&state, base_input("vanilla", None, "listed-one")).await.unwrap();
        wait_for_task(&state, &id).await;

        let Json(tasks) = list_tasks(
            State(state.clone()),
            Extension(Actor { sub: "user:test".into(), username: "test".into() }),
        )
        .await
        .unwrap();
        let tasks = tasks["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0]["id"], id);
        assert_eq!(tasks[0]["kind"], "installation");
        assert!(tasks[0]["created"].as_u64().unwrap() > 0);
        assert_eq!(tasks[0]["result"]["instance"]["metadata"]["id"], "listed-one");

        // Another actor never sees this job.
        let Json(other) = list_tasks(
            State(state.clone()),
            Extension(Actor { sub: "user:other".into(), username: "other".into() }),
        )
        .await
        .unwrap();
        assert!(other["tasks"].as_array().unwrap().is_empty());
    }

    struct AlwaysAdmin;
    #[async_trait::async_trait]
    impl Authenticator for AlwaysAdmin {
        async fn authenticate(&self, session: &str) -> Result<Actor, AuthError> {
            if session == "good" {
                Ok(Actor { sub: "user:test".into(), username: "test".into() })
            } else {
                Err(AuthError::Unauthorized)
            }
        }
    }

    async fn ok_handler() -> StatusCode {
        StatusCode::OK
    }

    #[tokio::test]
    async fn import_routes_enforce_session_origin_and_csrf() {
        let origin = "https://mcs.example.com".to_string();
        let router = auth::protected_router(
            Router::new().route("/api/imports", post(ok_handler)),
            Arc::new(AlwaysAdmin),
            origin.clone(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let client = reqwest::Client::new();

        let anonymous = client
            .post(format!("{base}/api/imports"))
            .header("origin", &origin)
            .header("x-mcs-request", "1")
            .send()
            .await
            .unwrap();
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

        let no_csrf = client
            .post(format!("{base}/api/imports"))
            .header("cookie", "mcs_session=good")
            .send()
            .await
            .unwrap();
        assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);

        let wrong_origin = client
            .post(format!("{base}/api/imports"))
            .header("cookie", "mcs_session=good")
            .header("origin", "https://evil.test")
            .header("x-mcs-request", "1")
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_origin.status(), StatusCode::FORBIDDEN);

        let accepted = client
            .post(format!("{base}/api/imports"))
            .header("cookie", "mcs_session=good")
            .header("origin", &origin)
            .header("x-mcs-request", "1")
            .send()
            .await
            .unwrap();
        assert_eq!(accepted.status(), StatusCode::OK);
    }
}
