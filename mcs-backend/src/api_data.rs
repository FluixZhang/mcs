//! Global backend data management API.
//!
//! Browses and safely cleans the **global** backend data areas (never
//! per-instance data). Every path is derived from the same
//! [`ApplicationConfig`] the rest of the process uses (the data root is the
//! grandparent of the database file, exactly like `application::service`), so
//! there is no second, drifting copy of the roots.
//!
//! Routes (all mounted behind [`crate::auth::protected_router`], so the write
//! route also requires the exact `Origin` + `X-MCS-Request: 1` CSRF pair):
//!
//! * `GET  /api/data` — a bounded summary of every managed area.
//! * `GET  /api/data/:area/entries?limit=&offset=` — the largest top-level
//!   entries of one area, sorted by size descending.
//! * `POST /api/data/:area/clean` — with an optional `{"dry_run": true}` body.
//!
//! Safety properties, shared by the walk, the browse and the clean:
//! * every walk is bounded by [`MAX_WALK_ENTRIES`] and reports `truncated`
//!   honestly instead of enumerating a huge tree;
//! * symlinks are never followed (`symlink_metadata` everywhere) and a removal
//!   never leaves the canonicalized area root;
//! * a non-cleanable or unknown area is refused with `400`, and a clean while an
//!   import/install is active (or an instance is mid-transition) is refused with
//!   `409`;
//! * `bridge_runtime` only removes run directories whose `ipc.sock` is no longer
//!   live, so a running bridge is never broken.

use crate::application::{Application, ApplicationConfig};
use crate::auth::{self, Authenticator};
use crate::instance::InstanceState;
use axum::{
    extract::{DefaultBodyLimit, Path as AxumPath, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

/// Hard cap on the number of filesystem nodes a single walk will examine. Once
/// reached the walk stops and reports `truncated` instead of enumerating a huge
/// tree (e.g. a multi-million-file download cache).
const MAX_WALK_ENTRIES: u64 = 200_000;
/// Default page size for the bounded entries browse.
const DEFAULT_ENTRIES_LIMIT: usize = 50;
/// Hard cap on the entries page size.
const MAX_ENTRIES_LIMIT: usize = 200;
/// Clean/browse bodies are tiny.
const JSON_BODY_LIMIT: usize = 64 * 1024;
/// Upper bound on import/install job directories scanned for the safety check.
const JOB_SCAN_LIMIT: usize = 4096;

/// Which physical area an entry refers to. Only [`AreaKind::BridgeRuntime`]
/// changes the clean semantics (live run directories are skipped).
#[derive(Clone, Copy, PartialEq, Eq)]
enum AreaKind {
    DownloadCache,
    UploadCache,
    InstallStaging,
    BridgeRuntime,
    BridgeArtifacts,
    ServerMetadata,
    JavaRuntimes,
    Instances,
    State,
    Logs,
}

/// One managed area: stable key, human metadata, clean policy and the
/// configuration-derived path resolver.
struct AreaSpec {
    key: &'static str,
    label: &'static str,
    description: &'static str,
    cleanable: bool,
    clean_hint: &'static str,
    kind: AreaKind,
    path: fn(&DataRoots) -> PathBuf,
}

/// The single source of truth for the exposed areas, in display order.
const AREAS: &[AreaSpec] = &[
    AreaSpec {
        key: "download_cache",
        label: "下载缓存",
        description: "内容寻址（CAS）的下载缓存，供安装/更新复用，可安全重建。",
        cleanable: true,
        clean_hint: "清理后不会影响已安装实例；下次安装/更新会按需重新下载。",
        kind: AreaKind::DownloadCache,
        path: |r| r.download_cache.clone(),
    },
    AreaSpec {
        key: "upload_cache",
        label: "上传缓存",
        description: "保留的导入归档与上传工作区（含历史导入任务记录）。",
        cleanable: true,
        clean_hint: "清理会移除保留的导入归档与任务记录；进行中的导入会被拒绝。",
        kind: AreaKind::UploadCache,
        path: |r| r.upload_cache.clone(),
    },
    AreaSpec {
        key: "install_staging",
        label: "安装暂存",
        description: "安装流程遗留的暂存目录（正常完成会自动清理）。",
        cleanable: true,
        clean_hint: "仅清理遗留暂存；正在进行的安装会被拒绝。",
        kind: AreaKind::InstallStaging,
        path: |r| r.install_staging.clone(),
    },
    AreaSpec {
        key: "bridge_runtime",
        label: "桥接运行时",
        description: "每次运行创建的桥接 IPC 套接字目录（<run_id>/ipc.sock）。",
        cleanable: true,
        clean_hint: "仅清理非活动的残留运行目录；正在运行的桥接会被跳过。",
        kind: AreaKind::BridgeRuntime,
        path: |r| r.bridge_runtime.clone(),
    },
    AreaSpec {
        key: "bridge_artifacts",
        label: "桥接制品库",
        description: "桥接模组构建的私有存储（CAS，.jar 及清单）。",
        cleanable: false,
        clean_hint: "请在“Bridge 文件”中管理。",
        kind: AreaKind::BridgeArtifacts,
        path: |r| r.bridge_artifacts.clone(),
    },
    AreaSpec {
        key: "server_metadata",
        label: "服务端版本元数据",
        description: "独立的 Minecraft / Forge / NeoForge / Fabric 本地版本元数据目录（catalog.sqlite）。",
        cleanable: false,
        clean_hint: "仅查看；请在“服务端版本元数据”子菜单中管理同步。",
        kind: AreaKind::ServerMetadata,
        path: |r| r.server_metadata.clone(),
    },
    AreaSpec {
        key: "java_runtimes",
        label: "Java 运行时",
        description: "已安装/托管的 JDK 运行时。",
        cleanable: false,
        clean_hint: "仅查看；请在安装流程中管理。",
        kind: AreaKind::JavaRuntimes,
        path: |r| r.java_runtimes.clone(),
    },
    AreaSpec {
        key: "instances",
        label: "实例数据",
        description: "全部实例数据的合计大小（世界、模组、配置等）。",
        cleanable: false,
        clean_hint: "这是实例级数据，请在实例管理中处理。",
        kind: AreaKind::Instances,
        path: |r| r.instances.clone(),
    },
    AreaSpec {
        key: "state",
        label: "状态数据库",
        description: "后端 SQLite 数据库（mcs.sqlite3）及其旁路文件。",
        cleanable: false,
        clean_hint: "仅查看；由后端自行维护。",
        kind: AreaKind::State,
        path: |r| r.state.clone(),
    },
    AreaSpec {
        key: "logs",
        label: "后端日志",
        description: "后端服务日志，同时输出到标准输出与 logs/mcs-backend.log。",
        cleanable: false,
        clean_hint: "仅查看；日志按 10 MiB 自动轮转，最多保留 4 个归档文件。",
        kind: AreaKind::Logs,
        path: |r| r.logs.clone(),
    },
];

fn find_area(key: &str) -> Option<&'static AreaSpec> {
    AREAS.iter().find(|area| area.key == key)
}

/// Resolved roots for every managed area, derived from [`ApplicationConfig`]
/// exactly like the rest of the process (never a hardcoded second copy).
#[derive(Clone)]
struct DataRoots {
    download_cache: PathBuf,
    upload_cache: PathBuf,
    install_staging: PathBuf,
    bridge_runtime: PathBuf,
    bridge_artifacts: PathBuf,
    server_metadata: PathBuf,
    java_runtimes: PathBuf,
    instances: PathBuf,
    state: PathBuf,
    logs: PathBuf,
}

impl DataRoots {
    /// Derive every root from the same application layout as its writer.
    fn from_config(config: &ApplicationConfig) -> Self {
        let db_parent = config
            .database_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| config.database_path.clone());
        let data_root = config.data_root();
        Self {
            download_cache: data_root.join("cache").join("cas"),
            upload_cache: data_root.join("imports"),
            install_staging: data_root.join("install-staging"),
            bridge_runtime: data_root.join("bridge-runtime"),
            bridge_artifacts: data_root.join("bridge-artifacts"),
            server_metadata: data_root.join(crate::server_metadata::store::DIR_NAME),
            java_runtimes: data_root.join("runtimes").join("java"),
            instances: config.instances_root.clone(),
            state: db_parent,
            logs: data_root.join("logs"),
        }
    }
}

struct DataState {
    app: Arc<Application>,
    roots: DataRoots,
}

// --- Bounded filesystem measurement ---------------------------------------

/// Result of a bounded walk. `nodes` counts every filesystem node (files,
/// directories and symlinks), `files` counts regular files only, and `bytes`
/// sums regular-file sizes.
#[derive(Default, Clone, Copy)]
struct Walk {
    nodes: u64,
    files: u64,
    bytes: u64,
    last_modified_ms: Option<u64>,
    truncated: bool,
}

fn modified_ms(meta: &std::fs::Metadata) -> Option<u64> {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
}

/// Measure `path` and its descendants with a shared `budget` (decremented per
/// examined node). Symlinks are counted but never followed, so a link can never
/// pull the walk outside the area.
fn measure(path: &Path, budget: &mut u64) -> Walk {
    let mut walk = Walk::default();
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return walk;
    };
    if *budget == 0 {
        walk.truncated = true;
        return walk;
    }
    *budget -= 1;
    walk.nodes = 1;
    walk.last_modified_ms = modified_ms(&meta);
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        return walk; // never follow
    }
    if file_type.is_dir() {
        let Ok(entries) = std::fs::read_dir(path) else {
            return walk;
        };
        for entry in entries {
            if *budget == 0 {
                walk.truncated = true;
                break;
            }
            let Ok(entry) = entry else { continue };
            let child = measure(&entry.path(), budget);
            walk.nodes = walk.nodes.saturating_add(child.nodes);
            walk.files = walk.files.saturating_add(child.files);
            walk.bytes = walk.bytes.saturating_add(child.bytes);
            walk.truncated |= child.truncated;
            if let Some(stamp) = child.last_modified_ms {
                walk.last_modified_ms = Some(walk.last_modified_ms.map_or(stamp, |current| current.max(stamp)));
            }
        }
    } else if file_type.is_file() {
        walk.files = 1;
        walk.bytes = meta.len();
    }
    walk
}

/// True when `root` is a real directory (a symlink or missing path is not a
/// managed area).
fn area_exists(root: &Path) -> bool {
    match std::fs::symlink_metadata(root) {
        Ok(meta) => !meta.file_type().is_symlink() && meta.is_dir(),
        Err(_) => false,
    }
}

// --- Summary ---------------------------------------------------------------

#[derive(Serialize)]
struct AreaSummary {
    key: &'static str,
    label: &'static str,
    description: &'static str,
    path: String,
    exists: bool,
    file_count: u64,
    total_bytes: u64,
    last_modified_ms: Option<u64>,
    cleanable: bool,
    clean_hint: &'static str,
    truncated: bool,
}

#[derive(Serialize)]
struct SummaryResponse {
    areas: Vec<AreaSummary>,
    /// Sum of the exposed areas' bytes. This is the managed subset, not the
    /// whole disk, and the UI labels it as such.
    total_bytes: u64,
    truncated: bool,
    generated_at_ms: u64,
}

fn build_summary(roots: &DataRoots) -> SummaryResponse {
    let mut areas = Vec::with_capacity(AREAS.len());
    let mut total_bytes = 0u64;
    let mut truncated = false;
    for spec in AREAS {
        let path = (spec.path)(roots);
        let exists = area_exists(&path);
        let walk = if exists {
            let mut budget = MAX_WALK_ENTRIES;
            measure(&path, &mut budget)
        } else {
            Walk::default()
        };
        total_bytes = total_bytes.saturating_add(walk.bytes);
        truncated |= walk.truncated;
        areas.push(AreaSummary {
            key: spec.key,
            label: spec.label,
            description: spec.description,
            path: path.to_string_lossy().into_owned(),
            exists,
            file_count: walk.files,
            total_bytes: walk.bytes,
            last_modified_ms: if exists { walk.last_modified_ms } else { None },
            cleanable: spec.cleanable,
            clean_hint: spec.clean_hint,
            truncated: walk.truncated,
        });
    }
    SummaryResponse {
        areas,
        total_bytes,
        truncated,
        generated_at_ms: modified_now_ms(),
    }
}

fn modified_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

// --- Bounded entries browse ------------------------------------------------

#[derive(Serialize, Clone)]
struct EntryView {
    name: String,
    path: String,
    is_dir: bool,
    size: u64,
    modified_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_count: Option<u64>,
}

#[derive(Serialize)]
struct EntriesResponse {
    area: String,
    entries: Vec<EntryView>,
    total_entries: usize,
    truncated: bool,
    limit: usize,
    offset: usize,
}

#[derive(Deserialize, Default)]
struct EntriesQuery {
    limit: Option<usize>,
    offset: Option<usize>,
}

fn build_entries(key: &str, root: &Path, limit: usize, offset: usize) -> EntriesResponse {
    let mut entries = Vec::new();
    let mut total_entries = 0usize;
    let mut truncated = false;
    let mut budget = MAX_WALK_ENTRIES;
    if area_exists(root) {
        if let Ok(children) = std::fs::read_dir(root) {
            for child in children {
                let Ok(child) = child else { continue };
                let child_path = child.path();
                let Ok(meta) = std::fs::symlink_metadata(&child_path) else {
                    continue;
                };
                if meta.file_type().is_symlink() {
                    continue; // never follow
                }
                total_entries += 1;
                if budget == 0 {
                    truncated = true;
                    continue;
                }
                let walk = measure(&child_path, &mut budget);
                truncated |= walk.truncated;
                let is_dir = meta.is_dir();
                entries.push(EntryView {
                    name: child.file_name().to_string_lossy().into_owned(),
                    path: child_path.to_string_lossy().into_owned(),
                    is_dir,
                    size: walk.bytes,
                    modified_ms: walk.last_modified_ms.or_else(|| modified_ms(&meta)),
                    file_count: is_dir.then_some(walk.files),
                });
            }
        }
    }
    entries.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    let available = entries.len();
    let start = offset.min(available);
    let end = start.saturating_add(limit).min(available);
    EntriesResponse {
        area: key.to_string(),
        entries: entries[start..end].to_vec(),
        total_entries,
        truncated,
        limit,
        offset,
    }
}

// --- Clean -----------------------------------------------------------------

#[derive(Deserialize, Default)]
struct CleanRequest {
    #[serde(default)]
    dry_run: bool,
}

#[derive(Default)]
struct CleanOutcome {
    removed_entries: u64,
    freed_bytes: u64,
    failed_entries: u64,
    truncated: bool,
}

/// True when `dir` is a bridge run directory whose `ipc.sock` still has a live
/// listener. A stale socket file (no listener) returns `false`, so it is a
/// leftover and may be removed. Connecting to a live socket is harmless: the
/// bridge runtime serves one connection at a time, so a probe that immediately
/// closes cannot displace a connected bridge.
#[cfg(unix)]
fn is_live_run_dir(dir: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    let socket = dir.join("ipc.sock");
    match std::fs::symlink_metadata(&socket) {
        Ok(meta) if meta.file_type().is_socket() => {
            std::os::unix::net::UnixStream::connect(&socket).is_ok()
        }
        _ => false,
    }
}

#[cfg(not(unix))]
fn is_live_run_dir(_dir: &Path) -> bool {
    false
}

/// Recursively remove one node, never following symlinks and never escaping the
/// canonicalized root. Returns `(nodes removed, regular-file bytes freed)`.
fn remove_node(path: &Path, canonical_root: &Path) -> std::io::Result<(u64, u64)> {
    if !path.starts_with(canonical_root) {
        return Err(std::io::Error::other("refusing to remove a path outside the area root"));
    }
    let meta = std::fs::symlink_metadata(path)?;
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        // Unlink the link itself; never resolve it.
        std::fs::remove_file(path)?;
        return Ok((1, 0));
    }
    if file_type.is_dir() {
        let mut nodes = 1u64;
        let mut bytes = 0u64;
        for child in std::fs::read_dir(path)? {
            let child = child?;
            let (child_nodes, child_bytes) = remove_node(&child.path(), canonical_root)?;
            nodes = nodes.saturating_add(child_nodes);
            bytes = bytes.saturating_add(child_bytes);
        }
        std::fs::remove_dir(path)?;
        Ok((nodes, bytes))
    } else {
        let bytes = if file_type.is_file() { meta.len() } else { 0 };
        std::fs::remove_file(path)?;
        Ok((1, bytes))
    }
}

/// Remove the *contents* of one area, keeping the area root. For
/// [`AreaKind::BridgeRuntime`] live run directories are skipped. A dry run
/// measures the same entries without touching the filesystem.
fn clean_area(root: &Path, kind: AreaKind, dry_run: bool) -> std::io::Result<CleanOutcome> {
    let mut outcome = CleanOutcome::default();
    if !area_exists(root) {
        return Ok(outcome);
    }
    let canonical_root = root.canonicalize()?;
    let mut budget = MAX_WALK_ENTRIES;
    for child in std::fs::read_dir(root)? {
        let child = child?;
        let child_path = child.path();
        if kind == AreaKind::BridgeRuntime && is_live_run_dir(&child_path) {
            continue;
        }
        if dry_run {
            let walk = measure(&child_path, &mut budget);
            outcome.removed_entries = outcome.removed_entries.saturating_add(walk.nodes);
            outcome.freed_bytes = outcome.freed_bytes.saturating_add(walk.bytes);
            outcome.truncated |= walk.truncated;
        } else {
            match remove_node(&child_path, &canonical_root) {
                Ok((nodes, bytes)) => {
                    outcome.removed_entries = outcome.removed_entries.saturating_add(nodes);
                    outcome.freed_bytes = outcome.freed_bytes.saturating_add(bytes);
                }
                Err(error) => {
                    tracing::warn!(%error, path = %child_path.display(), "data clean: entry removal failed");
                    outcome.failed_entries += 1;
                }
            }
        }
    }
    Ok(outcome)
}

// --- Safety gate -----------------------------------------------------------

/// The unsafe-state check for a real clean: refuse while an import/install job
/// is active, or while an instance is mid-transition. Running instances do not
/// block a clean (bridge runtime cleanup skips the live run directories).
async fn unsafe_reason(app: &Application, upload_root: &Path) -> Option<String> {
    if has_active_job(upload_root) {
        return Some("有导入或安装任务正在运行；为避免破坏正在进行的操作，暂不能清理。请等待任务完成。".into());
    }
    match app.list().await {
        Ok(instances) => {
            if instances.iter().any(|instance| {
                matches!(
                    instance.metadata.state,
                    InstanceState::Starting | InstanceState::Stopping
                )
            }) {
                return Some("有实例正在启动或停止；为避免与生命周期操作竞争，暂不能清理。请稍后重试。".into());
            }
        }
        Err(error) => {
            // A store that cannot be scanned is never treated as "safe".
            tracing::warn!(%error, "data clean: instance state scan failed");
            return Some("无法确认当前应用状态；为避免误删，暂不能清理。请稍后重试。".into());
        }
    }
    None
}

/// Scan the imports job directories for an active import/install. The on-disk
/// `job.json` is written by the imports coordinator; a `running` status (or a
/// live worker/in-use flag) means a clean would race it.
fn has_active_job(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    let mut examined = 0usize;
    for entry in entries.flatten() {
        if examined >= JOB_SCAN_LIMIT {
            break;
        }
        examined += 1;
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // Job directories are 40 hex characters (mirrors `api_imports`).
        if name.len() != 40 || !name.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            continue;
        }
        let Ok(bytes) = std::fs::read(path.join("job.json")) else {
            continue;
        };
        if bytes.len() > 4 * 1024 * 1024 {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let running = value
            .get("snapshot")
            .and_then(|snapshot| snapshot.get("status"))
            .and_then(|status| status.as_str())
            == Some("running");
        let worker = value
            .get("worker_active")
            .and_then(|flag| flag.as_bool())
            .unwrap_or(false);
        let in_use = value
            .get("in_use")
            .and_then(|flag| flag.as_bool())
            .unwrap_or(false);
        if running || worker || in_use {
            return true;
        }
    }
    false
}

// --- HTTP layer ------------------------------------------------------------

/// A structured API error: a stable machine code plus a human message.
struct DataApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl DataApiError {
    fn bad_request(message: String) -> Self {
        Self { status: StatusCode::BAD_REQUEST, code: "invalid_request", message }
    }
    fn conflict(message: String) -> Self {
        Self { status: StatusCode::CONFLICT, code: "state_conflict", message }
    }
    fn internal(message: String) -> Self {
        Self { status: StatusCode::INTERNAL_SERVER_ERROR, code: "internal_error", message }
    }
}

impl IntoResponse for DataApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"error": self.code, "message": self.message}))).into_response()
    }
}

/// Build the protected data-management router. The parent router mounts this.
pub fn router(app: Arc<Application>, authenticator: Arc<dyn Authenticator>, origin: String) -> Router {
    let roots = DataRoots::from_config(app.config());
    let state = Arc::new(DataState { app, roots });
    let routes = Router::new()
        .route("/api/data", get(summary))
        .route("/api/data/:area/entries", get(entries))
        .route("/api/data/:area/clean", post(clean))
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
        .with_state(state);
    auth::protected_router(routes, authenticator, origin)
}

async fn summary(State(state): State<Arc<DataState>>) -> Result<Json<SummaryResponse>, DataApiError> {
    let roots = state.roots.clone();
    let response = tokio::task::spawn_blocking(move || build_summary(&roots))
        .await
        .map_err(|_| DataApiError::internal("数据汇总任务异常终止".into()))?;
    Ok(Json(response))
}

async fn entries(
    State(state): State<Arc<DataState>>,
    AxumPath(area): AxumPath<String>,
    Query(query): Query<EntriesQuery>,
) -> Result<Json<EntriesResponse>, DataApiError> {
    let spec = find_area(&area).ok_or_else(|| DataApiError::bad_request(format!("未知的数据区域：{area}")))?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_ENTRIES_LIMIT)
        .clamp(1, MAX_ENTRIES_LIMIT);
    let offset = query.offset.unwrap_or(0);
    let root = (spec.path)(&state.roots);
    let key = spec.key.to_string();
    let response = tokio::task::spawn_blocking(move || build_entries(&key, &root, limit, offset))
        .await
        .map_err(|_| DataApiError::internal("条目浏览任务异常终止".into()))?;
    Ok(Json(response))
}

async fn clean(
    State(state): State<Arc<DataState>>,
    AxumPath(area): AxumPath<String>,
    body: Option<Json<CleanRequest>>,
) -> Result<Json<serde_json::Value>, DataApiError> {
    let spec = find_area(&area).ok_or_else(|| DataApiError::bad_request(format!("未知的数据区域：{area}")))?;
    if !spec.cleanable {
        return Err(DataApiError::bad_request(format!(
            "区域 {} 不可清理：{}",
            spec.key, spec.clean_hint
        )));
    }
    let dry_run = body.map(|Json(request)| request.dry_run).unwrap_or(false);
    if !dry_run {
        if let Some(reason) = unsafe_reason(&state.app, &state.roots.upload_cache).await {
            return Err(DataApiError::conflict(reason));
        }
    }
    let root = (spec.path)(&state.roots);
    let kind = spec.kind;
    let outcome = tokio::task::spawn_blocking(move || clean_area(&root, kind, dry_run))
        .await
        .map_err(|_| DataApiError::internal("清理任务异常终止".into()))?
        .map_err(|error| DataApiError::internal(format!("清理失败：{error}")))?;
    if dry_run {
        Ok(Json(json!({
            "area": spec.key,
            "dry_run": true,
            "would_remove_entries": outcome.removed_entries,
            "would_free_bytes": outcome.freed_bytes,
            "truncated": outcome.truncated,
        })))
    } else {
        let payload = json!({
            "area": spec.key,
            "dry_run": false,
            "removed_entries": outcome.removed_entries,
            "freed_bytes": outcome.freed_bytes,
            "failed_entries": outcome.failed_entries,
        });
        state.app.system_tasks().record_short(
            "data_area_clean",
            format!("清理数据区域 · {}", spec.label),
            if outcome.failed_entries > 0 { "partial" } else { "succeeded" },
            "completed",
            Some(payload.clone()),
            None,
            format!(
                "已清理 {}：移除 {} 项，释放 {}（失败 {} 项）",
                spec.label,
                outcome.removed_entries,
                crate::foundation_cache::format_bytes(outcome.freed_bytes),
                outcome.failed_entries
            ),
        );
        Ok(Json(payload))
    }
}

// --- Tests -----------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{AppError, ProcessInspector, SqliteStore};
    use crate::auth::{Actor, AuthError};
    use std::sync::Arc;

    struct NoopInspector;
    impl ProcessInspector for NoopInspector {
        fn ensure_stopped(&self, _: &Path) -> Result<(), AppError> {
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
            Ok(Actor { sub: "user:test".into(), username: "test".into() })
        }
    }

    fn test_roots(base: &Path) -> DataRoots {
        DataRoots {
            download_cache: base.join("cache/cas"),
            upload_cache: base.join("imports"),
            install_staging: base.join("install-staging"),
            bridge_runtime: base.join("bridge-runtime"),
            bridge_artifacts: base.join("bridge-artifacts"),
            server_metadata: base.join("server-metadata"),
            java_runtimes: base.join("runtimes/java"),
            instances: base.join("instances"),
            state: base.join("state"),
            logs: base.join("logs"),
        }
    }

    fn write_file(path: &Path, bytes: usize) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, vec![0u8; bytes]).unwrap();
    }

    #[test]
    fn summary_reports_areas_with_cleanable_flags() {
        let temp = tempfile::tempdir().unwrap();
        let roots = test_roots(temp.path());
        write_file(&roots.download_cache.join("ab/cdef"), 4096);
        write_file(&roots.upload_cache.join("job/archive.zip"), 1024);
        write_file(&roots.instances.join("srv/world/level.dat"), 512);

        let summary = build_summary(&roots);
        let keys: Vec<&str> = summary.areas.iter().map(|area| area.key).collect();
        assert_eq!(
            keys,
            vec![
                "download_cache",
                "upload_cache",
                "install_staging",
                "bridge_runtime",
                "bridge_artifacts",
                "server_metadata",
                "java_runtimes",
                "instances",
                "state",
                "logs",
            ]
        );
        let by_key = |key: &str| summary.areas.iter().find(|area| area.key == key).unwrap();
        assert!(by_key("download_cache").cleanable);
        assert!(by_key("upload_cache").cleanable);
        assert!(by_key("install_staging").cleanable);
        assert!(by_key("bridge_runtime").cleanable);
        assert!(!by_key("logs").cleanable);
        assert!(!by_key("bridge_artifacts").cleanable);
        assert!(!by_key("java_runtimes").cleanable);
        assert!(!by_key("instances").cleanable);
        assert!(!by_key("state").cleanable);

        assert!(by_key("download_cache").exists);
        assert_eq!(by_key("download_cache").total_bytes, 4096);
        assert_eq!(by_key("download_cache").file_count, 1);
        assert!(by_key("install_staging").exists == false);
        assert!(!by_key("java_runtimes").clean_hint.is_empty());
        // The total is the sum of the measured areas.
        assert_eq!(summary.total_bytes, 4096 + 1024 + 512);
    }

    #[test]
    fn dry_run_deletes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let roots = test_roots(temp.path());
        write_file(&roots.download_cache.join("aa/blob"), 2048);
        write_file(&roots.download_cache.join("bb/blob"), 512);

        let outcome = clean_area(&roots.download_cache, AreaKind::DownloadCache, true).unwrap();
        assert!(outcome.freed_bytes >= 2560);
        assert!(outcome.removed_entries >= 4); // 2 dirs + 2 files
        // Nothing was deleted.
        assert!(roots.download_cache.join("aa/blob").exists());
        assert!(roots.download_cache.join("bb/blob").exists());
    }

    #[test]
    fn real_clean_removes_contents_and_keeps_root() {
        let temp = tempfile::tempdir().unwrap();
        let roots = test_roots(temp.path());
        write_file(&roots.install_staging.join("staging_one/a"), 100);
        write_file(&roots.install_staging.join("staging_two/b"), 200);

        let outcome = clean_area(&roots.install_staging, AreaKind::InstallStaging, false).unwrap();
        assert!(outcome.freed_bytes >= 300);
        assert!(roots.install_staging.exists(), "the area root must survive");
        assert_eq!(std::fs::read_dir(&roots.install_staging).unwrap().count(), 0);
    }

    #[test]
    fn symlink_inside_area_is_not_followed() {
        let temp = tempfile::tempdir().unwrap();
        let roots = test_roots(temp.path());
        let outside = temp.path().join("outside");
        write_file(&outside.join("precious.dat"), 4096);
        std::fs::create_dir_all(&roots.upload_cache).unwrap();
        write_file(&roots.upload_cache.join("keep/archive.zip"), 64);
        std::os::unix::fs::symlink(&outside, roots.upload_cache.join("escape")).unwrap();

        let outcome = clean_area(&roots.upload_cache, AreaKind::UploadCache, false).unwrap();
        assert!(outcome.freed_bytes >= 64);
        // The link is unlinked but its target is untouched.
        assert!(!roots.upload_cache.join("escape").exists());
        assert!(outside.join("precious.dat").exists());
        assert_eq!(std::fs::read(&outside.join("precious.dat")).unwrap().len(), 4096);
    }

    #[test]
    fn entries_are_bounded_by_limit_and_sorted_by_size() {
        let temp = tempfile::tempdir().unwrap();
        let roots = test_roots(temp.path());
        for index in 0..10 {
            write_file(&roots.download_cache.join(format!("blob{index}")), 100 * (index + 1));
        }
        let view = build_entries("download_cache", &roots.download_cache, 3, 0);
        assert_eq!(view.entries.len(), 3);
        assert_eq!(view.total_entries, 10);
        assert_eq!(view.entries[0].size, 1000);
        assert_eq!(view.entries[1].size, 900);
        assert_eq!(view.entries[2].size, 800);

        let next = build_entries("download_cache", &roots.download_cache, 3, 3);
        assert_eq!(next.offset, 3);
        assert_eq!(next.entries[0].size, 700);
    }

    #[test]
    fn bridge_runtime_cleanup_skips_a_live_run_directory() {
        let temp = tempfile::tempdir().unwrap();
        let roots = test_roots(temp.path());
        std::fs::create_dir_all(&roots.bridge_runtime).unwrap();

        // A live run: a real bound socket. Keep the listener alive for the probe.
        let live = roots.bridge_runtime.join("live_run");
        std::fs::create_dir_all(&live).unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(live.join("ipc.sock")).unwrap();

        // A stale run: a socket file with no listener.
        let stale = roots.bridge_runtime.join("stale_run");
        std::fs::create_dir_all(&stale).unwrap();
        write_file(&stale.join("ipc.sock"), 0);

        // A bare leftover directory with no socket at all.
        let empty = roots.bridge_runtime.join("empty_run");
        std::fs::create_dir_all(&empty).unwrap();

        let outcome = clean_area(&roots.bridge_runtime, AreaKind::BridgeRuntime, false).unwrap();
        assert!(live.exists(), "a live run directory must never be removed");
        assert!(live.join("ipc.sock").exists());
        assert!(!stale.exists(), "a stale socket directory is a leftover");
        assert!(!empty.exists(), "a socket-less leftover directory is a leftover");
        assert!(outcome.removed_entries >= 2);
    }

    async fn spawn_router(app: Arc<Application>) -> String {
        let router = router(app, Arc::new(StubAuth), "http://localhost:3000".into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn clean_refuses_non_cleanable_and_unknown_areas() {
        let (app, temp) = empty_application().await;
        let log = temp.path().join("logs/mcs-backend.log");
        write_file(&log, 32);
        let base = spawn_router(app).await;
        let client = reqwest::Client::new();
        let post = |area: &str| {
            client
                .post(format!("{base}/api/data/{area}/clean"))
                .header("Cookie", "mcs_session=test")
                .header("Origin", "http://localhost:3000")
                .header("X-MCS-Request", "1")
                .header("Content-Type", "application/json")
                .body("{}")
                .send()
        };

        for area in ["state", "instances", "bridge_artifacts", "java_runtimes", "logs", "config", "nope"] {
            let response = post(area).await.unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST, "area={area}");
        }
        assert_eq!(std::fs::metadata(log).unwrap().len(), 32);
    }

    #[tokio::test]
    async fn write_requires_csrf_headers_and_dry_run_is_read_only() {
        let (app, temp) = empty_application().await;
        let root = temp.path().canonicalize().unwrap();
        write_file(&root.join("cache/cas/aa/blob"), 4096);
        let base = spawn_router(app).await;
        let client = reqwest::Client::new();

        // GET summary needs only the session cookie.
        let summary = client
            .get(format!("{base}/api/data"))
            .header("Cookie", "mcs_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(summary.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = summary.json().await.unwrap();
        assert_eq!(body["areas"].as_array().unwrap().len(), AREAS.len());

        // A write without the CSRF pair is rejected by the shared middleware.
        let no_csrf = client
            .post(format!("{base}/api/data/download_cache/clean"))
            .header("Cookie", "mcs_session=test")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(no_csrf.status(), reqwest::StatusCode::FORBIDDEN);

        // Dry run reports a figure but deletes nothing.
        let dry = client
            .post(format!("{base}/api/data/download_cache/clean"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .header("Content-Type", "application/json")
            .body(r#"{"dry_run": true}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(dry.status(), reqwest::StatusCode::OK);
        let dry_body: serde_json::Value = dry.json().await.unwrap();
        assert_eq!(dry_body["dry_run"], true);
        assert_eq!(dry_body["would_free_bytes"], 4096);
        assert!(root.join("cache/cas/aa/blob").exists());

        // A real clean removes the contents but keeps the area root.
        let real = client
            .post(format!("{base}/api/data/download_cache/clean"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .header("Content-Type", "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(real.status(), reqwest::StatusCode::OK);
        let real_body: serde_json::Value = real.json().await.unwrap();
        assert_eq!(real_body["dry_run"], false);
        assert_eq!(real_body["freed_bytes"], 4096);
        assert!(root.join("cache/cas").is_dir());
        assert_eq!(std::fs::read_dir(root.join("cache/cas")).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn entries_endpoint_is_bounded_by_limit() {
        let (app, temp) = empty_application().await;
        let root = temp.path().canonicalize().unwrap();
        for index in 0..12 {
            write_file(&root.join(format!("cache/cas/blob{index}")), 10 * (index + 1));
        }
        let base = spawn_router(app).await;
        let client = reqwest::Client::new();

        let response = client
            .get(format!("{base}/api/data/download_cache/entries?limit=5"))
            .header("Cookie", "mcs_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = response.json().await.unwrap();
        let entries = body["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 5);
        assert_eq!(body["total_entries"], 12);
        assert_eq!(body["limit"], 5);
        // Sorted largest first.
        assert_eq!(entries[0]["size"], 120);
        assert_eq!(entries[4]["size"], 80);

        // A request above the cap is clamped to MAX_ENTRIES_LIMIT.
        let clamped = client
            .get(format!("{base}/api/data/download_cache/entries?limit=9999"))
            .header("Cookie", "mcs_session=test")
            .send()
            .await
            .unwrap();
        let clamped_body: serde_json::Value = clamped.json().await.unwrap();
        assert_eq!(clamped_body["limit"], MAX_ENTRIES_LIMIT);
    }
}
