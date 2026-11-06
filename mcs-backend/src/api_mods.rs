//! Per-instance mod management (MVP): list, inspect, enable, disable and delete
//! the jars in an instance's `mods/` directory.
//!
//! Routes (all behind [`crate::auth::protected_router`], so writes additionally
//! require the exact `Origin` + `X-MCS-Request: 1` CSRF pair):
//!
//! * `GET    /api/instances/:id/mods`            — full list + counts.
//! * `GET    /api/instances/:id/mods/:file`      — one entry (full dependency list).
//! * `POST   /api/instances/:id/mods/:file/disable` — body `{}`; returns the updated entry.
//! * `POST   /api/instances/:id/mods/:file/enable`  — body `{ "force": false }`.
//! * `DELETE /api/instances/:id/mods/:file`      — `204 No Content`.
//!
//! # State model
//! Enabled/disabled is authoritative from the FILENAME, and only two exact
//! suffixes are recognised:
//!
//! * `<name>.jar`                        → enabled;
//! * `<name>.jar.disabled`               → disabled by the user;
//! * `<name>.jar.client-only-disabled`   → disabled by the platform (this is the
//!   existing installer convention, kept intact so the installer keeps working).
//!
//! The human reason behind a platform disable is recorded in
//! `<instance>/.mcs/mods-state.json` (a flat `file → {by, reason, detail,
//! at_ms}` map written atomically with mode `0600`). When that record is absent
//! the `by`/`reason` are derived from the suffix and `disabled_detail` is
//! reported as `null` rather than inventing text.
//!
//! # Safety rules (hard requirements)
//! * No write is accepted unless the instance is `Stopped` or `Crashed` (a
//!   genuinely dead process owns nothing, so its files are free); a live or
//!   mid-transition instance (`Starting`/`Running`/`Stopping`) is a `409` — no
//!   queuing and no "apply on restart".
//! * A `Crashed` instance whose process ownership the supervisor cannot prove
//!   (`recovery_required`, e.g. after a backend restart) is refused too: the
//!   platform never adopts or kills a stored PID, so an unknown JVM may still
//!   be reading `mods/`; the operator must recover (confirm stopped) first.
//! * A platform-disabled mod can only be enabled with `force: true`, and the
//!   caller receives a Chinese warning explaining why with a clear code. An
//!   `incompatible` mod likewise needs `force: true`.
//! * Deleting the mc-bridge companion (`mcs-bridge-companion.jar`) is forbidden
//!   (`409`); the companion is never touched, only reported.
//! * Every path is sanitised (no `/`, `\`, `..`, empty, hidden, or a name
//!   without a known `.jar` suffix), resolved strictly inside `mods/`, and
//!   symlinks are never followed.
//!
//! # Change recording
//! The durable instance-event mechanism has no suitable kind for mod changes
//! (its kinds are start/stop/crash/recover/install/bridge_*), and this module
//! must not invent an events schema, so every accepted change emits a structured
//! `tracing::info!` line instead.
//!
//! # Provider metadata (reserved)
//! Every entry reserves the provider-enrichment fields (`icon_url`, `provider`,
//! …). They are always `null`/empty in this MVP; nothing is fetched or invented.
//! The file hashes providers actually index (`sha1`, `sha512`, and the
//! CurseForge `murmur2` fingerprint) are computed here, once per file, so a
//! later enrichment pass never has to re-read every jar.

use crate::application::{AppError, Application};
use crate::auth::{self, Authenticator};
use crate::instance::InstanceState;
use crate::mod_enrichment::{EnrichmentConfig, EnrichmentError, EnrichmentService, Provider as EnrichProvider};
use crate::mod_scanner::{
    curseforge_fingerprint, hash_file, icon_route, murmur2_32, CachedFile, Enrichment,
    ModHashes as Hashes, ModScanner, PlatformAssociation, RefreshRequest, ScanError, ScanEvent,
    ScanJournal, ScanMode, ScanRequest, ScanRunView, ScanStatusView, ScanTrigger, ScannerConfig,
};
use crate::modmeta::{self, ModEnvironment, ModMetadata};
use crate::modpack::ModLoaderType;
use async_trait::async_trait;
use axum::{
    body::Body,
    extract::{rejection::JsonRejection, DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

/// Suffix appended after `.jar` for a platform disable (installer convention).
const PLATFORM_SUFFIX: &str = ".client-only-disabled";
/// Suffix appended after `.jar` for a user disable.
const USER_SUFFIX: &str = ".disabled";
/// The managed bridge companion jar; never modified, only reported.
pub(crate) const BRIDGE_COMPANION: &str = "mcs-bridge-companion.jar";
/// Internal per-instance metadata directory.
const MCS_DIR: &str = ".mcs";
const STATE_FILE: &str = "mods-state.json";
/// Upper bound for the state file we read back.
const MAX_STATE_BYTES: u64 = 1024 * 1024;
/// Bodies are tiny; keep them bounded.
const JSON_BODY_LIMIT: usize = 64 * 1024;

// ---------------------------------------------------------------------------
// Router & Scanner Journal
// ---------------------------------------------------------------------------

struct AppScanJournal {
    app: Arc<Application>,
}

#[async_trait]
impl ScanJournal for AppScanJournal {
    async fn record(&self, event: ScanEvent) -> Result<(), String> {
        self.app
            .record_mod_event(
                &event.instance_id,
                &event.kind,
                event.message,
                event.log_id,
                event.details,
            )
            .await
            .map_err(|error| error.to_string())
    }

    async fn begin_log(&self, instance_id: &str, scan_id: &str, header: &str) -> Result<(), String> {
        self.app
            .begin_scan_log(instance_id, scan_id, header)
            .await
            .map_err(|error| error.to_string())
    }

    async fn append_log(
        &self,
        instance_id: &str,
        scan_id: &str,
        lines: &[String],
    ) -> Result<(), String> {
        self.app
            .append_scan_log(instance_id, scan_id, lines)
            .await
            .map_err(|error| error.to_string())
    }

    async fn finish_log(
        &self,
        instance_id: &str,
        scan_id: &str,
        lines: &[String],
    ) -> Result<(), String> {
        self.app
            .finish_scan_log(instance_id, scan_id, lines)
            .await
            .map_err(|error| error.to_string())
    }
}

struct ModsState {
    app: Arc<Application>,
    scanner: Arc<ModScanner>,
    enrichment: Option<Arc<EnrichmentService>>,
}

pub fn router(
    app: Arc<Application>,
    authenticator: Arc<dyn Authenticator>,
    origin: String,
) -> Router {
    let db_path = &app.config().database_path;
    let mut scanner_cfg = ScannerConfig::from_database_path(db_path);
    #[cfg(test)]
    {
        if std::env::var_os("MCS_MODS_ENRICH").is_none() {
            scanner_cfg.enrich_enabled = false;
        }
    }
    let data_root = db_path
        .parent()
        .and_then(|p| p.parent())
        .or_else(|| db_path.parent())
        .map(FsPath::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut enrich_cfg = EnrichmentConfig::from_env(&data_root);
    enrich_cfg.assets_dir = scanner_cfg.asset_root.clone();
    let enrichment = EnrichmentService::new(enrich_cfg).ok().map(Arc::new);
    let journal: Arc<dyn ScanJournal> = Arc::new(AppScanJournal { app: app.clone() });
    let scanner = match &enrichment {
        Some(service) => ModScanner::open_with(scanner_cfg, service.clone(), journal),
        None => ModScanner::open(scanner_cfg).with_journal(journal),
    };
    let scanner_for_recover = scanner.clone();
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            let _ = scanner_for_recover.recover_interrupted().await;
        });
    }
    routes(
        Arc::new(ModsState {
            app,
            scanner,
            enrichment,
        }),
        authenticator,
        origin,
    )
}

fn routes(state: Arc<ModsState>, authenticator: Arc<dyn Authenticator>, origin: String) -> Router {
    let routes = Router::new()
        .route("/api/instances/:id/mods", get(list_mods))
        .route(
            "/api/instances/:id/mods/scan",
            get(get_scan_status).post(start_scan),
        )
        .route(
            "/api/instances/:id/mods/:file",
            get(get_mod).delete(delete_mod),
        )
        .route("/api/instances/:id/mods/:file/disable", post(disable_mod))
        .route("/api/instances/:id/mods/:file/enable", post(enable_mod))
        .route("/api/instances/:id/mods/:file/refresh", post(refresh_mod))
        .route(
            "/api/instances/:id/mods/:file/description",
            get(get_mod_description),
        )
        .route("/api/mod-assets/:key", get(get_mod_asset))
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
        .with_state(state);
    auth::protected_router(routes, authenticator, origin)
}
// ---------------------------------------------------------------------------
// Transport error
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum ApiError {
    App(AppError),
    Mods(ModsError),
}

impl From<AppError> for ApiError {
    fn from(error: AppError) -> Self {
        ApiError::App(error)
    }
}

impl From<ModsError> for ApiError {
    fn from(error: ModsError) -> Self {
        ApiError::Mods(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, body) = match self {
            ApiError::App(AppError::NotFound) => (
                StatusCode::NOT_FOUND,
                json!({"error": "not_found", "message": "实例不存在"}),
            ),
            ApiError::App(AppError::Conflict(message)) => (
                StatusCode::CONFLICT,
                json!({"error": "state_conflict", "message": message}),
            ),
            ApiError::App(AppError::Invalid(message)) => (
                StatusCode::BAD_REQUEST,
                json!({"error": "invalid_request", "message": message}),
            ),
            ApiError::App(AppError::Preflight(_)) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"error": "preflight_failed", "message": "预检查未通过"}),
            ),
            ApiError::App(AppError::Unavailable) => (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": "application_unavailable", "message": "应用存储或进程监管暂不可用"}),
            ),
            ApiError::Mods(ModsError::NotFound) => (
                StatusCode::NOT_FOUND,
                json!({"error": "not_found", "message": "模组文件不存在"}),
            ),
            ApiError::Mods(ModsError::Invalid(message)) => (
                StatusCode::BAD_REQUEST,
                json!({"error": "invalid_file", "message": message}),
            ),
            ApiError::Mods(ModsError::NotStopped { state }) => (
                StatusCode::CONFLICT,
                json!({
                    "error": "state_conflict",
                    "message": not_stopped_message(state),
                }),
            ),
            ApiError::Mods(ModsError::RecoveryRequired) => (
                StatusCode::CONFLICT,
                json!({
                    "error": "state_conflict",
                    "message": "实例崩溃后进程归属未知，无法确认旧进程是否仍在运行或读写实例目录。请先执行恢复操作（确认实例已停止）后再修改模组。"
                }),
            ),
            ApiError::Mods(ModsError::BridgeProtected { action }) => (
                StatusCode::CONFLICT,
                json!({
                    "error": "bridge_protected",
                    "message": format!(
                        "禁止{}平台桥接模组（{BRIDGE_COMPANION}）：它是实例与平台通信的必需组件，删除或改动会导致桥接失效。",
                        action
                    )
                }),
            ),
            ApiError::Mods(ModsError::ForceRequired { message, reason }) => (
                StatusCode::CONFLICT,
                json!({
                    "error": "force_required",
                    "reason": reason,
                    "force_required": true,
                    "message": message
                }),
            ),
            ApiError::Mods(ModsError::AlreadyInState { enabled }) => (
                StatusCode::CONFLICT,
                json!({
                    "error": "state_conflict",
                    "message": if enabled { "该模组已经处于启用状态。" } else { "该模组已经处于禁用状态。" }
                }),
            ),
            ApiError::Mods(ModsError::Io(message)) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": "io_error", "message": message}),
            ),
            ApiError::Mods(ModsError::Scan(ScanError::NotFound)) => (
                StatusCode::NOT_FOUND,
                json!({"error": "not_found", "message": "模组文件不存在"}),
            ),
            ApiError::Mods(ModsError::Scan(ScanError::Invalid(message))) => (
                StatusCode::BAD_REQUEST,
                json!({"error": "invalid_request", "message": message}),
            ),
            ApiError::Mods(ModsError::Scan(ScanError::Unavailable)) => (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": "scanner_unavailable", "message": "模组扫描服务暂不可用"}),
            ),
            ApiError::Mods(ModsError::Scan(other)) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": "scan_error", "message": other.to_string()}),
            ),
            ApiError::Mods(ModsError::NotAssociated) => (
                StatusCode::NOT_FOUND,
                json!({"error": "not_associated", "message": "该模组未关联对应的平台项目，无法获取平台详细介绍。"}),
            ),
            ApiError::Mods(ModsError::Enrichment(EnrichmentError::InvalidProviderId { .. })) => (
                StatusCode::BAD_REQUEST,
                json!({"error": "invalid_provider_id", "message": "关联的平台项目标识无效"}),
            ),
            ApiError::Mods(ModsError::Enrichment(EnrichmentError::MissingApiKey)) => (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": "missing_api_key", "message": "服务端未配置 CurseForge API Key，无法获取 CurseForge 详细介绍。"}),
            ),
            ApiError::Mods(ModsError::Enrichment(other)) => (
                StatusCode::BAD_GATEWAY,
                json!({"error": "provider_error", "message": format!("无法从平台获取详细介绍：{other}")}),
            ),
        };
        (status, Json(body)).into_response()
    }
}

#[derive(Debug)]
enum ModsError {
    NotFound,
    Invalid(String),
    /// The instance is live or mid-transition; `state` names the actual state.
    NotStopped { state: InstanceState },
    /// `Crashed` with unknown process ownership; recovery is required first.
    RecoveryRequired,
    BridgeProtected { action: &'static str },
    ForceRequired { message: String, reason: String },
    AlreadyInState { enabled: bool },
    Io(String),
    Scan(ScanError),
    NotAssociated,
    Enrichment(EnrichmentError),
}

impl From<ScanError> for ApiError {
    fn from(error: ScanError) -> Self {
        ApiError::Mods(ModsError::Scan(error))
    }
}
// ---------------------------------------------------------------------------
// Response shapes
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Clone, Default, PartialEq, Eq)]
struct Counts {
    total: usize,
    enabled: usize,
    disabled_user: usize,
    disabled_platform: usize,
    incompatible: usize,
    missing_deps: usize,
    disabled_deps: usize,
    version_mismatch_deps: usize,
    conflicts: usize,
    duplicate: usize,
    unparsed: usize,
}

#[derive(Debug, Serialize, Clone)]
struct DependencyEntry {
    mod_id: String,
    kind: &'static str,
    satisfied: bool,
    version_range: Option<String>,
    satisfied_by: Option<String>,
    /// `satisfied` | `missing` | `disabled` | `version_mismatch` | `conflict` |
    /// `no_problem`. See [`resolve_dependency`].
    status: &'static str,
    /// Short Chinese label for `status` (never contains trailing punctuation).
    status_label: &'static str,
    /// The jar that was found to provide/reference this dependency, when any.
    provider_file: Option<String>,
    provider_version: Option<String>,
    /// Whether the found provider is enabled; `null` when nothing was found.
    provider_enabled: Option<bool>,
}

#[derive(Debug, Serialize, Clone)]
struct ModEntry {
    file: String,
    path: String,
    size: u64,
    modified_ms: i64,
    sha256: String,
    hashes: Hashes,
    enabled: bool,
    disabled_reason: Option<&'static str>,
    disabled_reason_label: Option<&'static str>,
    disabled_by: Option<&'static str>,
    disabled_detail: Option<String>,
    disabled_at_ms: Option<u64>,
    mod_id: Option<String>,
    name: Option<String>,
    version: Option<String>,
    authors: Vec<String>,
    description: Option<String>,
    environment: Option<&'static str>,
    source: &'static str,
    pack_project_id: Option<u64>,
    pack_file_id: Option<u64>,
    dependencies: Vec<DependencyEntry>,
    mc_range: Option<String>,
    loader_range: Option<String>,
    compatible: bool,
    incompatible_reason: Option<String>,
    duplicate_of: Option<String>,
    parse_error: Option<String>,
    is_bridge: bool,
    deletable: bool,
    toggleable: bool,
    // Provider enrichment & associations.
    platforms: Vec<PlatformAssociation>,
    preferred_provider: Option<String>,
    icon_url: Option<String>,
    provider: Option<String>,
    provider_mod_id: Option<String>,
    provider_file_id: Option<String>,
    provider_url: Option<String>,
    provider_title: Option<String>,
    provider_author: Option<String>,
    provider_summary: Option<String>,
    downloads: Option<u64>,
    categories: Vec<String>,
    provider_updated_ms: Option<u64>,
    provider_checked_ms: Option<u64>,
}

#[derive(Debug, Serialize, Clone)]
struct ModsResponse {
    instance_id: String,
    mc_version: String,
    loader: Option<ModLoaderType>,
    loader_version: Option<String>,
    mods_dir_exists: bool,
    counts: Counts,
    mods: Vec<ModEntry>,
    stale: bool,
    stale_reason: Option<String>,
    scanning: bool,
    last_scan: Option<ScanRunView>,
    has_completed_scan: Option<bool>,
}

// ---------------------------------------------------------------------------
// Persisted per-file state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ModStateRecord {
    by: String,
    reason: String,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    at_ms: Option<u64>,
}

type ModsStateFile = BTreeMap<String, ModStateRecord>;

// ---------------------------------------------------------------------------
// Context
// ---------------------------------------------------------------------------

/// Why a write to this instance's `mods/` directory must be refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteRefusal {
    /// The instance is live or mid-transition (`Starting`/`Running`/`Stopping`).
    Live(InstanceState),
    /// `Crashed` with unknown process ownership, so an old JVM may still be
    /// reading the directory; the operator must recover (confirm stopped) first.
    RecoveryRequired,
}

#[derive(Debug, Clone)]
struct ModsContext {
    id: String,
    dir: PathBuf,
    mc_version: String,
    loader: Option<ModLoaderType>,
    loader_version: Option<String>,
    java_version: Option<String>,
    state: InstanceState,
    recovery_required: bool,
    has_pack_provenance: bool,
}

impl ModsContext {
    fn mods_dir(&self) -> PathBuf {
        self.dir.join("mods")
    }

    /// The gate every mutation passes through. `Stopped` and a genuinely dead
    /// `Crashed` instance are writable; everything else is refused.
    fn write_refusal(&self) -> Option<WriteRefusal> {
        if self.recovery_required {
            return Some(WriteRefusal::RecoveryRequired);
        }
        match self.state {
            InstanceState::Stopped | InstanceState::Crashed => None,
            other => Some(WriteRefusal::Live(other)),
        }
    }

    /// `true` when this instance's `mods/` directory may be mutated.
    fn writable(&self) -> bool {
        self.write_refusal().is_none()
    }
}

fn resolve_instance_java_version(java_path: &FsPath) -> Option<String> {
    if let Some(home) = java_path.parent().and_then(FsPath::parent) {
        let release = home.join("release");
        if let Ok(text) = std::fs::read_to_string(&release) {
            if let Ok(rt) = crate::jvm::probe::parse_version_output(&text, java_path) {
                return Some(rt.major_version.to_string());
            }
        }
    }
    if let Ok(meta) = std::fs::metadata(java_path) {
        if meta.is_file() && meta.len() <= 4096 {
            if let Ok(text) = std::fs::read_to_string(java_path) {
                if let Ok(rt) = crate::jvm::probe::parse_version_output(&text, java_path) {
                    return Some(rt.major_version.to_string());
                }
            }
        }
    }
    None
}

fn resolve_fabric_loader_from_disk(instance_dir: &FsPath) -> Option<String> {
    let dir = instance_dir.join("libraries/net/fabricmc/fabric-loader");
    let entries = std::fs::read_dir(dir).ok()?;
    let mut found: Option<String> = None;
    for entry in entries.flatten() {
        if entry.file_type().ok().map(|ft| ft.is_dir() && !ft.is_symlink()).unwrap_or(false) {
            let ver = entry.file_name().to_string_lossy().trim().to_string();
            if !ver.is_empty() {
                found = Some(ver);
            }
        }
    }
    found
}

async fn load_context(app: &Application, id: &str) -> Result<ModsContext, ApiError> {
    let stored = app.get(id).await?;
    let meta = stored.metadata;
    let has_pack_provenance = meta
        .modpack_info
        .as_ref()
        .map(|info| !info.disabled && !info.project_id.is_empty())
        .unwrap_or(false);
    let loader_version = meta.loader_version.clone().or_else(|| {
        if meta.loader == Some(ModLoaderType::Fabric) {
            resolve_fabric_loader_from_disk(&meta.instance_dir)
        } else {
            None
        }
    });
    let java_version = resolve_instance_java_version(&meta.launch_spec.java_path);
    Ok(ModsContext {
        id: meta.id.clone(),
        dir: meta.instance_dir.clone(),
        mc_version: meta.mc_version.clone(),
        loader: meta.loader,
        loader_version,
        java_version,
        state: meta.state,
        recovery_required: stored.recovery_required,
        has_pack_provenance,
    })
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

async fn list_mods(
    State(state): State<Arc<ModsState>>,
    Path(id): Path<String>,
) -> Result<Json<ModsResponse>, ApiError> {
    let ctx = load_context(&state.app, &id).await?;
    let mods_dir = ctx.mods_dir();
    let mods_dir_exists = std::fs::symlink_metadata(&mods_dir)
        .map(|meta| meta.is_dir() && !meta.file_type().is_symlink())
        .unwrap_or(false);

    let has_completed = state.scanner.has_completed_scan(&ctx.id).await?;
    if !has_completed {
        if !mods_dir_exists {
            return Ok(Json(ModsResponse {
                instance_id: ctx.id,
                mc_version: ctx.mc_version,
                loader: ctx.loader,
                loader_version: ctx.loader_version,
                mods_dir_exists: false,
                counts: Counts::default(),
                mods: Vec::new(),
                stale: false,
                stale_reason: None,
                scanning: false,
                last_scan: None,
                has_completed_scan: Some(false),
            }));
        }
        // Cold instance: kick off a scan inline when enrichment is off (fast,
        // local-only), or enqueue asynchronously when enrichment is enabled so
        // GET never blocks on provider network requests.
        if !state.scanner.status(&ctx.id).await?.running {
            let req = ScanRequest {
                instance_id: ctx.id.clone(),
                mods_dir: mods_dir.clone(),
                instance_dir: ctx.dir.clone(),
                mode: ScanMode::Incremental,
                trigger: ScanTrigger::ColdStart,
            };
            let _ = state.scanner.enqueue_scan(req).await;
        }
    }

    let cached = state.scanner.list_files(&ctx.id).await?;
    let status = state.scanner.status(&ctx.id).await?;
    let stale_report = if mods_dir_exists {
        state.scanner.stale(&ctx.id, &mods_dir).await?
    } else {
        crate::mod_scanner::StaleReport::default()
    };
    let has_completed_now = state.scanner.has_completed_scan(&ctx.id).await?;

    let ctx_for_build = ctx.clone();
    let response = tokio::task::spawn_blocking(move || {
        let mods_state = load_state(&ctx_for_build.dir);
        let hints = crate::installer::staging::read_mod_provider_hints(&ctx_for_build.dir);
        let records = if has_completed_now || !cached.is_empty() {
            cached_to_records(&ctx_for_build, cached, hints.as_ref())
        } else {
            // While the first cold scan is still running, serve local jar
            // metadata immediately (no network) so callers never see an empty
            // list when jars are present on disk.
            match scan_records(&ctx_for_build) {
                Ok(mut recs) => {
                    apply_hints_to_records(&mut recs, hints.as_ref());
                    recs
                }
                Err(_) => Vec::new(),
            }
        };
        let built = build_entries(&ctx_for_build, &records, &mods_state);
        ModsResponse {
            instance_id: ctx_for_build.id,
            mc_version: ctx_for_build.mc_version,
            loader: ctx_for_build.loader,
            loader_version: ctx_for_build.loader_version,
            mods_dir_exists,
            counts: built.counts,
            mods: built.entries,
            stale: stale_report.stale,
            stale_reason: stale_report.reason,
            scanning: status.running,
            last_scan: status.last,
            has_completed_scan: Some(has_completed_now),
        }
    })
    .await
    .map_err(|error| ApiError::Mods(ModsError::Io(error.to_string())))?;
    Ok(Json(response))
}

async fn get_mod(
    State(state): State<Arc<ModsState>>,
    Path((id, file)): Path<(String, String)>,
) -> Result<Json<ModEntry>, ApiError> {
    let ctx = load_context(&state.app, &id).await?;
    sanitize_file(&file)?;
    let _ = resolve_mod_file(&ctx, &file)?;
    let cached = state.scanner.list_files(&ctx.id).await?;
    let entry = tokio::task::spawn_blocking(move || {
        if cached.iter().any(|c| c.file == file) {
            let mods_state = load_state(&ctx.dir);
            let hints = crate::installer::staging::read_mod_provider_hints(&ctx.dir);
            let records = cached_to_records(&ctx, cached, hints.as_ref());
            let built = build_entries(&ctx, &records, &mods_state);
            if let Some(found) = built.entries.into_iter().find(|e| e.file == file) {
                return Ok(found);
            }
        }
        get_entry(&ctx, &file)
    })
    .await
    .map_err(|error| ApiError::Mods(ModsError::Io(error.to_string())))??;
    Ok(Json(entry))
}

async fn disable_mod(
    State(state): State<Arc<ModsState>>,
    Path((id, file)): Path<(String, String)>,
    payload: Result<Json<serde_json::Value>, JsonRejection>,
) -> Result<Json<ModEntry>, ApiError> {
    let _ = payload;
    let ctx = load_context(&state.app, &id).await?;
    let ctx_for_op = ctx.clone();
    let file_for_op = file.clone();
    let entry = tokio::task::spawn_blocking(move || disable_entry(&ctx_for_op, &file_for_op))
        .await
        .map_err(|error| ApiError::Mods(ModsError::Io(error.to_string())))??;
    let _ = state
        .scanner
        .note_rename_with_dir(
            &ctx.id,
            &ctx.mods_dir(),
            &file,
            &entry.file,
            FileState::DisabledUser,
        )
        .await;
    Ok(Json(entry))
}

async fn enable_mod(
    State(state): State<Arc<ModsState>>,
    Path((id, file)): Path<(String, String)>,
    payload: Result<Json<EnableBody>, JsonRejection>,
) -> Result<Json<ModEntry>, ApiError> {
    let body = match payload {
        Ok(Json(body)) => body,
        Err(_) => EnableBody { force: false },
    };
    let ctx = load_context(&state.app, &id).await?;
    let ctx_for_op = ctx.clone();
    let file_for_op = file.clone();
    let entry =
        tokio::task::spawn_blocking(move || enable_entry(&ctx_for_op, &file_for_op, body.force))
            .await
            .map_err(|error| ApiError::Mods(ModsError::Io(error.to_string())))??;
    let _ = state
        .scanner
        .note_rename_with_dir(&ctx.id, &ctx.mods_dir(), &file, &entry.file, FileState::Enabled)
        .await;
    Ok(Json(entry))
}

async fn delete_mod(
    State(state): State<Arc<ModsState>>,
    Path((id, file)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let ctx = load_context(&state.app, &id).await?;
    let ctx_for_op = ctx.clone();
    let file_for_op = file.clone();
    tokio::task::spawn_blocking(move || delete_entry(&ctx_for_op, &file_for_op))
        .await
        .map_err(|error| ApiError::Mods(ModsError::Io(error.to_string())))??;
    let _ = state.scanner.note_delete(&ctx.id, &file).await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize, Default)]
struct ScanBody {
    #[serde(default)]
    mode: Option<String>,
}

async fn start_scan(
    State(state): State<Arc<ModsState>>,
    Path(id): Path<String>,
    payload: Result<Json<ScanBody>, JsonRejection>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let ctx = load_context(&state.app, &id).await?;
    let raw_mode = payload
        .ok()
        .and_then(|Json(body)| body.mode)
        .unwrap_or_else(|| "incremental".into());
    let mode = match raw_mode.trim().to_ascii_lowercase().as_str() {
        "" | "incremental" => ScanMode::Incremental,
        "full" => ScanMode::Full,
        _ => {
            return Err(ApiError::Mods(ModsError::Invalid(
                "扫描模式仅支持 incremental 或 full".into(),
            )))
        }
    };
    let mods_dir = ctx.mods_dir();
    let task = state
        .scanner
        .enqueue_scan(ScanRequest {
            instance_id: ctx.id,
            mods_dir,
            instance_dir: ctx.dir,
            mode,
            trigger: ScanTrigger::Manual,
        })
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "task_id": task.task_id,
            "scan_id": task.scan_id,
            "mode": task.mode,
        })),
    ))
}

async fn get_scan_status(
    State(state): State<Arc<ModsState>>,
    Path(id): Path<String>,
) -> Result<Json<ScanStatusView>, ApiError> {
    let ctx = load_context(&state.app, &id).await?;
    let mut status = state.scanner.status(&ctx.id).await?;
    let mods_dir = ctx.mods_dir();
    let mods_dir_exists = std::fs::symlink_metadata(&mods_dir)
        .map(|meta| meta.is_dir() && !meta.file_type().is_symlink())
        .unwrap_or(false);
    if mods_dir_exists {
        let stale = state.scanner.stale(&ctx.id, &mods_dir).await?;
        status.stale = stale.stale;
        status.stale_reason = stale.reason;
    }
    Ok(Json(status))
}

async fn refresh_mod(
    State(state): State<Arc<ModsState>>,
    Path((id, file)): Path<(String, String)>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let ctx = load_context(&state.app, &id).await?;
    sanitize_file(&file)?;
    let path = resolve_mod_file(&ctx, &file)?;
    if !path.exists() {
        return Err(ApiError::Mods(ModsError::NotFound));
    }
    let mods_dir = ctx.mods_dir();
    let task = state
        .scanner
        .enqueue_refresh(RefreshRequest {
            instance_id: ctx.id,
            mods_dir,
            instance_dir: ctx.dir,
            file,
        })
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "task_id": task.task_id,
            "scan_id": task.scan_id,
            "mode": task.mode,
        })),
    ))
}

#[derive(Debug, Deserialize, Default)]
struct DescriptionQuery {
    #[serde(default)]
    provider: Option<String>,
}

async fn get_mod_description(
    State(state): State<Arc<ModsState>>,
    Path((id, file)): Path<(String, String)>,
    Query(query): Query<DescriptionQuery>,
) -> Result<Json<crate::mod_enrichment::ModDescription>, ApiError> {
    let ctx = load_context(&state.app, &id).await?;
    sanitize_file(&file)?;
    let path = resolve_mod_file(&ctx, &file)?;
    if !path.exists() {
        return Err(ApiError::Mods(ModsError::NotFound));
    }
    let enrichment_service = state
        .enrichment
        .as_ref()
        .ok_or(ApiError::Mods(ModsError::Scan(ScanError::Unavailable)))?;

    let cached = state.scanner.list_files(&ctx.id).await?;
    let (mut platforms, mut preferred_provider, hashes) =
        if let Some(found) = cached.into_iter().find(|c| c.file == file) {
            (
                found.enrichment.platforms,
                found.enrichment.preferred_provider.or(found.enrichment.provider),
                found.hashes,
            )
        } else {
            let p = path.clone();
            let h = tokio::task::spawn_blocking(move || hash_file(&p).unwrap_or_default())
                .await
                .unwrap_or_default();
            (Vec::new(), None, h)
        };

    if platforms.is_empty() {
        let dir = ctx.dir.clone();
        if let Ok(Some(hints)) =
            tokio::task::spawn_blocking(move || crate::installer::staging::read_mod_provider_hints(&dir))
                .await
        {
            if let Some(hint) = hints.lookup(&hashes.sha1, &hashes.sha512) {
                platforms.push(PlatformAssociation {
                    provider: hint.provider.to_ascii_lowercase(),
                    project_id: hint.project_id.clone(),
                    file_id: Some(hint.file_id.clone()),
                    version_id: hint.version_id.clone(),
                    url: None,
                });
                if preferred_provider.is_none() {
                    preferred_provider = Some(hint.provider.to_ascii_lowercase());
                }
            }
        }
    }

    if platforms.is_empty() {
        return Err(ApiError::Mods(ModsError::NotAssociated));
    }

    let wanted_provider = query
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(preferred_provider.as_deref())
        .unwrap_or(platforms[0].provider.as_str())
        .to_ascii_lowercase();

    let provider_enum = match wanted_provider.as_str() {
        "modrinth" => EnrichProvider::Modrinth,
        "curseforge" => EnrichProvider::CurseForge,
        _ => {
            return Err(ApiError::Mods(ModsError::Invalid(
                "平台仅支持 modrinth 或 curseforge".into(),
            )))
        }
    };

    let assoc = platforms
        .iter()
        .find(|p| p.provider.eq_ignore_ascii_case(&wanted_provider))
        .ok_or(ApiError::Mods(ModsError::NotAssociated))?;

    let desc = enrichment_service
        .fetch_description(provider_enum, &assoc.project_id)
        .await
        .map_err(ModsError::Enrichment)?;
    Ok(Json(desc))
}

async fn get_mod_asset(
    State(state): State<Arc<ModsState>>,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    let Some((mime, bytes)) = state.scanner.get_asset(&key).await? else {
        return Err(ApiError::Mods(ModsError::NotFound));
    };
    let etag = format!("\"{key}\"");
    Ok((
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_str(&mime)
                    .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            ),
            (
                header::ETAG,
                HeaderValue::from_str(&etag).unwrap_or_else(|_| HeaderValue::from_static("\"\"")),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        Body::from(bytes),
    )
        .into_response())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnableBody {
    #[serde(default)]
    force: bool,
}
// ---------------------------------------------------------------------------
// Core logic (blocking; directly unit-tested)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileState {
    Enabled,
    DisabledUser,
    DisabledPlatform,
}

impl FileState {
    pub(crate) fn enabled(self) -> bool {
        matches!(self, FileState::Enabled)
    }
    pub(crate) fn platform(self) -> bool {
        matches!(self, FileState::DisabledPlatform)
    }
}

/// Recognise a mod file by its exact suffix. Returns the *enabled* file name
/// and its state, or `None` when the name is not a mod file.
pub(crate) fn split_state(name: &str) -> Option<(String, FileState)> {
    if let Some(base) = name.strip_suffix(PLATFORM_SUFFIX) {
        if base.ends_with(".jar") {
            return Some((base.to_string(), FileState::DisabledPlatform));
        }
        return None;
    }
    if let Some(base) = name.strip_suffix(USER_SUFFIX) {
        if base.ends_with(".jar") {
            return Some((base.to_string(), FileState::DisabledUser));
        }
        return None;
    }
    if name.ends_with(".jar") {
        return Some((name.to_string(), FileState::Enabled));
    }
    None
}

/// Reject unsafe `:file` parameters before they can reach the filesystem.
fn sanitize_file(file: &str) -> Result<(), ModsError> {
    if file.is_empty() || file.len() > 255 {
        return Err(ModsError::Invalid("模组文件名不合法".into()));
    }
    if file.contains('/')
        || file.contains('\\')
        || file.contains('\0')
        || file.contains("..")
        || file.starts_with('.')
    {
        return Err(ModsError::Invalid("模组文件名包含非法字符或路径片段".into()));
    }
    if file.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(ModsError::Invalid("模组文件名包含控制字符".into()));
    }
    match split_state(file) {
        Some((base, _)) if !base.is_empty() => Ok(()),
        _ => Err(ModsError::Invalid(
            "仅支持 .jar / .jar.disabled / .jar.client-only-disabled 文件".into(),
        )),
    }
}

/// Canonicalise `mods/` and refuse a symlinked (or non-directory) mods folder.
fn resolved_mods_dir(ctx: &ModsContext) -> Result<PathBuf, ModsError> {
    let mods = ctx.mods_dir();
    let meta = std::fs::symlink_metadata(&mods).map_err(|_| ModsError::NotFound)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(ModsError::Invalid("mods 目录不存在或为符号链接".into()));
    }
    std::fs::canonicalize(&mods).map_err(|error| ModsError::Io(error.to_string()))
}

/// Resolve one sanitised file name strictly inside `mods/`, rejecting symlinks.
fn resolve_mod_file(ctx: &ModsContext, file: &str) -> Result<PathBuf, ModsError> {
    sanitize_file(file)?;
    let mods = resolved_mods_dir(ctx)?;
    let path = mods.join(file);
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() {
            return Err(ModsError::Invalid("拒绝操作符号链接文件".into()));
        }
    }
    // Defensive: `file` has no separators, so this always holds, but pin it.
    if path.parent() != Some(mods.as_path()) {
        return Err(ModsError::Invalid("模组路径越界".into()));
    }
    Ok(path)
}

fn require_writable(ctx: &ModsContext) -> Result<(), ModsError> {
    match ctx.write_refusal() {
        None => Ok(()),
        Some(WriteRefusal::RecoveryRequired) => Err(ModsError::RecoveryRequired),
        Some(WriteRefusal::Live(state)) => Err(ModsError::NotStopped { state }),
    }
}

/// Honest, state-specific refusal text (never a generic "not stopped").
fn not_stopped_message(state: InstanceState) -> String {
    match state {
        InstanceState::Starting => "实例正在启动中，请等待其启动完成并停止后再修改模组。".to_string(),
        InstanceState::Running => "实例正在运行中，请先停止实例后再修改模组。".to_string(),
        InstanceState::Stopping => "实例正在停止中，请等待其完全停止后再修改模组。".to_string(),
        // `Stopped`/`Crashed` are writable, so this is unreachable through the
        // write gate; keep a truthful fallback rather than a mislabel.
        InstanceState::Stopped | InstanceState::Crashed => {
            "实例当前状态不允许修改模组，请先停止实例后再修改。".to_string()
        }
    }
}

fn build_response(ctx: &ModsContext) -> Result<ModsResponse, ModsError> {
    let mods_dir = ctx.mods_dir();
    let mods_dir_exists = std::fs::symlink_metadata(&mods_dir)
        .map(|meta| meta.is_dir() && !meta.file_type().is_symlink())
        .unwrap_or(false);

    let state = load_state(&ctx.dir);
    let hints = crate::installer::staging::read_mod_provider_hints(&ctx.dir);
    let mut records = match scan_records(ctx) {
        Ok(records) => records,
        Err(ModsError::NotFound) => Vec::new(),
        Err(other) => return Err(other),
    };
    apply_hints_to_records(&mut records, hints.as_ref());

    let built = build_entries(ctx, &records, &state);
    Ok(ModsResponse {
        instance_id: ctx.id.clone(),
        mc_version: ctx.mc_version.clone(),
        loader: ctx.loader,
        loader_version: ctx.loader_version.clone(),
        mods_dir_exists,
        counts: built.counts,
        mods: built.entries,
        stale: false,
        stale_reason: None,
        scanning: false,
        last_scan: None,
        has_completed_scan: None,
    })
}

fn get_entry(ctx: &ModsContext, file: &str) -> Result<ModEntry, ModsError> {
    sanitize_file(file)?;
    let _ = resolve_mod_file(ctx, file)?;
    let state = load_state(&ctx.dir);
    let hints = crate::installer::staging::read_mod_provider_hints(&ctx.dir);
    let mut records = scan_records(ctx)?;
    apply_hints_to_records(&mut records, hints.as_ref());
    let built = build_entries(ctx, &records, &state);
    built
        .entries
        .into_iter()
        .find(|entry| entry.file == file)
        .ok_or(ModsError::NotFound)
}

struct ModRecord {
    /// Physical file name on disk (includes any disable suffix).
    file: String,
    /// Logical enabled file name (`<name>.jar`).
    enabled_name: String,
    state: FileState,
    path: PathBuf,
    size: u64,
    modified_ms: i64,
    hashes: Hashes,
    metadata: ModMetadata,
    provided: Vec<modmeta::ProvidedId>,
    enrichment: Enrichment,
}

fn apply_hints_to_records(
    records: &mut [ModRecord],
    hints: Option<&crate::installer::staging::ModProviderHints>,
) {
    let Some(hints) = hints else { return };
    for rec in records.iter_mut() {
        if rec.enrichment.platforms.is_empty() {
            if let Some(hint) = hints.lookup(&rec.hashes.sha1, &rec.hashes.sha512) {
                let provider = hint.provider.to_ascii_lowercase();
                rec.enrichment.platforms.push(PlatformAssociation {
                    provider: provider.clone(),
                    project_id: hint.project_id.clone(),
                    file_id: Some(hint.file_id.clone()),
                    version_id: hint.version_id.clone(),
                    url: None,
                });
                if rec.enrichment.preferred_provider.is_none() {
                    rec.enrichment.preferred_provider = Some(provider.clone());
                }
                if rec.enrichment.provider.is_none() {
                    rec.enrichment.provider = Some(provider);
                }
                if rec.enrichment.provider_mod_id.is_none() {
                    rec.enrichment.provider_mod_id = Some(hint.project_id.clone());
                }
                if rec.enrichment.provider_file_id.is_none() {
                    rec.enrichment.provider_file_id = Some(hint.file_id.clone());
                }
            }
        }
    }
}

fn cached_to_records(
    ctx: &ModsContext,
    cached: Vec<CachedFile>,
    hints: Option<&crate::installer::staging::ModProviderHints>,
) -> Vec<ModRecord> {
    let mods_dir = ctx.mods_dir();
    let mut records: Vec<ModRecord> = cached
        .into_iter()
        .map(|item| {
            let state = split_state(&item.file)
                .map(|(_, s)| s)
                .unwrap_or(if item.enabled {
                    FileState::Enabled
                } else if item.platform {
                    FileState::DisabledPlatform
                } else {
                    FileState::DisabledUser
                });
            let path = mods_dir.join(&item.file);
            ModRecord {
                file: item.file,
                enabled_name: item.enabled_name,
                state,
                path,
                size: item.size,
                modified_ms: item.mtime_ns / 1_000_000,
                hashes: item.hashes,
                metadata: item.metadata,
                provided: item.provided,
                enrichment: item.enrichment,
            }
        })
        .collect();
    apply_hints_to_records(&mut records, hints);
    records.sort_by(|a, b| {
        let name_a = a
            .enrichment
            .title
            .clone()
            .or_else(|| a.metadata.name.clone())
            .or_else(|| modmeta::jar_stem(&a.path))
            .unwrap_or_default()
            .to_lowercase();
        let name_b = b
            .enrichment
            .title
            .clone()
            .or_else(|| b.metadata.name.clone())
            .or_else(|| modmeta::jar_stem(&b.path))
            .unwrap_or_default()
            .to_lowercase();
        name_a.cmp(&name_b).then_with(|| a.file.cmp(&b.file))
    });
    records
}

/// Read every recognised mod file in `mods/`. A missing mods directory is
/// reported as [`ModsError::NotFound`] so callers can present an empty list.
fn scan_records(ctx: &ModsContext) -> Result<Vec<ModRecord>, ModsError> {
    let mods = resolved_mods_dir(ctx)?;
    let read_dir = std::fs::read_dir(&mods).map_err(|error| ModsError::Io(error.to_string()))?;

    let mut records = Vec::new();
    for entry in read_dir {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        // Never follow symlinks and never recurse into directories.
        if file_type.is_symlink() || !file_type.is_file() {
            continue;
        }
        let file = entry.file_name().to_string_lossy().to_string();
        if file.starts_with('.') {
            continue;
        }
        let Some((enabled_name, state)) = split_state(&file) else {
            continue;
        };
        let path = entry.path();
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        let size = metadata.len();
        let modified_ms = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis() as i64)
            .unwrap_or(0);
        let hashes = hash_file(&path).unwrap_or_default();
        let meta = modmeta::read_mod_metadata(&path);
        let provided = modmeta::read_mod_provided_ids_detailed(&path);
        records.push(ModRecord {
            file,
            enabled_name,
            state,
            path,
            size,
            modified_ms,
            hashes,
            metadata: meta,
            provided,
            enrichment: Enrichment::default(),
        });
    }

    // Deterministic order: display name, then file name.
    records.sort_by(|a, b| {
        let name_a = a
            .metadata
            .name
            .clone()
            .or_else(|| modmeta::jar_stem(&a.path))
            .unwrap_or_default()
            .to_lowercase();
        let name_b = b
            .metadata
            .name
            .clone()
            .or_else(|| modmeta::jar_stem(&b.path))
            .unwrap_or_default()
            .to_lowercase();
        name_a.cmp(&name_b).then_with(|| a.file.cmp(&b.file))
    });
    Ok(records)
}

struct BuiltEntries {
    entries: Vec<ModEntry>,
    counts: Counts,
}

fn build_entries(ctx: &ModsContext, records: &[ModRecord], state: &ModsStateFile) -> BuiltEntries {
    // Every id provided by every readable jar (enabled OR disabled), resolved to
    // the *declaring* mod with its own version. Disabled providers are kept so a
    // dependency on them is reported as `disabled`, never as `missing`.
    let mut providers: HashMap<String, Vec<ProviderInfo>> = HashMap::new();
    for record in records {
        let enabled = record.state.enabled();
        for provided in &record.provided {
            providers
                .entry(provided.id.to_lowercase())
                .or_default()
                .push(ProviderInfo {
                    provider_mod_id: provided.provider_mod_id.clone(),
                    provider_version: provided.provider_version.clone(),
                    file: record.file.clone(),
                    enabled,
                    depth: provided.depth,
                });
        }
    }

    // First file wins as the canonical owner of a duplicated mod id.
    let mut canonical: HashMap<String, String> = HashMap::new();

    let versions = InstanceVersions {
        mc_version: &ctx.mc_version,
        loader: ctx.loader,
        loader_version: ctx.loader_version.as_deref(),
        java_version: ctx.java_version.as_deref(),
    };

    let mut entries = Vec::with_capacity(records.len());
    let mut counts = Counts {
        total: records.len(),
        ..Counts::default()
    };

    for record in records {
        let enabled = record.state.enabled();
        let is_bridge = record.enabled_name == BRIDGE_COMPANION;

        let (compatible, incompatible_reason) = compatibility(ctx, &record.metadata);

        // Disable reason/by: persisted record wins, else derive from suffix.
        let (disabled_by, disabled_reason, disabled_detail, disabled_at_ms) = if enabled {
            (None, None, None, None)
        } else {
            let record_state = state.get(&record.file);
            let by = record_state
                .map(|record| record.by.as_str())
                .unwrap_or(if record.state.platform() {
                    "platform"
                } else {
                    "user"
                });
            let reason = record_state
                .map(|record| record.reason.as_str())
                .unwrap_or(if record.state.platform() {
                    "client_only"
                } else {
                    "user"
                });
            let detail = record_state.and_then(|record| record.detail.clone());
            let at_ms = record_state.and_then(|record| record.at_ms);
            (non_empty_static(by), non_empty_static(reason), detail, at_ms)
        };
        let disabled_reason_label = disabled_reason.and_then(disabled_reason_label);

        let dependencies = build_dependencies(&record.metadata, &providers, &versions);
        // One mod is counted once per problem class, however many edges it has.
        let has_status = |status: &str| dependencies.iter().any(|dep| dep.status == status);

        let mod_id_key = record.metadata.mod_id.as_ref().map(|id| id.to_lowercase());
        let duplicate_of = match &mod_id_key {
            Some(key) => {
                if let Some(first) = canonical.get(key) {
                    Some(first.clone())
                } else {
                    canonical.insert(key.clone(), record.file.clone());
                    None
                }
            }
            None => None,
        };

        let duplicate = duplicate_of.is_some();
        let unparsed = record.metadata.parse_error.is_some();

        if enabled {
            counts.enabled += 1;
        }
        if !enabled {
            if disabled_by == Some("platform") {
                counts.disabled_platform += 1;
            } else {
                counts.disabled_user += 1;
            }
        }
        if !compatible {
            counts.incompatible += 1;
        }
        // Dependency-problem classes are server diagnostics: only an ENABLED
        // requester can actually load and hit them, so a disabled requester's
        // edges are still detailed per-mod but never inflate the counts.
        if enabled {
            // Genuinely missing providers only; disabled/mismatched/conflicting
            // edges are counted in their own classes so a wrong count can never
            // masquerade as a missing mod.
            if has_status("missing") {
                counts.missing_deps += 1;
            }
            if has_status("disabled") {
                counts.disabled_deps += 1;
            }
            if has_status("version_mismatch") {
                counts.version_mismatch_deps += 1;
            }
            if has_status("conflict") {
                counts.conflicts += 1;
            }
        }
        if duplicate {
            counts.duplicate += 1;
        }
        if unparsed {
            counts.unparsed += 1;
        }

        let source = if is_bridge {
            "platform"
        } else if ctx.has_pack_provenance {
            "pack"
        } else {
            "manual"
        };

        let enrich = &record.enrichment;
        let icon_url = enrich.icon_asset_key.as_deref().map(icon_route);

        let entry = ModEntry {
            file: record.file.clone(),
            path: format!("mods/{}", record.file),
            size: record.size,
            modified_ms: record.modified_ms,
            sha256: record.hashes.sha256.clone(),
            hashes: record.hashes.clone(),
            enabled,
            disabled_reason,
            disabled_reason_label,
            disabled_by,
            disabled_detail,
            disabled_at_ms,
            mod_id: record.metadata.mod_id.clone(),
            name: record
                .metadata
                .name
                .clone()
                .or_else(|| modmeta::jar_stem(&record.path)),
            version: record.metadata.version.clone(),
            authors: record.metadata.authors.clone(),
            description: record.metadata.description.clone(),
            environment: record.metadata.environment.map(environment_str),
            source,
            pack_project_id: None,
            pack_file_id: None,
            dependencies,
            mc_range: record.metadata.mc_range.clone(),
            loader_range: record.metadata.loader_range.clone(),
            compatible,
            incompatible_reason,
            duplicate_of,
            parse_error: record.metadata.parse_error.clone(),
            is_bridge,
            // The bridge companion is read-only here; controls are locked while
            // the instance is live or mid-transition (or awaiting recovery).
            deletable: ctx.writable() && !is_bridge,
            toggleable: ctx.writable() && !is_bridge,
            platforms: enrich.platforms.clone(),
            preferred_provider: enrich.preferred_provider.clone(),
            icon_url,
            provider: enrich.provider.clone(),
            provider_mod_id: enrich.provider_mod_id.clone(),
            provider_file_id: enrich.provider_file_id.clone(),
            provider_url: enrich.provider_url.clone(),
            provider_title: enrich.title.clone(),
            provider_author: enrich.author.clone(),
            provider_summary: enrich.summary.clone(),
            downloads: enrich.downloads,
            categories: enrich.categories.clone(),
            provider_updated_ms: enrich.updated_ms,
            provider_checked_ms: enrich.checked_ms,
        };
        entries.push(entry);
    }

    BuiltEntries { entries, counts }
}

fn environment_str(environment: ModEnvironment) -> &'static str {
    match environment {
        ModEnvironment::Client => "client",
        ModEnvironment::Server => "server",
        ModEnvironment::Both => "both",
    }
}

fn non_empty_static(value: &str) -> Option<&'static str> {
    match value {
        "platform" => Some("platform"),
        "user" => Some("user"),
        "client_only" => Some("client_only"),
        "missing_dependency" => Some("missing_dependency"),
        "incompatible" => Some("incompatible"),
        _ => None,
    }
}

/// One candidate provider for a dependency id, resolved to the mod that
/// actually declares the id (a nested jar-in-jar mod keeps its own identity).
#[derive(Debug, Clone)]
struct ProviderInfo {
    provider_mod_id: String,
    provider_version: Option<String>,
    /// Physical jar on disk that carries the provider (with any disable suffix).
    file: String,
    enabled: bool,
    /// `0` own id, `1` top-level `provides`, `2` nested (jar-in-jar).
    depth: u8,
}

/// The instance versions a built-in dependency id is resolved against.
#[derive(Debug, Clone, Copy)]
struct InstanceVersions<'a> {
    mc_version: &'a str,
    loader: Option<ModLoaderType>,
    loader_version: Option<&'a str>,
    java_version: Option<&'a str>,
}
/// The outcome of resolving one dependency edge.
struct ResolvedDependency {
    status: &'static str,
    satisfied: bool,
    satisfied_by: Option<String>,
    provider_file: Option<String>,
    provider_version: Option<String>,
    provider_enabled: Option<bool>,
}

impl ResolvedDependency {
    fn plain(status: &'static str) -> Self {
        ResolvedDependency {
            status,
            satisfied: false,
            satisfied_by: None,
            provider_file: None,
            provider_version: None,
            provider_enabled: None,
        }
    }
}

/// Pick the most direct provider (lowest `depth`, then file name for
/// determinism). Preferring the lowest depth is what keeps a direct `provides`
/// (or the mod's own id) ahead of an unrelated jar that merely bundles it.
fn pick_provider<'a>(candidates: impl Iterator<Item = &'a ProviderInfo>) -> Option<&'a ProviderInfo> {
    candidates.min_by(|a, b| a.depth.cmp(&b.depth).then_with(|| a.file.cmp(&b.file)))
}

fn build_dependencies(
    meta: &ModMetadata,
    providers: &HashMap<String, Vec<ProviderInfo>>,
    versions: &InstanceVersions,
) -> Vec<DependencyEntry> {
    let mut out = Vec::new();
    for dep in &meta.depends {
        let resolved = resolve_dependency("depends", &dep.mod_id, dep.version_range.as_deref(), providers, versions);
        out.push(dependency_entry(dep, "depends", resolved));
    }
    for dep in &meta.recommends {
        let resolved = resolve_dependency("recommends", &dep.mod_id, dep.version_range.as_deref(), providers, versions);
        out.push(dependency_entry(dep, "recommends", resolved));
    }
    for dep in &meta.breaks {
        let resolved = resolve_dependency("breaks", &dep.mod_id, dep.version_range.as_deref(), providers, versions);
        out.push(dependency_entry(dep, "breaks", resolved));
    }
    out
}

fn dependency_entry(
    dep: &modmeta::ModDependencyRef,
    kind: &'static str,
    resolved: ResolvedDependency,
) -> DependencyEntry {
    DependencyEntry {
        mod_id: dep.mod_id.clone(),
        kind,
        satisfied: resolved.satisfied,
        version_range: dep.version_range.clone(),
        satisfied_by: resolved.satisfied_by,
        status: resolved.status,
        status_label: status_label(resolved.status),
        provider_file: resolved.provider_file,
        provider_version: resolved.provider_version,
        provider_enabled: resolved.provider_enabled,
    }
}

/// Short, punctuation-free Chinese label for a dependency status.
fn status_label(status: &str) -> &'static str {
    match status {
        "satisfied" => "正常",
        "missing" => "缺少该模组",
        "disabled" => "依赖的模组已被禁用",
        "version_mismatch" => "依赖版本不一致",
        "conflict" => "版本冲突",
        "unknown" => "无法确认版本",
        _ => "无需处理",
    }
}

/// Chinese label for the platform/user disable reason. Unknown reasons are left
/// unmapped (`null`) rather than echoed as a raw enum.
fn disabled_reason_label(reason: &'static str) -> Option<&'static str> {
    match reason {
        "client_only" => Some("客户端专属模组"),
        "missing_dependency" => Some("缺少前置依赖"),
        "incompatible" => Some("与当前版本不兼容"),
        "user" => Some("用户手动禁用"),
        _ => None,
    }
}

/// Whether a declared version requirement (a `depends`/`recommends` range)
/// accepts the provider's version. No range means any version; a range against
/// an unknown provider version is [`RangeMatch::Unknown`], never a match.
fn requirement_verdict(version_range: Option<&str>, version: Option<&str>) -> modmeta::RangeMatch {
    let trivial = version_range
        .map(|range| {
            let range = range.trim();
            range.is_empty() || range == "*"
        })
        .unwrap_or(true);
    if trivial {
        return modmeta::RangeMatch::Match;
    }
    match version {
        Some(version) => modmeta::version_range_verdict(version_range.unwrap(), version),
        None => modmeta::RangeMatch::Unknown,
    }
}

/// Whether a `breaks` entry applies to a provider. No range means any version;
/// an unknown target version is never escalated to a conflict.
fn break_verdict(version_range: Option<&str>, version: Option<&str>) -> modmeta::RangeMatch {
    let trivial = version_range
        .map(|range| {
            let range = range.trim();
            range.is_empty() || range == "*"
        })
        .unwrap_or(true);
    if trivial {
        return modmeta::RangeMatch::Match;
    }
    match version {
        Some(version) => modmeta::version_range_verdict(version_range.unwrap(), version),
        None => modmeta::RangeMatch::Unknown,
    }
}

fn builtin_satisfied(mod_id: &str, version: Option<&str>) -> ResolvedDependency {
    ResolvedDependency {
        status: "satisfied",
        satisfied: true,
        satisfied_by: Some(mod_id.to_string()),
        provider_file: None,
        provider_version: version.map(str::to_string),
        provider_enabled: None,
    }
}

/// Resolve a built-in dependency id against the instance's real runtime. Only
/// the loader the instance actually runs is consulted; `java` is resolved
/// against the selected runtime when known and is otherwise `unknown` rather
/// than guessed. A trivial range (`*`/absent) is always satisfied.
fn resolve_builtin(
    lower: &str,
    original: &str,
    version_range: Option<&str>,
    versions: &InstanceVersions,
) -> Option<ResolvedDependency> {
    let actual: Option<&str> = match lower {
        "minecraft" => Some(versions.mc_version),
        "fabricloader" => loader_version_if(versions, ModLoaderType::Fabric),
        "forge" => loader_version_if(versions, ModLoaderType::Forge),
        "neoforge" => loader_version_if(versions, ModLoaderType::NeoForge),
        "java" => versions.java_version,
        _ => return None,
    };
    let trivial = version_range
        .map(|range| {
            let range = range.trim();
            range.is_empty() || range == "*"
        })
        .unwrap_or(true);
    if trivial {
        return Some(builtin_satisfied(original, actual));
    }
    let range = version_range.unwrap_or("*");
    Some(match actual {
        Some(version) => match modmeta::version_range_verdict(range, version) {
            modmeta::RangeMatch::Match => builtin_satisfied(original, Some(version)),
            modmeta::RangeMatch::NoMatch => ResolvedDependency {
                status: "version_mismatch",
                satisfied: false,
                satisfied_by: Some(original.to_string()),
                provider_file: None,
                provider_version: Some(version.to_string()),
                provider_enabled: None,
            },
            modmeta::RangeMatch::Unknown => ResolvedDependency {
                status: "unknown",
                satisfied: false,
                satisfied_by: Some(original.to_string()),
                provider_file: None,
                provider_version: Some(version.to_string()),
                provider_enabled: None,
            },
        },
        // No known runtime version (e.g. `java`, or a foreign loader): honest
        // `unknown`, never a bare `true`.
        None => ResolvedDependency {
            status: "unknown",
            satisfied: false,
            satisfied_by: Some(original.to_string()),
            provider_file: None,
            provider_version: None,
            provider_enabled: None,
        },
    })
}

fn loader_version_if<'a>(versions: &InstanceVersions<'a>, loader: ModLoaderType) -> Option<&'a str> {
    (versions.loader == Some(loader)).then_some(versions.loader_version).flatten()
}

/// Resolve one dependency edge to a provider, never inventing one.
///
/// * `depends`/`recommends`: an enabled provider explicitly inside the range →
///   `satisfied`; explicitly outside → `version_mismatch`; present but
///   undecidable → `unknown`; only disabled providers → `disabled` (`depends`)
///   / `no_problem` (`recommends`); nothing → `missing` (`depends`) /
///   `no_problem` (`recommends`).
/// * `breaks`: `conflict` only when an **enabled**, present target matches the
///   break range explicitly; anything else is `no_problem`.
fn resolve_dependency(
    kind: &str,
    mod_id: &str,
    version_range: Option<&str>,
    providers: &HashMap<String, Vec<ProviderInfo>>,
    versions: &InstanceVersions,
) -> ResolvedDependency {
    let lower = mod_id.to_lowercase();
    if let Some(resolved) = resolve_builtin(&lower, mod_id, version_range, versions) {
        return resolved;
    }
    let empty: Vec<ProviderInfo> = Vec::new();
    let candidates = providers.get(&lower).unwrap_or(&empty);

    if kind == "breaks" {
        // Only an enabled, present target can be broken, and only a definite
        // `Match` escalates to a conflict.
        if let Some(provider) = pick_provider(candidates.iter().filter(|candidate| {
            candidate.enabled
                && break_verdict(version_range, candidate.provider_version.as_deref())
                    == modmeta::RangeMatch::Match
        })) {
            return ResolvedDependency {
                status: "conflict",
                satisfied: false,
                satisfied_by: None,
                provider_file: Some(provider.file.clone()),
                provider_version: provider.provider_version.clone(),
                provider_enabled: Some(true),
            };
        }
        return ResolvedDependency::plain("no_problem");
    }

    // A present, enabled provider explicitly inside the declared range.
    if let Some(provider) = pick_provider(candidates.iter().filter(|candidate| {
        candidate.enabled
            && requirement_verdict(version_range, candidate.provider_version.as_deref())
                == modmeta::RangeMatch::Match
    })) {
        return ResolvedDependency {
            status: "satisfied",
            satisfied: true,
            satisfied_by: Some(provider.provider_mod_id.clone()),
            provider_file: Some(provider.file.clone()),
            provider_version: provider.provider_version.clone(),
            provider_enabled: Some(true),
        };
    }

    // An enabled provider exists, but its version is explicitly outside the range.
    if let Some(provider) = pick_provider(candidates.iter().filter(|candidate| {
        candidate.enabled
            && requirement_verdict(version_range, candidate.provider_version.as_deref())
                == modmeta::RangeMatch::NoMatch
    })) {
        return ResolvedDependency {
            status: "version_mismatch",
            satisfied: false,
            satisfied_by: Some(provider.provider_mod_id.clone()),
            provider_file: Some(provider.file.clone()),
            provider_version: provider.provider_version.clone(),
            provider_enabled: Some(true),
        };
    }

    // An enabled provider exists but the range/version cannot be decided. This
    // is deliberately NOT reported as satisfied (we would be inventing one).
    if let Some(provider) = pick_provider(candidates.iter().filter(|candidate| candidate.enabled)) {
        return ResolvedDependency {
            status: "unknown",
            satisfied: false,
            satisfied_by: Some(provider.provider_mod_id.clone()),
            provider_file: Some(provider.file.clone()),
            provider_version: provider.provider_version.clone(),
            provider_enabled: Some(true),
        };
    }

    // Only disabled providers. A recommendation to a disabled mod is not a
    // dependency defect.
    if let Some(provider) = pick_provider(candidates.iter()) {
        if kind == "recommends" {
            return ResolvedDependency::plain("no_problem");
        }
        return ResolvedDependency {
            status: "disabled",
            satisfied: false,
            satisfied_by: Some(provider.provider_mod_id.clone()),
            provider_file: Some(provider.file.clone()),
            provider_version: provider.provider_version.clone(),
            provider_enabled: Some(false),
        };
    }

    // Nothing provides it: a hard dependency is missing, a recommendation is
    // simply not actionable.
    ResolvedDependency::plain(if kind == "recommends" { "no_problem" } else { "missing" })
}

fn compatibility(ctx: &ModsContext, meta: &ModMetadata) -> (bool, Option<String>) {
    let mut reasons = Vec::new();
    if let Some(range) = &meta.mc_range {
        if modmeta::version_range_verdict(range, &ctx.mc_version) == modmeta::RangeMatch::NoMatch {
            reasons.push(format!(
                "需要 Minecraft 版本 {range}，当前实例为 {}",
                ctx.mc_version
            ));
        }
    }
    if let Some(range) = &meta.loader_range {
        if let Some(version) = &ctx.loader_version {
            if modmeta::version_range_verdict(range, version) == modmeta::RangeMatch::NoMatch {
                reasons.push(format!("需要加载器版本 {range}，当前实例为 {version}"));
            }
        }
    }
    if reasons.is_empty() {
        (true, None)
    } else {
        (false, Some(reasons.join("；")))
    }
}

// ---------------------------------------------------------------------------
// Mutations
// ---------------------------------------------------------------------------

fn disable_entry(ctx: &ModsContext, file: &str) -> Result<ModEntry, ModsError> {
    require_writable(ctx)?;
    sanitize_file(file)?;
    let (enabled_name, state) = split_state(file)
        .ok_or_else(|| ModsError::Invalid("模组文件名不合法".into()))?;
    if enabled_name == BRIDGE_COMPANION {
        return Err(ModsError::BridgeProtected { action: "禁用".into() });
    }
    if !state.enabled() {
        return Err(ModsError::AlreadyInState { enabled: false });
    }
    let source = resolve_mod_file(ctx, file)?;
    if !source.exists() {
        return Err(ModsError::NotFound);
    }
    let target_name = format!("{enabled_name}{USER_SUFFIX}");
    let target = resolve_mod_file(ctx, &target_name)?;
    if target.exists() {
        return Err(ModsError::AlreadyInState { enabled: false });
    }

    std::fs::rename(&source, &target).map_err(|error| ModsError::Io(error.to_string()))?;

    let mut mods_state = load_state(&ctx.dir);
    mods_state.remove(file);
    mods_state.insert(
        target_name.clone(),
        ModStateRecord {
            by: "user".into(),
            reason: "user".into(),
            detail: Some("用户已手动禁用该模组。".into()),
            at_ms: Some(now_ms()),
        },
    );
    write_state(&ctx.dir, &mods_state)?;

    tracing::info!(
        instance = %ctx.id,
        file = %enabled_name,
        disabled_as = %target_name,
        action = "mod_disable",
        "Disabled mod (renamed to user-disable suffix)"
    );

    get_entry(ctx, &target_name)
}

fn enable_entry(ctx: &ModsContext, file: &str, force: bool) -> Result<ModEntry, ModsError> {
    require_writable(ctx)?;
    sanitize_file(file)?;
    let (enabled_name, state) = split_state(file)
        .ok_or_else(|| ModsError::Invalid("模组文件名不合法".into()))?;
    if enabled_name == BRIDGE_COMPANION {
        return Err(ModsError::BridgeProtected { action: "启用/禁用".into() });
    }
    if state.enabled() {
        return Err(ModsError::AlreadyInState { enabled: true });
    }
    let source = resolve_mod_file(ctx, file)?;
    if !source.exists() {
        return Err(ModsError::NotFound);
    }
    let target = resolve_mod_file(ctx, &enabled_name)?;
    if target.exists() {
        return Err(ModsError::AlreadyInState { enabled: true });
    }

    let mut mods_state = load_state(&ctx.dir);
    let record = mods_state.get(file).cloned();
    let by = record
        .as_ref()
        .map(|record| record.by.clone())
        .unwrap_or_else(|| if state.platform() { "platform".into() } else { "user".into() });
    let reason = record
        .as_ref()
        .map(|record| record.reason.clone())
        .unwrap_or_else(|| if state.platform() { "client_only".into() } else { "user".into() });
    let detail = record.as_ref().and_then(|record| record.detail.clone());

    // A metadata check is only possible once we look at the jar; parse it to
    // learn whether the mod is intrinsically incompatible.
    let meta = modmeta::read_mod_metadata(&source);
    let (compatible, incompatible_reason) = compatibility(ctx, &meta);

    let platform_disabled = by == "platform";
    let needs_force = platform_disabled || !compatible;
    if needs_force && !force {
        let warning = force_warning(platform_disabled, &reason, detail.as_deref(), &incompatible_reason);
        return Err(ModsError::ForceRequired {
            message: warning,
            reason: if !compatible && !platform_disabled {
                "incompatible".into()
            } else {
                reason
            },
        });
    }

    std::fs::rename(&source, &target).map_err(|error| ModsError::Io(error.to_string()))?;

    mods_state.remove(file);
    mods_state.remove(&enabled_name);
    if platform_disabled && force {
        mods_state.insert(
            enabled_name.clone(),
            ModStateRecord {
                by: "user".into(),
                reason: "override".into(),
                detail: Some(format!(
                    "用户使用 force 强制启用了平台禁用的模组（原禁用原因：{}）。",
                    record
                        .as_ref()
                        .and_then(|record| record.detail.clone())
                        .unwrap_or_else(|| reason.clone())
                )),
                at_ms: Some(now_ms()),
            },
        );
    }
    write_state(&ctx.dir, &mods_state)?;

    tracing::info!(
        instance = %ctx.id,
        file = %enabled_name,
        action = "mod_enable",
        forced = force,
        platform_override = platform_disabled,
        "Enabled mod"
    );

    get_entry(ctx, &enabled_name)
}

fn delete_entry(ctx: &ModsContext, file: &str) -> Result<(), ModsError> {
    require_writable(ctx)?;
    sanitize_file(file)?;
    let (enabled_name, _state) = split_state(file)
        .ok_or_else(|| ModsError::Invalid("模组文件名不合法".into()))?;
    if enabled_name == BRIDGE_COMPANION {
        return Err(ModsError::BridgeProtected { action: "删除".into() });
    }
    let path = resolve_mod_file(ctx, file)?;
    if !path.exists() {
        return Err(ModsError::NotFound);
    }
    if path.is_dir() {
        return Err(ModsError::Invalid("目标不是文件".into()));
    }
    std::fs::remove_file(&path).map_err(|error| ModsError::Io(error.to_string()))?;

    let mut mods_state = load_state(&ctx.dir);
    if mods_state.remove(file).is_some() {
        write_state(&ctx.dir, &mods_state)?;
    }

    tracing::info!(
        instance = %ctx.id,
        file = %file,
        action = "mod_delete",
        "Deleted mod file"
    );
    Ok(())
}

fn force_warning(
    platform_disabled: bool,
    reason: &str,
    detail: Option<&str>,
    incompatible_reason: &Option<String>,
) -> String {
    let reason_clause = match (reason, detail) {
        ("client_only", _) => "该模组为客户端专属模组，服务端加载会在启动时报错".to_string(),
        ("missing_dependency", Some(detail)) => format!("该模组缺少必需的前置模组（{detail}）"),
        ("missing_dependency", None) => "该模组缺少必需的前置模组".to_string(),
        ("incompatible", _) => "该模组与当前实例的版本不兼容".to_string(),
        (_, Some(detail)) => format!("平台已禁用该模组（{detail}）"),
        _ => "平台已禁用该模组（可能是客户端专属或缺少前置依赖）".to_string(),
    };
    let base = if let Some(reason) = incompatible_reason {
        format!("该模组与当前实例不兼容（{reason}）")
    } else if platform_disabled {
        reason_clause
    } else {
        "该模组与当前实例不兼容".to_string()
    };
    format!(
        "{base}。如需强制启用，请以 {{\"force\": true}} 重新发起请求；强制启用可能导致服务端启动失败。"
    )
}

// ---------------------------------------------------------------------------
// State file
// ---------------------------------------------------------------------------

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn load_state(dir: &FsPath) -> ModsStateFile {
    let path = dir.join(MCS_DIR).join(STATE_FILE);
    let Ok(meta) = std::fs::metadata(&path) else {
        return ModsStateFile::new();
    };
    if !meta.is_file() || meta.len() > MAX_STATE_BYTES {
        return ModsStateFile::new();
    }
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            tracing::warn!(%error, path = %path.display(), "Ignoring unreadable mods-state.json");
            ModsStateFile::new()
        }),
        Err(_) => ModsStateFile::new(),
    }
}

fn write_state(dir: &FsPath, state: &ModsStateFile) -> Result<(), ModsError> {
    let mcs = dir.join(MCS_DIR);
    std::fs::create_dir_all(&mcs).map_err(|error| ModsError::Io(error.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&mcs, std::fs::Permissions::from_mode(0o700));
    }
    let path = mcs.join(STATE_FILE);
    let bytes = serde_json::to_vec_pretty(state).map_err(|error| ModsError::Io(error.to_string()))?;
    let tmp = mcs.join(format!("{STATE_FILE}.tmp.{}", std::process::id()));
    std::fs::write(&tmp, &bytes).map_err(|error| ModsError::Io(error.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, &path).map_err(|error| ModsError::Io(error.to_string()))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Hashing lives in `mod_scanner` (single canonical implementation shared by
// the scanner cache and this module); see `crate::mod_scanner`.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn build_jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buffer = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
            for (name, bytes) in entries {
                zip.start_file(name.to_string(), SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(bytes).unwrap();
            }
            zip.finish().unwrap();
        }
        buffer
    }

    fn write_jar(dir: &FsPath, name: &str, entries: &[(&str, &[u8])]) {
        std::fs::write(dir.join(name), build_jar(entries)).unwrap();
    }

    struct Fixture {
        dir: std::path::PathBuf,
        _temp: tempfile::TempDir,
    }

    fn fixture() -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_path_buf();
        std::fs::create_dir_all(dir.join("mods")).unwrap();
        Fixture { dir, _temp: temp }
    }

    fn context(dir: &FsPath, mc_version: &str, stopped: bool) -> ModsContext {
        ModsContext {
            id: "test".into(),
            dir: dir.to_path_buf(),
            mc_version: mc_version.into(),
            loader: Some(ModLoaderType::Fabric),
            loader_version: Some("0.15.7".into()),
            java_version: None,
            state: if stopped { InstanceState::Stopped } else { InstanceState::Running },
            recovery_required: false,
            has_pack_provenance: false,
        }
    }

    /// A context with an explicit lifecycle state and recovery flag.
    fn context_state(
        dir: &FsPath,
        mc_version: &str,
        state: InstanceState,
        recovery_required: bool,
    ) -> ModsContext {
        let mut ctx = context(dir, mc_version, false);
        ctx.state = state;
        ctx.recovery_required = recovery_required;
        ctx
    }

    /// The raw `fabric.mod.json` bytes for a minimal Fabric mod. Callers pass
    /// this to `write_jar`, which actually builds the jar.
    fn fabric(id: &str, version: &str, extra: &str) -> Vec<u8> {
        format!(
            r#"{{"schemaVersion":1,"id":"{id}","name":"{id}","version":"{version}"{extra}}}"#
        )
        .into_bytes()
    }

    // ---- suffix round-trip ------------------------------------------------

    #[test]
    fn suffix_classification_is_exact() {
        assert_eq!(split_state("a.jar"), Some(("a.jar".into(), FileState::Enabled)));
        assert_eq!(split_state("a.jar.disabled"), Some(("a.jar".into(), FileState::DisabledUser)));
        assert_eq!(
            split_state("a.jar.client-only-disabled"),
            Some(("a.jar".into(), FileState::DisabledPlatform))
        );
        assert_eq!(split_state("a.jar.bak"), None);
        assert_eq!(split_state("notes.txt"), None);
        // The platform suffix ends with `-disabled`, never `.disabled`.
        assert_ne!(
            split_state("a.jar.client-only-disabled").map(|(_, state)| state),
            Some(FileState::DisabledUser)
        );
    }

    #[test]
    fn disable_then_enable_round_trips_the_filename() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(&mods, "sodium.jar", &[("fabric.mod.json", fabric("sodium", "0.5.8", "").as_slice())]);
        let ctx = context(&fixture.dir, "1.20.1", true);

        let disabled = disable_entry(&ctx, "sodium.jar").unwrap();
        assert!(!disabled.enabled);
        assert_eq!(disabled.file, "sodium.jar.disabled");
        assert_eq!(disabled.disabled_by, Some("user"));
        assert_eq!(disabled.disabled_reason, Some("user"));
        assert!(mods.join("sodium.jar.disabled").exists());
        assert!(!mods.join("sodium.jar").exists());

        let enabled = enable_entry(&ctx, "sodium.jar.disabled", false).unwrap();
        assert!(enabled.enabled);
        assert_eq!(enabled.file, "sodium.jar");
        assert!(mods.join("sodium.jar").exists());
    }

    #[test]
    fn platform_disabled_requires_force_then_overrides() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(&mods, "clientmod.jar", &[("fabric.mod.json", fabric("clientmod", "1.0.0", "").as_slice())]);
        // Simulate an installer platform disable.
        std::fs::rename(mods.join("clientmod.jar"), mods.join("clientmod.jar.client-only-disabled")).unwrap();
        let ctx = context(&fixture.dir, "1.20.1", true);

        let before = get_entry(&ctx, "clientmod.jar.client-only-disabled").unwrap();
        assert_eq!(before.disabled_by, Some("platform"));
        assert_eq!(before.disabled_reason, Some("client_only"));

        let error = enable_entry(&ctx, "clientmod.jar.client-only-disabled", false).unwrap_err();
        match error {
            ModsError::ForceRequired { message, .. } => {
                assert!(message.contains("force"), "warning must mention force: {message}");
                assert!(message.contains("强制启用"));
            }
            other => panic!("expected ForceRequired, got {other:?}"),
        }
        assert!(mods.join("clientmod.jar.client-only-disabled").exists());

        let enabled = enable_entry(&ctx, "clientmod.jar.client-only-disabled", true).unwrap();
        assert!(enabled.enabled);
        assert!(mods.join("clientmod.jar").exists());
    }

    #[test]
    fn incompatible_mod_requires_force() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        // Requires MC >= 1.20.1 but the instance is 1.7.10.
        let json = br#"{"schemaVersion":1,"id":"newmod","version":"1.0.0","depends":{"minecraft":">=1.20.1"}}"#;
        write_jar(&mods, "newmod.jar", &[("fabric.mod.json", json)]);
        std::fs::write(mods.join("newmod.jar.disabled"), std::fs::read(mods.join("newmod.jar")).unwrap()).unwrap();
        std::fs::remove_file(mods.join("newmod.jar")).unwrap();
        let ctx = context(&fixture.dir, "1.7.10", true);

        let entry = get_entry(&ctx, "newmod.jar.disabled").unwrap();
        assert!(!entry.compatible);
        assert!(entry.incompatible_reason.as_deref().unwrap().contains("1.20.1"));

        let error = enable_entry(&ctx, "newmod.jar.disabled", false).unwrap_err();
        assert!(matches!(error, ModsError::ForceRequired { .. }), "got {error:?}");
        assert!(enable_entry(&ctx, "newmod.jar.disabled", true).is_ok());
    }

    #[test]
    fn bridge_companion_cannot_be_deleted_or_toggled() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(&mods, BRIDGE_COMPANION, &[("fabric.mod.json", fabric("mcs_bridge", "0.1.0", "").as_slice())]);
        let ctx = context(&fixture.dir, "1.20.1", true);

        let entry = get_entry(&ctx, BRIDGE_COMPANION).unwrap();
        assert!(entry.is_bridge);
        assert!(!entry.deletable);
        assert!(!entry.toggleable);
        assert_eq!(entry.source, "platform");

        assert!(matches!(
            delete_entry(&ctx, BRIDGE_COMPANION).unwrap_err(),
            ModsError::BridgeProtected { .. }
        ));
        assert!(matches!(
            disable_entry(&ctx, BRIDGE_COMPANION).unwrap_err(),
            ModsError::BridgeProtected { .. }
        ));
        // Nothing was touched.
        assert!(mods.join(BRIDGE_COMPANION).exists());
    }

    #[test]
    fn writes_are_refused_while_not_stopped() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(&mods, "a.jar", &[("fabric.mod.json", fabric("a", "1.0.0", "").as_slice())]);

        for state in [
            InstanceState::Starting,
            InstanceState::Running,
            InstanceState::Stopping,
        ] {
            let ctx = context_state(&fixture.dir, "1.20.1", state, false);
            assert!(matches!(
                disable_entry(&ctx, "a.jar").unwrap_err(),
                ModsError::NotStopped { state: got } if got == state
            ));
            assert!(matches!(
                enable_entry(&ctx, "a.jar", true).unwrap_err(),
                ModsError::NotStopped { state: got } if got == state
            ));
            assert!(matches!(
                delete_entry(&ctx, "a.jar").unwrap_err(),
                ModsError::NotStopped { state: got } if got == state
            ));
        }
    }

    #[test]
    fn writes_are_accepted_in_stopped_and_crashed() {
        for state in [InstanceState::Stopped, InstanceState::Crashed] {
            let fixture = fixture();
            let mods = fixture.dir.join("mods");
            write_jar(&mods, "sodium.jar", &[("fabric.mod.json", fabric("sodium", "0.5.8", "").as_slice())]);
            let ctx = context_state(&fixture.dir, "1.20.1", state, false);

            let disabled = disable_entry(&ctx, "sodium.jar").unwrap();
            assert_eq!(disabled.file, "sodium.jar.disabled", "{state:?}");
            assert!(!disabled.enabled);
            let enabled = enable_entry(&ctx, "sodium.jar.disabled", false).unwrap();
            assert!(enabled.enabled, "{state:?}");
            delete_entry(&ctx, "sodium.jar").unwrap();
            assert!(!mods.join("sodium.jar").exists(), "{state:?}");
        }
    }

    #[test]
    fn crashed_with_recovery_required_refuses_writes() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(&mods, "a.jar", &[("fabric.mod.json", fabric("a", "1.0.0", "").as_slice())]);
        let ctx = context_state(&fixture.dir, "1.20.1", InstanceState::Crashed, true);
        assert!(matches!(disable_entry(&ctx, "a.jar").unwrap_err(), ModsError::RecoveryRequired));
        assert!(matches!(
            enable_entry(&ctx, "a.jar", true).unwrap_err(),
            ModsError::RecoveryRequired
        ));
        assert!(matches!(delete_entry(&ctx, "a.jar").unwrap_err(), ModsError::RecoveryRequired));
        // Nothing was touched.
        assert!(mods.join("a.jar").exists());
    }

    #[test]
    fn crashed_entries_are_deletable_and_toggleable_but_bridge_is_not() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(&mods, "a.jar", &[("fabric.mod.json", fabric("a", "1.0.0", "").as_slice())]);
        write_jar(&mods, BRIDGE_COMPANION, &[("fabric.mod.json", fabric("mcs_bridge", "0.1.0", "").as_slice())]);
        let ctx = context_state(&fixture.dir, "1.20.1", InstanceState::Crashed, false);
        let response = build_response(&ctx).unwrap();
        let a = response.mods.iter().find(|entry| entry.file == "a.jar").unwrap();
        assert!(a.deletable);
        assert!(a.toggleable);
        let bridge = response.mods.iter().find(|entry| entry.file == BRIDGE_COMPANION).unwrap();
        assert!(bridge.is_bridge);
        assert!(!bridge.deletable);
        assert!(!bridge.toggleable);

        // The detail endpoint reports the same flags as the list.
        let detail = get_entry(&ctx, "a.jar").unwrap();
        assert!(detail.deletable && detail.toggleable);
        let bridge_detail = get_entry(&ctx, BRIDGE_COMPANION).unwrap();
        assert!(!bridge_detail.deletable && !bridge_detail.toggleable);

        // A crashed-but-unknown instance locks every control.
        let locked = context_state(&fixture.dir, "1.20.1", InstanceState::Crashed, true);
        let response = build_response(&locked).unwrap();
        assert!(response.mods.iter().all(|entry| !entry.deletable && !entry.toggleable));
    }

    #[test]
    fn refusal_messages_name_the_actual_state() {
        assert!(not_stopped_message(InstanceState::Running).contains("正在运行中"));
        assert!(not_stopped_message(InstanceState::Starting).contains("正在启动中"));
        assert!(not_stopped_message(InstanceState::Stopping).contains("正在停止中"));
    }

    #[test]
    fn dependency_satisfaction_uses_provides_and_nested_jij() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        // A "fabric-api"-like provider exposing `fabric` and a nested module.
        let nested = build_jar(&[(
            "fabric.mod.json",
            br#"{"id":"nested_module"}"#,
        )]);
        let provider = build_jar(&[
            (
                "fabric.mod.json",
                br#"{"id":"fabric-api","version":"0.100.0","provides":["fabric"],"jars":[{"file":"META-INF/jars/nested.jar"}]}"#,
            ),
            ("META-INF/jars/nested.jar", &nested),
        ]);
        std::fs::write(mods.join("fabric-api.jar"), provider).unwrap();
        let consumer = br#"{"id":"consumer","version":"1.0.0","depends":{"fabric":"*","nested_module":"*","absentmod":"*"}}"#;
        write_jar(&mods, "consumer.jar", &[("fabric.mod.json", consumer)]);

        let ctx = context(&fixture.dir, "1.20.1", true);
        let response = build_response(&ctx).unwrap();
        let consumer = response.mods.iter().find(|entry| entry.file == "consumer.jar").unwrap();
        let by_id = |id: &str| consumer.dependencies.iter().find(|dep| dep.mod_id == id).unwrap();
        assert!(by_id("fabric").satisfied);
        assert_eq!(by_id("fabric").satisfied_by.as_deref(), Some("fabric-api"));
        assert!(by_id("nested_module").satisfied);
        assert!(!by_id("absentmod").satisfied);
        assert_eq!(response.counts.missing_deps, 1);
    }

    // ---- dependency status contract --------------------------------------

    fn dep_of<'a>(response: &'a ModsResponse, file: &str, mod_id: &str) -> &'a DependencyEntry {
        response
            .mods
            .iter()
            .find(|entry| entry.file == file)
            .unwrap_or_else(|| panic!("no mod {file}"))
            .dependencies
            .iter()
            .find(|dep| dep.mod_id == mod_id)
            .unwrap_or_else(|| panic!("no dependency {mod_id}"))
    }

    #[test]
    fn depends_via_provides_resolves_to_the_declaring_mod_not_a_bystander() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        // `fabric` is provided by a mod whose own id is `fabric-api`...
        write_jar(
            &mods,
            "fabric-api.jar",
            &[("fabric.mod.json", br#"{"id":"fabric-api","version":"0.100.0","provides":["fabric"]}"#)],
        );
        // ...and an unrelated mod that provides nothing sits alongside it.
        write_jar(
            &mods,
            "coroutil.jar",
            &[("fabric.mod.json", br#"{"id":"coroutil","version":"1.3.7"}"#)],
        );
        write_jar(
            &mods,
            "consumer.jar",
            &[("fabric.mod.json", br#"{"id":"consumer","version":"1.0.0","depends":{"fabric":">=0.83.0"}}"#)],
        );
        let ctx = context(&fixture.dir, "1.20.1", true);
        let response = build_response(&ctx).unwrap();
        let dep = dep_of(&response, "consumer.jar", "fabric");
        assert_eq!(dep.status, "satisfied");
        assert!(dep.satisfied);
        assert_eq!(dep.satisfied_by.as_deref(), Some("fabric-api"));
        assert_eq!(dep.provider_file.as_deref(), Some("fabric-api.jar"));
        assert_eq!(dep.provider_version.as_deref(), Some("0.100.0"));
        assert_eq!(dep.provider_enabled, Some(true));
        assert_ne!(dep.satisfied_by.as_deref(), Some("coroutil"));
        assert_eq!(response.counts.missing_deps, 0);
    }

    #[test]
    fn depends_with_only_a_bystander_is_missing_never_a_bogus_provider() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(
            &mods,
            "coroutil.jar",
            &[("fabric.mod.json", br#"{"id":"coroutil","version":"1.3.7"}"#)],
        );
        write_jar(
            &mods,
            "consumer.jar",
            &[("fabric.mod.json", br#"{"id":"consumer","version":"1.0.0","depends":{"fabric":">=0.83.0"}}"#)],
        );
        let ctx = context(&fixture.dir, "1.20.1", true);
        let response = build_response(&ctx).unwrap();
        let dep = dep_of(&response, "consumer.jar", "fabric");
        assert_eq!(dep.status, "missing");
        assert!(!dep.satisfied);
        assert!(dep.satisfied_by.is_none());
        assert!(dep.provider_file.is_none());
        assert_eq!(response.counts.missing_deps, 1);
    }

    #[test]
    fn nested_jar_provider_keeps_its_own_identity() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        // Mirrors `coroutil`: a bundle whose *nested* jar provides `fabric`.
        let nested = build_jar(&[(
            "fabric.mod.json",
            br#"{"id":"fabric-api","version":"0.83.0+1.20.1","provides":["fabric"]}"#,
        )]);
        let bundle = build_jar(&[
            (
                "fabric.mod.json",
                br#"{"id":"coroutil","version":"1.3.7","jars":[{"file":"META-INF/jars/fabric-api.jar"}]}"#,
            ),
            ("META-INF/jars/fabric-api.jar", &nested),
        ]);
        std::fs::write(mods.join("coroutil.jar"), bundle).unwrap();
        write_jar(
            &mods,
            "consumer.jar",
            &[("fabric.mod.json", br#"{"id":"consumer","version":"1.0.0","depends":{"fabric":">=0.83.0"}}"#)],
        );
        let ctx = context(&fixture.dir, "1.20.1", true);
        let response = build_response(&ctx).unwrap();
        let dep = dep_of(&response, "consumer.jar", "fabric");
        assert_eq!(dep.status, "satisfied");
        // The provider is the nested mod's own id, not the container jar.
        assert_eq!(dep.satisfied_by.as_deref(), Some("fabric-api"));
        assert_eq!(dep.provider_file.as_deref(), Some("coroutil.jar"));
        assert_eq!(dep.provider_version.as_deref(), Some("0.83.0+1.20.1"));
    }

    #[test]
    fn breaks_conflicts_only_when_a_present_target_matches_the_range() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(&mods, "oldlib.jar", &[("fabric.mod.json", fabric("oldlib", "0.5.0", "").as_slice())]);
        write_jar(&mods, "newlib.jar", &[("fabric.mod.json", fabric("newlib", "2.0.0", "").as_slice())]);
        let json = br#"{"id":"consumer","version":"1.0.0","breaks":{"absent":"<1.0.0","oldlib":"<1.0.0","newlib":"<1.0.0"}}"#;
        write_jar(&mods, "consumer.jar", &[("fabric.mod.json", json)]);
        let ctx = context(&fixture.dir, "1.20.1", true);
        let response = build_response(&ctx).unwrap();
        // Absent target: fine.
        assert_eq!(dep_of(&response, "consumer.jar", "absent").status, "no_problem");
        // Present and inside the break range: a real conflict.
        let conflict = dep_of(&response, "consumer.jar", "oldlib");
        assert_eq!(conflict.status, "conflict");
        assert!(!conflict.satisfied);
        assert_eq!(conflict.provider_file.as_deref(), Some("oldlib.jar"));
        // Present but outside the break range: fine.
        assert_eq!(dep_of(&response, "consumer.jar", "newlib").status, "no_problem");
        assert_eq!(response.counts.conflicts, 1);
        assert_eq!(response.counts.missing_deps, 0);
    }

    #[test]
    fn disabled_provider_is_disabled_not_missing_for_both_suffixes() {
        for suffix in [".disabled", ".client-only-disabled"] {
            let fixture = fixture();
            let mods = fixture.dir.join("mods");
            let sodium = fabric("sodium", "0.5.13", "");
            write_jar(
                &mods,
                &format!("sodium.jar{suffix}"),
                &[("fabric.mod.json", sodium.as_slice())],
            );
            write_jar(
                &mods,
                "iris.jar",
                &[("fabric.mod.json", br#"{"id":"iris","version":"1.7.6","depends":{"sodium":">=0.5.6"}}"#)],
            );
            let ctx = context(&fixture.dir, "1.20.1", true);
            let response = build_response(&ctx).unwrap();
            let dep = dep_of(&response, "iris.jar", "sodium");
            assert_eq!(dep.status, "disabled", "suffix {suffix}");
            assert!(!dep.satisfied);
            assert_eq!(dep.provider_enabled, Some(false), "suffix {suffix}");
            assert_eq!(dep.provider_file, Some(format!("sodium.jar{suffix}")));
            assert_eq!(dep.provider_version.as_deref(), Some("0.5.13"));
            assert_eq!(response.counts.disabled_deps, 1, "suffix {suffix}");
            assert_eq!(response.counts.missing_deps, 0, "suffix {suffix}");
        }
    }

    #[test]
    fn enabled_provider_out_of_range_is_version_mismatch_not_missing() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(&mods, "lib.jar", &[("fabric.mod.json", fabric("lib", "1.0.0", "").as_slice())]);
        write_jar(
            &mods,
            "consumer.jar",
            &[("fabric.mod.json", br#"{"id":"consumer","version":"1.0.0","depends":{"lib":">=2.0.0"}}"#)],
        );
        let ctx = context(&fixture.dir, "1.20.1", true);
        let response = build_response(&ctx).unwrap();
        let dep = dep_of(&response, "consumer.jar", "lib");
        assert_eq!(dep.status, "version_mismatch");
        assert!(!dep.satisfied);
        assert_eq!(dep.provider_version.as_deref(), Some("1.0.0"));
        assert_eq!(dep.provider_enabled, Some(true));
        assert_eq!(response.counts.version_mismatch_deps, 1);
        assert_eq!(response.counts.missing_deps, 0);
    }

    #[test]
    fn absent_recommends_is_no_problem_and_never_counted() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(
            &mods,
            "consumer.jar",
            &[("fabric.mod.json", br#"{"id":"consumer","version":"1.0.0","recommends":{"nice":"*"}}"#)],
        );
        let ctx = context(&fixture.dir, "1.20.1", true);
        let response = build_response(&ctx).unwrap();
        let dep = dep_of(&response, "consumer.jar", "nice");
        assert_eq!(dep.kind, "recommends");
        assert_eq!(dep.status, "no_problem");
        assert_eq!(dep.status_label, "无需处理");
        assert!(!dep.satisfied);
        assert_eq!(response.counts.missing_deps, 0);
        assert_eq!(response.counts.disabled_deps, 0);
        assert_eq!(response.counts.version_mismatch_deps, 0);
        assert_eq!(response.counts.conflicts, 0);
    }

    #[test]
    fn counts_classify_each_mod_once_per_class() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(
            &mods,
            "sodium.jar.client-only-disabled",
            &[("fabric.mod.json", fabric("sodium", "0.5.13", "").as_slice())],
        );
        write_jar(
            &mods,
            "iris.jar",
            &[("fabric.mod.json", br#"{"id":"iris","version":"1.7.6","depends":{"sodium":">=0.5.6"}}"#)],
        );
        // `extra` is one mod but has two problem classes; it must be counted in
        // each exactly once, and `sodium` itself is a plain disabled mod.
        write_jar(
            &mods,
            "extra.jar",
            &[("fabric.mod.json", br#"{"id":"extra","version":"0.5.9","depends":{"sodium":"*","absent":"*"}}"#)],
        );
        let ctx = context(&fixture.dir, "1.20.1", true);
        let response = build_response(&ctx).unwrap();
        assert_eq!(response.counts.total, 3);
        assert_eq!(response.counts.enabled, 2);
        assert_eq!(response.counts.disabled_platform, 1);
        assert_eq!(response.counts.missing_deps, 1);
        assert_eq!(response.counts.disabled_deps, 2);
        assert_eq!(response.counts.version_mismatch_deps, 0);
        assert_eq!(response.counts.conflicts, 0);
        // Platform disable is shown in Chinese, never as the raw enum.
        let sodium = response
            .mods
            .iter()
            .find(|entry| entry.file.starts_with("sodium"))
            .unwrap();
        assert_eq!(sodium.disabled_reason, Some("client_only"));
        assert_eq!(sodium.disabled_reason_label, Some("客户端专属模组"));
    }

    #[test]
    fn disabled_reason_label_maps_every_known_reason() {
        assert_eq!(disabled_reason_label("client_only"), Some("客户端专属模组"));
        assert_eq!(disabled_reason_label("missing_dependency"), Some("缺少前置依赖"));
        assert_eq!(disabled_reason_label("incompatible"), Some("与当前版本不兼容"));
        assert_eq!(disabled_reason_label("user"), Some("用户手动禁用"));
        assert_eq!(disabled_reason_label("override"), None);
    }

    // ---- dependency diagnostics audit regressions -------------------------

    /// A disabled requester's edges are still detailed, but never inflate the
    /// server's actionable counters (all real BMC2 "missing" came from
    /// client-only-disabled mods that never load on the server).
    #[test]
    fn disabled_requester_does_not_inflate_dependency_counts() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        // A disabled requester with a genuinely missing dependency.
        write_jar(
            &mods,
            "clientaddon.jar.client-only-disabled",
            &[("fabric.mod.json", br#"{"id":"clientaddon","version":"1.0.0","depends":{"absentmod":"*"}}"#)],
        );
        // An enabled requester with the same missing dependency.
        write_jar(
            &mods,
            "servermod.jar",
            &[("fabric.mod.json", br#"{"id":"servermod","version":"1.0.0","depends":{"alsomissing":"*"}}"#)],
        );
        let ctx = context(&fixture.dir, "1.20.1", true);
        let response = build_response(&ctx).unwrap();
        // Only the enabled requester's missing edge is counted.
        assert_eq!(response.counts.missing_deps, 1);
        // The disabled requester's detail still exists.
        let disabled = response
            .mods
            .iter()
            .find(|entry| entry.file == "clientaddon.jar.client-only-disabled")
            .unwrap();
        let dep = disabled
            .dependencies
            .iter()
            .find(|dep| dep.mod_id == "absentmod")
            .unwrap();
        assert_eq!(dep.status, "missing");
    }

    /// A recommendation whose target is merely disabled is not a defect.
    #[test]
    fn recommends_disabled_provider_is_no_problem() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(
            &mods,
            "modmenu.jar.client-only-disabled",
            &[("fabric.mod.json", fabric("modmenu", "7.2.2", "").as_slice())],
        );
        write_jar(
            &mods,
            "debugify.jar",
            &[("fabric.mod.json", br#"{"id":"debugify","version":"1.0.0","recommends":{"modmenu":"*"}}"#)],
        );
        let ctx = context(&fixture.dir, "1.20.1", true);
        let response = build_response(&ctx).unwrap();
        let dep = dep_of(&response, "debugify.jar", "modmenu");
        assert_eq!(dep.kind, "recommends");
        assert_eq!(dep.status, "no_problem");
        assert_eq!(response.counts.disabled_deps, 0);
    }

    /// A `breaks` against a disabled target cannot happen (it never loads).
    #[test]
    fn breaks_disabled_target_is_no_problem() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(
            &mods,
            "sodium.jar.disabled",
            &[("fabric.mod.json", fabric("sodium", "0.5.13", "").as_slice())],
        );
        write_jar(
            &mods,
            "grassify.jar",
            &[("fabric.mod.json", br#"{"id":"grassify","version":"1.0.0","breaks":{"sodium":"<1.0.0"}}"#)],
        );
        let ctx = context(&fixture.dir, "1.20.1", true);
        let response = build_response(&ctx).unwrap();
        assert_eq!(dep_of(&response, "grassify.jar", "sodium").status, "no_problem");
        assert_eq!(response.counts.conflicts, 0);
    }

    /// The two false BMC2 `breaks` conflicts the audit found must not fire: a
    /// significant `-suffix` is compared, and a trailing `-` is not
    /// "matches everything".
    #[test]
    fn audited_false_breaks_conflicts_do_not_fire() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(
            &mods,
            "structureessentials.jar",
            &[("fabric.mod.json", fabric("structureessentials", "1.20.1-4.8", "").as_slice())],
        );
        write_jar(
            &mods,
            "cloth-config2.jar",
            &[("fabric.mod.json", fabric("cloth-config2", "11.1.136", "").as_slice())],
        );
        write_jar(
            &mods,
            "bumblezone.jar",
            &[("fabric.mod.json", br#"{"id":"the_bumblezone","version":"7.9.8","breaks":{"structureessentials":"=1.20.1-4.5"}}"#)],
        );
        write_jar(
            &mods,
            "rei.jar",
            &[("fabric.mod.json", br#"{"id":"roughlyenoughitems","version":"12.1.785","breaks":{"cloth-config2":"<6.2-"}}"#)],
        );
        let ctx = context(&fixture.dir, "1.20.1", true);
        let response = build_response(&ctx).unwrap();
        assert_eq!(dep_of(&response, "bumblezone.jar", "structureessentials").status, "no_problem");
        assert_eq!(dep_of(&response, "rei.jar", "cloth-config2").status, "no_problem");
        assert_eq!(response.counts.conflicts, 0);
    }

    /// Built-ins are checked against the instance runtime, never a bare `true`.
    #[test]
    fn builtin_ranges_are_checked_against_the_runtime() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(
            &mods,
            "consumer.jar",
            &[("fabric.mod.json", br#"{"id":"consumer","version":"1.0.0","depends":{"minecraft":">=1.21","java":">=17","fabricloader":"*"}}"#)],
        );
        // Instance is MC 1.20.1 with Fabric loader 0.15.7.
        let ctx = context(&fixture.dir, "1.20.1", true);
        let response = build_response(&ctx).unwrap();
        // `>=1.21` against 1.20.1 is a definite mismatch.
        assert_eq!(dep_of(&response, "consumer.jar", "minecraft").status, "version_mismatch");
        // The JVM version is not known, so `java` is `unknown`, never satisfied.
        let java = dep_of(&response, "consumer.jar", "java");
        assert_eq!(java.status, "unknown");
        assert!(!java.satisfied);
        // A trivial loader range is satisfied.
        assert!(dep_of(&response, "consumer.jar", "fabricloader").satisfied);
    }

    /// Opt-in smoke check against a real instance directory. Skipped unless
    /// `MCS_BMC2_INSTANCE_DIR` points at one, so it is never a hard dependency.
    #[test]
    fn real_instance_smoke_check_when_configured() {
        let Ok(dir) = std::env::var("MCS_BMC2_INSTANCE_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        if !dir.join("mods").is_dir() {
            return;
        }
        let mut ctx = context_state(&dir, "1.20.1", InstanceState::Stopped, false);
        ctx.loader_version = resolve_fabric_loader_from_disk(&dir).or_else(|| Some("0.19.3".into()));
        ctx.java_version = Some("17".into());
        let response = build_response(&ctx).unwrap();
        eprintln!("BMC2 counts: {:?}", response.counts);
        for entry in &response.mods {
            if !entry.compatible {
                eprintln!(
                    "  INCOMPAT {} mc_range={:?} loader_range={:?} reason={:?}",
                    entry.file, entry.mc_range, entry.loader_range, entry.incompatible_reason
                );
            }
            if entry.enabled {
                for dep in &entry.dependencies {
                    if dep.status != "satisfied" && dep.status != "no_problem" {
                        eprintln!(
                            "  ENABLED-DEP {} {} {} range={:?} -> {} by={:?} provider={:?}@{:?}",
                            entry.file, dep.kind, dep.mod_id, dep.version_range, dep.status,
                            dep.satisfied_by, dep.provider_file, dep.provider_version
                        );
                    }
                }
            }
            if entry.file.contains("bclib") {
                for dep in &entry.dependencies {
                    eprintln!(
                        "  bclib {} {} range={:?} -> {} by={:?} provider={:?}@{:?}",
                        dep.kind, dep.mod_id, dep.version_range, dep.status, dep.satisfied_by,
                        dep.provider_file, dep.provider_version
                    );
                }
            }
        }
    }

    #[test]
    fn compatibility_uses_real_instance_version() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        let json = br#"{"id":"modern","version":"1.0.0","depends":{"minecraft":">=1.20.1"}}"#;
        write_jar(&mods, "modern.jar", &[("fabric.mod.json", json)]);
        let legacy = context(&fixture.dir, "1.7.10", true);
        let response = build_response(&legacy).unwrap();
        let entry = response.mods.iter().find(|entry| entry.file == "modern.jar").unwrap();
        assert!(!entry.compatible);
        assert_eq!(response.counts.incompatible, 1);
    }

    #[test]
    fn counts_add_up_and_duplicates_are_flagged() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(&mods, "a-one.jar", &[("fabric.mod.json", fabric("shared", "1.0.0", "").as_slice())]);
        write_jar(&mods, "a-two.jar", &[("fabric.mod.json", fabric("shared", "1.0.1", "").as_slice())]);
        write_jar(&mods, "b.jar", &[("fabric.mod.json", fabric("b", "1.0.0", "").as_slice())]);
        std::fs::write(mods.join("b.jar.disabled"), std::fs::read(mods.join("b.jar")).unwrap()).unwrap();
        std::fs::remove_file(mods.join("b.jar")).unwrap();
        write_jar(&mods, "unknown.jar", &[("README.txt", b"x")]);

        let ctx = context(&fixture.dir, "1.20.1", true);
        let response = build_response(&ctx).unwrap();
        assert_eq!(response.counts.total, 4);
        assert_eq!(response.counts.enabled, 3);
        assert_eq!(response.counts.disabled_user, 1);
        assert_eq!(response.counts.duplicate, 1);
        assert_eq!(response.counts.unparsed, 1);
        let duplicate = response
            .mods
            .iter()
            .find(|entry| entry.duplicate_of.is_some())
            .unwrap();
        assert!(duplicate.duplicate_of.as_deref().unwrap().starts_with("a-"));
        assert!(response
            .mods
            .iter()
            .any(|entry| { entry.file == "unknown.jar" && entry.parse_error.is_some() }));
    }

    #[test]
    fn traversal_and_symlinks_are_rejected() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(&mods, "safe.jar", &[("fabric.mod.json", fabric("safe", "1.0.0", "").as_slice())]);
        let ctx = context(&fixture.dir, "1.20.1", true);

        for bad in ["", ".", "..", "../evil.jar", "sub/evil.jar", "/abs.jar", "a.txt"] {
            assert!(matches!(disable_entry(&ctx, bad), Err(ModsError::Invalid(_))), "should reject {bad:?}");
            assert!(matches!(delete_entry(&ctx, bad), Err(ModsError::Invalid(_))), "should reject {bad:?}");
        }

        #[cfg(unix)]
        {
            let outside = fixture.dir.join("outside.jar");
            write_jar(&fixture.dir, "outside.jar", &[("fabric.mod.json", fabric("outside", "1.0.0", "").as_slice())]);
            std::os::unix::fs::symlink(&outside, mods.join("evil.jar")).unwrap();
            // Listing must not follow the symlink.
            let response = build_response(&ctx).unwrap();
            assert!(response.mods.iter().all(|entry| entry.file != "evil.jar"));
            // Mutating it is rejected outright.
            assert!(matches!(
                delete_entry(&ctx, "evil.jar").unwrap_err(),
                ModsError::Invalid(_)
            ));
        }
    }

    #[test]
    fn state_file_records_detail_and_at_ms() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(&mods, "sodium.jar", &[("fabric.mod.json", fabric("sodium", "0.5.8", "").as_slice())]);
        let ctx = context(&fixture.dir, "1.20.1", true);
        disable_entry(&ctx, "sodium.jar").unwrap();

        let state_path = fixture.dir.join(MCS_DIR).join(STATE_FILE);
        let raw = std::fs::read(&state_path).unwrap();
        let parsed: ModsStateFile = serde_json::from_slice(&raw).unwrap();
        let record = parsed.get("sodium.jar.disabled").unwrap();
        assert_eq!(record.by, "user");
        assert_eq!(record.reason, "user");
        assert!(record.detail.is_some());
        assert!(record.at_ms.is_some());

        // And the detail survives back into the API projection.
        let response = build_response(&ctx).unwrap();
        let entry = response.mods.iter().find(|entry| entry.file == "sodium.jar.disabled").unwrap();
        assert!(entry.disabled_detail.is_some());
        assert!(entry.disabled_at_ms.is_some());
    }

    #[test]
    fn curseforge_fingerprint_matches_reference_values() {
        // Regression guard for the MurmurHash2(seed=1) finalisation on empty
        // input (it is NOT `seed` because of the trailing avalanche mix).
        assert_eq!(curseforge_fingerprint(b""), 1540447798);
        // Whitespace bytes are ignored, so these two hash identically.
        let with_ws = b"hello world\r\n\t";
        let without_ws = b"helloworld";
        assert_eq!(curseforge_fingerprint(with_ws), curseforge_fingerprint(without_ws));
        // A BOM is stripped.
        let bom = [0xEF, 0xBB, 0xBF, b'h', b'i'];
        assert_eq!(curseforge_fingerprint(&bom), curseforge_fingerprint(b"hi"));
        // Non-empty data changes the value.
        assert_ne!(curseforge_fingerprint(b"a"), curseforge_fingerprint(b"b"));
        // Known MurmurHash2 32-bit value for "hello" with seed 1.
        assert_eq!(murmur2_32(b"hello"), 0xa631_918e);
    }

    #[test]
    fn hashes_include_all_provider_algorithms() {
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(&mods, "hashed.jar", &[("fabric.mod.json", fabric("hashed", "1.0.0", "").as_slice())]);
        let ctx = context(&fixture.dir, "1.20.1", true);
        let entry = get_entry(&ctx, "hashed.jar").unwrap();
        assert_eq!(entry.hashes.sha1.len(), 40);
        assert_eq!(entry.hashes.sha256.len(), 64);
        assert_eq!(entry.hashes.sha512.len(), 128);
        assert_eq!(entry.hashes.sha256, entry.sha256);
        assert!(entry.hashes.murmur2 != 0);
        // Reserved provider fields stay null/empty.
        assert!(entry.provider.is_none());
        assert!(entry.icon_url.is_none());
        assert!(entry.categories.is_empty());
    }

    #[test]
    fn role_metadata_is_reported_and_origin_info_is_ignored_for_ids() {
        // A pack-provenance instance reports `pack`; a plain one reports `manual`.
        let fixture = fixture();
        let mods = fixture.dir.join("mods");
        write_jar(&mods, "a.jar", &[("fabric.mod.json", fabric("a", "1.0.0", "").as_slice())]);
        let mut ctx = context(&fixture.dir, "1.20.1", true);
        assert_eq!(get_entry(&ctx, "a.jar").unwrap().source, "manual");
        ctx.has_pack_provenance = true;
        let entry = get_entry(&ctx, "a.jar").unwrap();
        assert_eq!(entry.source, "pack");
        assert!(entry.pack_project_id.is_none());
    }

    #[test]
    fn unsupported_disable_suffixes_are_not_mods() {
        assert!(sanitize_file("mod.jar.old").is_err());
        assert!(sanitize_file("mod.JAR").is_err());
        assert!(sanitize_file("mod.jar").is_ok());
        assert!(sanitize_file("mod.jar.disabled").is_ok());
        assert!(sanitize_file("mod.jar.client-only-disabled").is_ok());
    }

    // ---- HTTP layer: honest status codes ---------------------------------

    struct NoopInspector;
    impl crate::application::ProcessInspector for NoopInspector {
        fn ensure_stopped(&self, _: &FsPath) -> Result<(), AppError> {
            Ok(())
        }
        fn identity(&self, _: u32) -> Option<String> {
            None
        }
    }

    struct StubAuth;
    #[async_trait::async_trait]
    impl Authenticator for StubAuth {
        async fn authenticate(&self, _session: &str) -> Result<crate::auth::Actor, crate::auth::AuthError> {
            Ok(crate::auth::Actor {
                sub: "user:test".into(),
                username: "test".into(),
            })
        }
    }

    async fn http_fixture() -> (String, Arc<crate::application::Application>, Arc<dyn crate::application::ApplicationStore>, tempfile::TempDir) {
        use crate::application::{ApplicationConfig, ApplicationStore, SqliteStore, StoredInstance};
        use crate::installer::types::LaunchSpec;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let instances_root = root.join("instances");
        let java_root = root.join("java");
        std::fs::create_dir_all(&instances_root).unwrap();
        std::fs::create_dir_all(&java_root).unwrap();
        let java = java_root.join("java");
        std::fs::write(&java, b"#!/bin/sh\n").unwrap();
        let config = ApplicationConfig {
            database_path: root.join("state/db.sqlite"),
            instances_root: instances_root.clone(),
            java_roots: vec![java_root],
        };
        let store: Arc<dyn ApplicationStore> =
            Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
        let dir = instances_root.join("inst");
        std::fs::create_dir_all(dir.join("mods")).unwrap();
        write_jar(&dir.join("mods"), "client.jar", &[("fabric.mod.json", fabric("client", "1.0.0", "").as_slice())]);
        std::fs::rename(dir.join("mods/client.jar"), dir.join("mods/client.jar.client-only-disabled")).unwrap();
        write_jar(&dir.join("mods"), "plain.jar", &[("fabric.mod.json", fabric("plain", "1.0.0", "").as_slice())]);
        write_jar(&dir.join("mods"), BRIDGE_COMPANION, &[("fabric.mod.json", fabric("mcs_bridge", "0.1.0", "").as_slice())]);
        let metadata = crate::instance::InstanceMetadata {
            id: "inst".into(),
            name: "inst".into(),
            mc_version: "1.20.1".into(),
            loader: Some(ModLoaderType::Fabric),
            loader_version: Some("0.15.7".into()),
            instance_dir: dir.clone(),
            launch_spec: LaunchSpec {
                working_dir: dir.clone(),
                java_path: java.clone(),
                jvm_args: vec!["-jar".into(), "server.jar".into()],
                env: HashMap::new(),
            },
            jvm_options: None,
            state: InstanceState::Stopped,
            pid: None,
            modpack_info: None,
            created_at: "1".into(),
            updated_at: "1".into(),
        };
        store
            .insert_instance(StoredInstance {
                metadata,
                last_error: None,
                recovery_required: false,
            })
            .await
            .unwrap();
        let app = crate::application::Application::initialize_with_inspector(
            config,
            store.clone(),
            Arc::new(NoopInspector),
        )
        .await
        .unwrap();
        let router = router(app.clone(), Arc::new(StubAuth), "http://localhost:3000".into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (format!("http://{addr}"), app, store, temp)
    }

    #[tokio::test]
    async fn http_layer_returns_honest_status_codes() {
        let (base, _app, store, _temp) = http_fixture().await;
        let client = reqwest::Client::new();
        let url = |path: &str| format!("{base}{path}");

        // GET list is read-only: no CSRF headers required.
        let list = client
            .get(url("/api/instances/inst/mods"))
            .header("Cookie", "auth_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(list.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = list.json().await.unwrap();
        assert_eq!(body["counts"]["total"], 3);
        assert_eq!(body["mods_dir_exists"], true);
        let bridge = body["mods"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["file"] == BRIDGE_COMPANION)
            .unwrap();
        assert_eq!(bridge["is_bridge"], true);
        assert_eq!(bridge["deletable"], false);
        let platform = body["mods"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["file"] == "client.jar.client-only-disabled")
            .unwrap();
        assert_eq!(platform["disabled_by"], "platform");
        assert_eq!(platform["disabled_reason"], "client_only");
        assert!(platform["hashes"]["sha1"].as_str().unwrap().len() == 40);

        // Enabling a platform-disabled mod without force is a 409.
        let blocked = client
            .post(url("/api/instances/inst/mods/client.jar.client-only-disabled/enable"))
            .header("Cookie", "auth_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({"force": false}))
            .send()
            .await
            .unwrap();
        assert_eq!(blocked.status(), reqwest::StatusCode::CONFLICT);
        let body: serde_json::Value = blocked.json().await.unwrap();
        assert_eq!(body["error"], "force_required");

        // With force:true it succeeds and the mod becomes enabled.
        let forced = client
            .post(url("/api/instances/inst/mods/client.jar.client-only-disabled/enable"))
            .header("Cookie", "auth_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({"force": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(forced.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = forced.json().await.unwrap();
        assert_eq!(body["enabled"], true);

        // Bridge deletion is refused with an honest Chinese message.
        let bridge_delete = client
            .delete(url("/api/instances/inst/mods/mcs-bridge-companion.jar"))
            .header("Cookie", "auth_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .send()
            .await
            .unwrap();
        assert_eq!(bridge_delete.status(), reqwest::StatusCode::CONFLICT);
        let body: serde_json::Value = bridge_delete.json().await.unwrap();
        assert_eq!(body["error"], "bridge_protected");
        assert!(body["message"].as_str().unwrap().contains("禁止"));

        // A normal delete is 204.
        let deleted = client
            .delete(url("/api/instances/inst/mods/plain.jar"))
            .header("Cookie", "auth_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .send()
            .await
            .unwrap();
        assert_eq!(deleted.status(), reqwest::StatusCode::NO_CONTENT);

        // Detail view for a missing file is 404.
        let missing = client
            .get(url("/api/instances/inst/mods/nope.jar"))
            .header("Cookie", "auth_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);

        // While the instance is running, every write is a 409 (no queuing).
        let mut running = store.get_instance("inst").await.unwrap();
        running.metadata.state = InstanceState::Running;
        running.metadata.pid = Some(4242);
        store.save_instance(running).await.unwrap();
        let refused = client
            .post(url("/api/instances/inst/mods/client.jar/disable"))
            .header("Cookie", "auth_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), reqwest::StatusCode::CONFLICT);
        let body: serde_json::Value = refused.json().await.unwrap();
        assert_eq!(body["error"], "state_conflict");
        assert!(body["message"].as_str().unwrap().contains("正在运行中"));

        // A genuinely dead crashed instance (recovery not required) is writable.
        let mut crashed = store.get_instance("inst").await.unwrap();
        crashed.metadata.state = InstanceState::Crashed;
        crashed.metadata.pid = None;
        crashed.recovery_required = false;
        store.save_instance(crashed).await.unwrap();
        let accepted = client
            .post(url("/api/instances/inst/mods/client.jar/disable"))
            .header("Cookie", "auth_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(accepted.status(), reqwest::StatusCode::OK);

        // A crashed instance whose old process may still exist is refused with
        // an honest Chinese message telling the operator to recover first.
        let mut unknown = store.get_instance("inst").await.unwrap();
        unknown.recovery_required = true;
        store.save_instance(unknown).await.unwrap();
        let refused = client
            .delete(url("/api/instances/inst/mods/client.jar.disabled"))
            .header("Cookie", "auth_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), reqwest::StatusCode::CONFLICT);
        let body: serde_json::Value = refused.json().await.unwrap();
        assert_eq!(body["error"], "state_conflict");
        assert!(body["message"].as_str().unwrap().contains("恢复"));
    }

    #[tokio::test]
    async fn http_scanner_refresh_events_assets_and_description_flow() {
        let (base, app, _store, temp) = http_fixture().await;
        let client = reqwest::Client::new();
        let url = |path: &str| format!("{base}{path}");
        let mods_dir = temp.path().canonicalize().unwrap().join("instances/inst/mods");

        // Write a jar that embeds a valid PNG icon.
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend_from_slice(b"test-embedded-icon");
        write_jar(
            &mods_dir,
            "iconic.jar",
            &[
                (
                    "fabric.mod.json",
                    br#"{"schemaVersion":1,"id":"iconic","name":"Iconic Mod","version":"1.2.0","icon":"assets/iconic/icon.png"}"#,
                ),
                ("assets/iconic/icon.png", png.as_slice()),
            ],
        );

        // Trigger a full scan via POST /api/instances/inst/mods/scan.
        let scan_resp = client
            .post(url("/api/instances/inst/mods/scan"))
            .header("Cookie", "auth_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({"mode": "full"}))
            .send()
            .await
            .unwrap();
        assert_eq!(scan_resp.status(), reqwest::StatusCode::ACCEPTED);
        let scan_task: serde_json::Value = scan_resp.json().await.unwrap();
        assert!(scan_task["scan_id"].as_str().unwrap().starts_with("scan-"));

        // Poll GET /api/instances/inst/mods/scan until running == false.
        let mut finished_scan_id = String::new();
        for _ in 0..50 {
            let status_resp = client
                .get(url("/api/instances/inst/mods/scan"))
                .header("Cookie", "auth_session=test")
                .send()
                .await
                .unwrap();
            assert_eq!(status_resp.status(), reqwest::StatusCode::OK);
            let status: serde_json::Value = status_resp.json().await.unwrap();
            if status["running"] == false && status["last"]["status"] == "ok" {
                finished_scan_id = status["last"]["run_id"].as_str().unwrap().to_string();
                assert_eq!(status["stale"], false);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(!finished_scan_id.is_empty(), "scan must complete");

        // Verify durable instance event + scan log exist.
        let events = app.events("inst", 20).await.unwrap();
        assert!(
            events.iter().any(|ev| ev.kind == "mod_scan" && ev.log_id.as_deref() == Some(finished_scan_id.as_str())),
            "scan must record a durable mod_scan event"
        );

        // Verify cached list includes iconic.jar with a local icon_url served by /api/mod-assets/:key.
        let list_resp = client
            .get(url("/api/instances/inst/mods"))
            .header("Cookie", "auth_session=test")
            .send()
            .await
            .unwrap();
        let list_body: serde_json::Value = list_resp.json().await.unwrap();
        assert_eq!(list_body["has_completed_scan"], true);
        assert_eq!(list_body["stale"], false);
        let iconic = list_body["mods"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["file"] == "iconic.jar")
            .unwrap();
        let icon_url = iconic["icon_url"].as_str().expect("embedded icon stored locally");
        assert!(icon_url.starts_with("/api/mod-assets/"));

        let asset_resp = client
            .get(url(icon_url))
            .header("Cookie", "auth_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(asset_resp.status(), reqwest::StatusCode::OK);
        assert_eq!(
            asset_resp.headers().get("content-type").unwrap().to_str().unwrap(),
            "image/png"
        );
        assert_eq!(asset_resp.bytes().await.unwrap().as_ref(), png.as_slice());

        // Single-mod refresh via POST /api/instances/inst/mods/iconic.jar/refresh.
        let refresh_resp = client
            .post(url("/api/instances/inst/mods/iconic.jar/refresh"))
            .header("Cookie", "auth_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .send()
            .await
            .unwrap();
        assert_eq!(refresh_resp.status(), reqwest::StatusCode::ACCEPTED);
        for _ in 0..50 {
            let status_resp = client
                .get(url("/api/instances/inst/mods/scan"))
                .header("Cookie", "auth_session=test")
                .send()
                .await
                .unwrap();
            let status: serde_json::Value = status_resp.json().await.unwrap();
            if status["running"] == false && status["last"]["mode"] == "refresh" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let events_after = app.events("inst", 20).await.unwrap();
        assert!(
            events_after.iter().any(|ev| ev.kind == "mod_refresh"),
            "single-mod refresh must record a durable mod_refresh event"
        );

        // Unassociated mod description returns 404 not_associated (never guesses).
        let desc_resp = client
            .get(url("/api/instances/inst/mods/iconic.jar/description?provider=modrinth"))
            .header("Cookie", "auth_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(desc_resp.status(), reqwest::StatusCode::NOT_FOUND);
        let desc_err: serde_json::Value = desc_resp.json().await.unwrap();
        assert_eq!(desc_err["error"], "not_associated");
    }
}
