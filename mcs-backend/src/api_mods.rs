//! Explicit instance mod information, diagnostics and audited file operations.
//! GET never initiates parsing or remote synchronisation. Metadata is stored
//! separately from diagnostics, and writes share the application lifecycle gate.
pub(crate) mod operations;
pub(crate) mod additions;
mod squaremap;
pub(crate) mod upgrades;
use crate::application::{AppError, Application};
use crate::auth::{self, Authenticator};
use crate::instance::InstanceState;
use crate::mod_enrichment::{EnrichmentConfig, EnrichmentError, EnrichmentService, Provider as EnrichProvider};
use crate::mod_scanner::{
    hash_file, icon_route, CachedFile, Enrichment,
    ModHashes as Hashes, ModScanner, PlatformAssociation, ScanError, ScanEvent,
    ScanJournal, ScanMode, ScanRequest, ScanTrigger, ScannerConfig,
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
use crate::installer::staging::CLIENT_ONLY_SIDECAR_SUFFIX as PLATFORM_SUFFIX;
/// Suffix appended after `.jar` for a user disable.
const USER_SUFFIX: &str = ".disabled";
/// The managed bridge companion jar; never modified, only reported.
pub(crate) const BRIDGE_COMPANION: &str = "mcs-bridge-companion.jar";
use crate::instance::paths::{MCS_META_DIR, MOD_STATE};
/// Upper bound for the state file we read back.
const MAX_STATE_BYTES: u64 = 1024 * 1024;
/// Bodies are tiny; keep them bounded.
const JSON_BODY_LIMIT: usize = 64 * 1024;

// ---------------------------------------------------------------------------
// Router & Scanner Journal
// ---------------------------------------------------------------------------

struct ModsState { app: Arc<Application> }

pub fn router(app: Arc<Application>, authenticator: Arc<dyn Authenticator>, origin: String) -> Router {
    routes(Arc::new(ModsState { app }), authenticator, origin)
}

fn routes(state: Arc<ModsState>, authenticator: Arc<dyn Authenticator>, origin: String) -> Router {
    let routes = Router::new()
        .merge(additions::routes())
        .merge(upgrades::routes())
        .merge(squaremap::routes(state.app.clone()))
        .route("/api/instances/:id/mods/impact/preview", post(operations::mutations::impact::preview))
        .route("/api/instances/:id/mods/impact/commit", post(operations::mutations::impact::commit))
        .route("/api/instances/:id/mods", get(operations::information))
        .route("/api/instances/:id/mod-assets/:key", get(operations::asset))
        .route("/api/instances/:id/mods/information", get(operations::information))
        .route("/api/instances/:id/mods/sync", get(operations::status).post(operations::sync))
        .route("/api/instances/:id/mods/disable-clients", post(operations::mutations::disable_clients))
        .route("/api/instances/:id/mods/disable-clients/preview", get(operations::mutations::preview))
        .route("/api/instances/:id/mods/diagnostics", get(operations::report).post(operations::diagnose))
        .route("/api/instances/:id/mods/operations/:operation/cancel", post(operations::cancel))
        .route("/api/instances/:id/mods/metadata", axum::routing::delete(operations::clear))
        .route(
            "/api/instances/:id/mods/scan",
            get(operations::retired).post(operations::retired),
        )
        .route(
            "/api/instances/:id/mods/:file",
            get(operations::one).delete(operations::mutations::delete),
        )
        .route("/api/instances/:id/mods/:file/disable", post(operations::mutations::disable))
        .route("/api/instances/:id/mods/:file/enable", post(operations::mutations::enable))
        .route("/api/instances/:id/mods/:file/refresh", post(operations::retired))
        .route(
            "/api/instances/:id/mods/:file/description",
            get(operations::description),
        )
        .route("/api/mod-assets/:key", get(operations::retired))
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
    metadata_assessment: crate::mod_platform::EffectiveMetadata,
    dependency_graphs: Vec<crate::platform_dependencies::Graph>,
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
    // A symlink such as /usr/bin/java is not its runtime home. Only a release
    // file beside the selected, canonical executable is evidence; arbitrary
    // quoted text in scripts or another JDK's release file is not.
    let java = java_path.canonicalize().ok()?;
    let release = java.parent()?.parent()?.join("release");
    let text = std::fs::read_to_string(release).ok()?;
    let version = text.lines().find_map(|line| line.strip_prefix(r#"JAVA_VERSION=""#))?.strip_suffix('"')?;
    crate::jvm::probe::parse_version_output(&format!("version \"{version}\""), &java).ok().map(|runtime| runtime.full_version)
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
    Ok(context_from_instance(app.get(id).await?))
}

// Write callers receive this snapshot from the lifecycle gate, never from a
// preceding GET whose ID could have been deleted and registered again.
fn context_from_instance(stored: crate::application::StoredInstance) -> ModsContext {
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
    ModsContext {
        id: meta.id.clone(),
        dir: meta.instance_dir.clone(),
        mc_version: meta.mc_version.clone(),
        loader: meta.loader,
        loader_version,
        java_version,
        state: meta.state,
        recovery_required: stored.recovery_required,
        has_pack_provenance,
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------


#[derive(Debug, Deserialize, Default)]
struct DescriptionQuery {
    #[serde(default)]
    provider: Option<String>,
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
        for hint in hints.lookup_all(&rec.hashes.sha1, &rec.hashes.sha512) {
            if !rec.enrichment.platforms.iter().any(|p| p.provider.eq_ignore_ascii_case(&hint.provider) && p.project_id == hint.project_id) {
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

struct BuiltEntries {
    entries: Vec<ModEntry>,
    counts: Counts,
}

#[derive(Clone)]
struct PlatformProvider { file: String, enabled: bool, version: Option<String>, project: String }
#[derive(Default)]
struct PlatformInventory {
    projects: HashMap<(String, String), Vec<PlatformProvider>>,
    versions: HashMap<(String, String), Vec<PlatformProvider>>,
    complete: HashMap<String, bool>,
}
fn platform_inventory(records: &[ModRecord]) -> PlatformInventory {
    let mut out = PlatformInventory::default();
    out.complete.insert("modrinth".into(), true); out.complete.insert("curseforge".into(), true);
    for record in records.iter().filter(|r| r.enabled_name != BRIDGE_COMPANION) {
        let mut found = std::collections::HashSet::new();
        for matched in &record.enrichment.file_metadata {
            if crate::mod_platform::verified_file_facts(matched, &record.hashes.sha1, &record.hashes.sha512, record.size).is_none() { continue }
            let provider = matched.provider.as_str().to_string(); found.insert(provider.clone());
            let item = PlatformProvider { file: record.file.clone(), project: matched.project_id.clone(), enabled: record.state.enabled(), version: matched.version_id.clone().or(matched.file_id.clone()) };
            out.projects.entry((provider.clone(), matched.project_id.clone())).or_default().push(item.clone());
            if let Some(version) = &item.version { out.versions.entry((provider, version.clone())).or_default().push(item); }
        }
        for provider in ["modrinth", "curseforge"] {
            // A nested Jar may provide the project even without a separate file.
            // Until its platform identity is proven, absence is not evidence.
            if !found.contains(provider) || !record.metadata.nested_jars.is_empty() || record.provided.iter().any(|p| p.depth >= 2) { out.complete.insert(provider.into(), false); }
        }
    }
    out
}
fn platform_dependencies(assessment: &crate::mod_platform::EffectiveMetadata, inventory: &PlatformInventory) -> Vec<DependencyEntry> {
    use crate::mod_platform::DependencyKind::*;
    assessment.platform.dependencies.iter().map(|dep| {
        let candidates = if let Some(version) = &dep.version_id { inventory.versions.get(&(dep.provider.clone(), version.clone())) }
            else { dep.project_id.as_ref().and_then(|id| inventory.projects.get(&(dep.provider.clone(), id.clone()))) };
        fn choose(items: Option<&Vec<PlatformProvider>>) -> Option<&PlatformProvider> { items.and_then(|items| items.iter().find(|p| p.enabled).or_else(|| items.first())) }
        let exact = choose(candidates);
        let project_candidates = dep.project_id.as_ref().and_then(|id| inventory.projects.get(&(dep.provider.clone(), id.clone())));
        let project = choose(project_candidates);
        let mut active = candidates.into_iter().chain(project_candidates).flatten().filter(|p| p.enabled).map(|p| &p.file);
        let ambiguous = dep.kind != Incompatible && active.next().is_some_and(|first| active.any(|file| file != first));
        let project_conflict = exact.is_some_and(|p| dep.project_id.as_ref().is_some_and(|id| *id != p.project));
        let wrong_version = dep.version_id.is_some() && exact.is_none() && project.is_some();
        let found = exact.or(project.filter(|_| wrong_version)).filter(|_| !ambiguous);
        let optional = matches!(dep.kind, Optional | Embedded | Tool | Include);
        let (status, status_label, satisfied) = if project_conflict || dep.kind == Unknown || assessment.dependency_source == "conflict" { ("unknown", "平台关系不确定", false) }
            else if ambiguous { ("ambiguous_provider", "多个文件提供此模组", false) }
            else if dep.kind == Incompatible {
                if !wrong_version && found.is_some_and(|p| p.enabled) { ("conflict", "平台声明不兼容", false) } else { ("no_problem", "未发现冲突提供者", true) }
            } else if wrong_version && !optional { ("version_mismatch", "平台要求的精确版本不匹配", false)
            } else if let Some(item) = found {
                if item.enabled { ("satisfied", "已匹配平台文件", true) } else if optional { ("no_problem", "可选提供者已禁用", false) } else { ("disabled", "平台依赖已禁用", false) }
            } else if optional { ("no_problem", if dep.kind == Embedded { "平台声明嵌入依赖" } else { "非必需平台关系" }, false) }
            else if assessment.platform.dependencies_complete && inventory.complete.get(&dep.provider) == Some(&true) { ("missing", "缺少平台声明的项目/版本", false) }
            else { ("unknown", "未找到已验证提供者（可能嵌入或信息不全）", false) };
        DependencyEntry { mod_id: format!("{}:{}{}", dep.provider, dep.project_id.as_deref().unwrap_or("version"), dep.version_id.as_ref().map(|id| format!("@{id}")).unwrap_or_default()),
            kind: if dep.kind == Incompatible { "breaks" } else if optional { "recommends" } else { "depends" }, satisfied, version_range: None,
            satisfied_by: found.filter(|p| p.enabled).map(|p| p.file.clone()), status, status_label,
            provider_file: found.map(|p| p.file.clone()), provider_version: found.and_then(|p| p.version.clone()), provider_enabled: found.map(|p| p.enabled) }
    }).collect()
}

/// Store membership once per group, rather than an O(n²) list of peers on every row.
fn duplicate_groups(records: &[ModRecord]) -> Vec<serde_json::Value> {
    let mut groups = BTreeMap::new();
    for record in records {
        let mut add = |kind, key: String| {
            groups.entry((kind, key)).or_insert_with(BTreeMap::new)
                .insert(record.file.as_str(), record.state.enabled());
        };
        if record.hashes.is_valid() { add("sha512", record.hashes.sha512.clone()); }
        for id in record.metadata.mod_id.iter().chain(record.provided.iter().map(|p| &p.id)) {
            add("mod_id", id.to_ascii_lowercase());
        }
    }
    groups.into_iter().filter(|(_, files)| files.len() > 1).map(|((kind, key), files)| {
        json!({"kind":kind, "key":key, "files":files.keys().collect::<Vec<_>>(),
            "enabled_count":files.values().filter(|enabled| **enabled).count()})
    }).collect()
}

fn build_entries(ctx: &ModsContext, records: &[ModRecord], state: &ModsStateFile) -> BuiltEntries {
    let platform_inventory = platform_inventory(records);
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

    let inventory: Vec<_> = records.iter().map(|record| crate::mod_platform::InventoryFile {
        file: &record.file, sha1: &record.hashes.sha1, sha512: &record.hashes.sha512, size: record.size,
        metadata: &record.metadata, provided: &record.provided, matches: record.enrichment.file_metadata.iter().collect(), enabled: record.state.enabled(),
    }).collect();
    let assessments = crate::mod_platform::assess_inventory(&inventory, &ctx.mc_version, ctx.loader, ctx.loader_version.as_deref());
    for (record, assessment) in records.iter().zip(assessments) {
        let enabled = record.state.enabled();
        let is_bridge = record.enabled_name == BRIDGE_COMPANION;

        let matches: Vec<_> = record.enrichment.file_metadata.iter().collect();
        // Legacy bool remains permissive for unknown; the explicit nullable
        // assessment distinguishes unknown from a proven compatible file.
        let compatible = assessment.compatible != Some(false);
        let incompatible_reason = assessment.incompatible_reason.clone();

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
                    "platform"
                } else {
                    "user"
                });
            let detail = record_state.and_then(|record| record.detail.clone());
            let at_ms = record_state.and_then(|record| record.at_ms);
            (non_empty_static(by), non_empty_static(reason), detail, at_ms)
        };
        let disabled_reason_label = disabled_reason.and_then(disabled_reason_label);

        let dependencies = if assessment.dependency_source == "jar_fallback" {
            let mut local = record.metadata.clone();
            if matches!(assessment.minecraft_source.as_str(), "platform" | "conflict") {
                local.depends.retain(|d| !d.mod_id.eq_ignore_ascii_case("minecraft"));
                local.recommends.retain(|d| !d.mod_id.eq_ignore_ascii_case("minecraft"));
                local.breaks.retain(|d| !d.mod_id.eq_ignore_ascii_case("minecraft"));
            }
            build_dependencies(&local, &providers, &versions)
        } else {
            let mut dependencies = platform_dependencies(&assessment, &platform_inventory);
            // Platform project relations do not describe the selected JVM or
            // loader runtime. Keep the descriptor's environment constraints.
            let mut environment = record.metadata.clone();
            let builtin = |dep: &modmeta::ModDependencyRef| matches!(dep.mod_id.to_ascii_lowercase().as_str(), "java" | "fabricloader" | "forge" | "neoforge")
                || (dep.mod_id.eq_ignore_ascii_case("minecraft") && !matches!(assessment.minecraft_source.as_str(), "platform" | "conflict"));
            environment.depends.retain(builtin);
            environment.recommends.retain(builtin);
            environment.breaks.retain(builtin);
            dependencies.extend(build_dependencies(&environment, &providers, &versions));
            dependencies
        };
        let dependency_graphs = matches.iter().filter(|m| Some(m.provider.as_str()) == assessment.platform.dependency_provider.as_deref()).filter(|m| crate::mod_platform::verified_file_facts(m, &record.hashes.sha1, &record.hashes.sha512, record.size).is_some()).filter_map(|m| m.dependency_graph.clone()).collect();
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
            environment: assessment.environment.map(environment_str),
            source,
            pack_project_id: None,
            pack_file_id: None,
            dependencies,
            mc_range: record.metadata.mc_range.clone(),
            loader_range: record.metadata.loader_range.clone(),
            compatible,
            incompatible_reason,
            metadata_assessment: assessment,
            dependency_graphs,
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
        "ambiguous_provider" => "多个文件提供此模组",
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
        "platform" => Some("平台禁用（历史原因未记录）"),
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
    let wanted_loader = match lower { "fabricloader" => Some(ModLoaderType::Fabric), "forge" => Some(ModLoaderType::Forge), "neoforge" => Some(ModLoaderType::NeoForge), _ => None };
    if wanted_loader.is_some_and(|loader| versions.loader != Some(loader)) { return Some(ResolvedDependency::plain("missing")); }
    if lower == "java" && versions.java_version.is_none() { return Some(ResolvedDependency::plain("unknown")); }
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

    let mut active = candidates.iter().filter(|p| p.enabled).map(|p| &p.file);
    if active.next().is_some_and(|first| active.any(|file| file != first)) {
        return ResolvedDependency::plain("ambiguous_provider");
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
    let path = dir.join(MCS_META_DIR).join(MOD_STATE);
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
    let mcs = dir.join(MCS_META_DIR);
    std::fs::create_dir_all(&mcs).map_err(|error| ModsError::Io(error.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&mcs, std::fs::Permissions::from_mode(0o700));
    }
    let path = mcs.join(MOD_STATE);
    let bytes = serde_json::to_vec_pretty(state).map_err(|error| ModsError::Io(error.to_string()))?;
    let tmp = mcs.join(format!("{MOD_STATE}.tmp.{}", std::process::id()));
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
    use crate::mod_scanner::{curseforge_fingerprint, murmur2_32};

    #[test]
    fn disabled_mod_intent_round_trips_at_existing_path() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(".mcs/mods-state.json");
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        std::fs::write(&path, br#"{"client.jar":{"by":"user","reason":"manual"}}"#).unwrap();
        let mut state = load_state(root.path());
        assert_eq!(state["client.jar"].reason, "manual");
        state.get_mut("client.jar").unwrap().reason = "updated".into();
        write_state(root.path(), &state).unwrap();
        let on_disk: ModsStateFile = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(on_disk["client.jar"].reason, "updated");
    }

    // Parser fixtures exercise the same cached-record conversion and pure
    // diagnostic projection as current operations. No legacy mutation path.
    struct ModsResponse { mods: Vec<ModEntry>, counts: Counts }

    fn build_response(ctx: &ModsContext) -> Result<ModsResponse, ModsError> {
        let mut cached = Vec::new();
        for entry in std::fs::read_dir(ctx.mods_dir()).map_err(|e| ModsError::Io(e.to_string()))? {
            let entry = entry.map_err(|e| ModsError::Io(e.to_string()))?;
            if !entry.file_type().unwrap().is_file() { continue; }
            let file = entry.file_name().to_string_lossy().into_owned();
            let Some((enabled_name, state)) = split_state(&file) else { continue; };
            if file.starts_with('.') { continue; }
            let path = entry.path();
            cached.push(CachedFile {
                file, enabled_name, enabled: state.enabled(), platform: state.platform(),
                size: entry.metadata().unwrap().len(), mtime_ns: 0, ctime_ns: None, inode: None,
                hashes: hash_file(&path).unwrap(),
                metadata: modmeta::read_mod_metadata_for_loader(&path, ctx.loader),
                provided: modmeta::read_mod_provided_ids_for_loader(&path, ctx.loader),
                enrichment: Enrichment::default(), is_bridge: false, missing_ms: None,
                first_seen_ms: 0, last_seen_ms: 0, parser_version: 0, last_generation: 0,
            });
        }
        let mut records = cached_to_records(ctx, cached, None);
        let hints = crate::installer::staging::read_mod_provider_hints(&ctx.dir);
        apply_hints_to_records(&mut records, hints.as_ref());
        let built = build_entries(ctx, &records, &load_state(&ctx.dir));
        Ok(ModsResponse { mods: built.entries, counts: built.counts })
    }

    fn get_entry(ctx: &ModsContext, file: &str) -> Result<ModEntry, ModsError> {
        build_response(ctx)?.mods.into_iter().find(|entry| entry.file == file).ok_or(ModsError::NotFound)
    }
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    #[test]
    fn platform_relations_use_verified_namespace_versions_and_never_guess_missing_jij() {
        use crate::{mod_platform::{ExactFileMetadata, PlatformDependency, DependencyKind}, mod_enrichment::{Provider, ProviderMatch}};
        let matched = ProviderMatch { provider: Provider::Modrinth, project_id: "root".into(), version_id: Some("root-v".into()), exact_file: Some(ExactFileMetadata { sha1: Some("a".repeat(40)), size: Some(100), dependencies: Some(vec![PlatformDependency { project_id: Some("dep-project".into()), version_id: Some("v1".into()), kind: DependencyKind::Required }]), ..Default::default() }), ..Default::default() };
        let assessment = crate::mod_platform::assess(&[&matched], &"a".repeat(40), "", 100, &ModMetadata::default(), "1.21.1", Some(ModLoaderType::NeoForge), None);
        let mut inventory = PlatformInventory::default();
        assert_eq!(platform_dependencies(&assessment, &inventory)[0].status, "unknown");
        let item = PlatformProvider { file: "dep.jar".into(), enabled: true, version: Some("v2".into()), project: "dep-project".into() };
        inventory.projects.insert(("modrinth".into(), "dep-project".into()), vec![item.clone()]);
        assert_eq!(platform_dependencies(&assessment, &inventory)[0].status, "version_mismatch");
        let mut exact = item; exact.version = Some("v1".into()); exact.enabled = false;
        inventory.versions.insert(("modrinth".into(), "v1".into()), vec![exact.clone()]);
        assert_eq!(platform_dependencies(&assessment, &inventory)[0].status, "disabled");
        exact.enabled = true; inventory.versions.insert(("modrinth".into(), "v1".into()), vec![exact]);
        let resolved = platform_dependencies(&assessment, &inventory);
        assert_eq!(resolved[0].status, "satisfied"); assert!(resolved[0].version_range.is_none());
        assert!(resolved[0].mod_id.starts_with("modrinth:"));
        inventory.projects.get_mut(&("modrinth".into(), "dep-project".into())).unwrap()[0].file = "other-version.jar".into();
        let resolved = platform_dependencies(&assessment, &inventory);
        assert_eq!(resolved[0].status, "ambiguous_provider");
        assert!(!resolved[0].satisfied && resolved[0].provider_file.is_none());
    }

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
        assert_eq!(sodium.disabled_reason, Some("platform"));
        assert_eq!(sodium.disabled_reason_label, Some("平台禁用（历史原因未记录）"));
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
            assert!(matches!(sanitize_file(bad), Err(ModsError::Invalid(_))), "should reject {bad:?}");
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
                resolve_mod_file(&ctx, "evil.jar").unwrap_err(),
                ModsError::Invalid(_)
            ));
        }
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

    pub(super) async fn http_fixture() -> (String, Arc<crate::application::Application>, Arc<dyn crate::application::ApplicationStore>, tempfile::TempDir) {
        use crate::application::{ApplicationConfig, ApplicationStore, SqliteStore, StoredInstance};
        use crate::installer::types::LaunchSpec;
        let temp = match std::env::var_os("MCS_MOD_CACHE_FIXTURE_ROOT") {
            Some(path) => tempfile::tempdir_in(path).unwrap(),
            None => tempfile::tempdir().unwrap(),
        };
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

    async fn seed_info(app: &Arc<Application>) {
        let ctx = load_context(app, "inst").await.unwrap();
        let cache = app.mod_operations().native.cache(&ctx, true).await.unwrap().unwrap();
        cache.scanner.scan_now(ScanRequest { loader: ctx.loader, instance_id: ctx.id.clone(), mods_dir: ctx.mods_dir(), instance_dir: ctx.dir, mode: ScanMode::Sync, trigger: ScanTrigger::Manual }).await.unwrap();
    }

    #[tokio::test]
    async fn duplicate_files_list_separately_and_diagnose_active_providers() {
        let (base, app, _store, _temp) = http_fixture().await;
        operations::mutations::impact::install_test_transport(&app).await;
        let ctx = load_context(&app, "inst").await.unwrap();
        let dir = ctx.mods_dir();
        std::fs::copy(dir.join("plain.jar"), dir.join("copy.jar")).unwrap();
        write_jar(&dir, "old.jar.disabled", &[("fabric.mod.json", &fabric("plain", "0.2", ""))]);
        write_jar(&dir, "consumer.jar", &[("fabric.mod.json", &fabric("consumer", "1", r#", "depends":{"plain":"*"}"#))]);
        app.request_mod_operation("inst", crate::mod_operations::Kind::Diagnose, "test").await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), app.mod_operations().tasks.wait_idle()).await.unwrap();
        let info: serde_json::Value = reqwest::Client::new().get(format!("{base}/api/instances/inst/mods/information"))
            .header("Cookie", "mcs_session=test").send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        let rows = info["mods"].as_array().unwrap();
        assert_eq!(rows.iter().filter(|r| r["mod_id"] == "plain").count(), 3);
        let groups = info["diagnostic"]["duplicate_groups"].as_array().unwrap();
        assert!(groups.iter().any(|g| g["kind"] == "sha512" && g["files"] == json!(["copy.jar", "plain.jar"])));
        assert!(groups.iter().any(|g| g["kind"] == "mod_id" && g["key"] == "plain" && g["enabled_count"] == 2 && g["files"] == json!(["copy.jar", "old.jar.disabled", "plain.jar"])));
        let consumer = rows.iter().find(|r| r["file"] == "consumer.jar").unwrap();
        assert!(consumer["dependencies"].as_array().unwrap().iter().any(|d| d["mod_id"] == "plain" && d["status"] == "ambiguous_provider" && d["satisfied"] == false));
    }

    #[tokio::test]
    async fn explicit_diagnosis_syncs_first_and_keeps_information_separate() {
        let (base, app, _store, _temp) = http_fixture().await;
        let ctx = load_context(&app, "inst").await.unwrap();
        // Only disposable fixture files, never a registered production instance.
        for item in std::fs::read_dir(ctx.mods_dir()).unwrap() { std::fs::remove_file(item.unwrap().path()).unwrap(); }
        let ops = app.mod_operations();
        assert!(ops.native.records(&ctx).await.unwrap().is_empty());
        assert!(!ctx.dir.join(".mcs/mod-metadata").exists(), "a GET must not manufacture metadata");
        let requested = app.request_mod_operation("inst", crate::mod_operations::Kind::Diagnose, "test").await.unwrap();
        assert!(requested.depends_on.is_some());
        tokio::time::timeout(std::time::Duration::from_secs(10), ops.tasks.wait_idle()).await.unwrap();
        let sync = ops.tasks.current("inst", crate::mod_operations::Kind::Sync).unwrap();
        let diagnosis = ops.tasks.current("inst", crate::mod_operations::Kind::Diagnose).unwrap();
        assert_eq!(sync.status, crate::mod_operations::Status::Succeeded, "{sync:?}");
        assert_eq!(diagnosis.status, crate::mod_operations::Status::Succeeded, "{diagnosis:?}");
        assert!(!app.syncing_mod_info("inst"));
        let events = app.events("inst", 100).await.unwrap();
        assert_eq!(events.iter().filter(|event| event.kind == "mod_sync").count(), 1);
        assert_eq!(events.iter().filter(|event| event.kind == "mod_diagnose").count(), 1);
        assert!(events.iter().filter(|event| event.kind.starts_with("mod_")).all(|event| event.details["log_kind"] == "scan"));
        assert!(ctx.dir.join(".mcs/mod-metadata/index.sqlite3").exists());
        assert!(ctx.dir.join(".mcs/mod-diagnostics/latest.json").exists());
        let report = ops.native.diagnostic(&ctx).await.unwrap().unwrap();
        assert_eq!(report["candidates"], json!([]));
        assert_eq!(report["counts"]["total"], 0);
        let response = reqwest::Client::new().delete(format!("{base}/api/instances/inst/mods/metadata"))
            .header("Cookie", "mcs_session=test").header("Origin", "http://localhost:3000").header("X-MCS-Request", "1").send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK, "{}", response.text().await.unwrap());
        assert!(!ctx.dir.join(".mcs/mod-metadata").exists());
        assert!(!ctx.dir.join(".mcs/mod-diagnostics").exists());
        assert!(ctx.dir.join(".mcs/scan-logs").exists());
        assert!(ctx.mods_dir().exists());
        assert_eq!(app.events("inst", 100).await.unwrap().iter().filter(|event| event.kind == "mod_metadata_clear").count(), 1);
    }

    #[tokio::test]
    async fn http_layer_returns_honest_status_codes() {
        let _fixture_guard = operations::mutations::impact::lock_impact_http_fixture().await;
        let (base, app, store, _temp) = http_fixture().await;
        operations::mutations::impact::install_test_transport(&app).await;
        seed_info(&app).await;
        let client = reqwest::Client::new();
        let url = |path: &str| format!("{base}{path}");

        // GET list is read-only: no CSRF headers required.
        let list = client
            .get(url("/api/instances/inst/mods"))
            .header("Cookie", "mcs_session=test")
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
        assert_eq!(platform["disabled_reason"], "platform");
        assert!(platform["hashes"]["sha1"].as_str().unwrap().len() == 40);

        // Enabling a platform-disabled mod without force is a 409.
        let blocked = client
            .post(url("/api/instances/inst/mods/client.jar.client-only-disabled/enable"))
            .header("Cookie", "mcs_session=test")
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
            .header("Cookie", "mcs_session=test")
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
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .send()
            .await
            .unwrap();
        assert_eq!(bridge_delete.status(), reqwest::StatusCode::CONFLICT);
        let body: serde_json::Value = bridge_delete.json().await.unwrap();
        assert_eq!(body["error"], "bridge_protected");
        assert!(body["message"].as_str().unwrap().contains("禁止"));

        // Unconfirmed delete without confirmation body is refused with 409.
        let unconfirmed = client
            .delete(url("/api/instances/inst/mods/plain.jar"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .send()
            .await
            .unwrap();
        assert_eq!(unconfirmed.status(), reqwest::StatusCode::CONFLICT);
        let unconfirmed_body: serde_json::Value = unconfirmed.json().await.unwrap();
        assert_eq!(unconfirmed_body["error"], "state_conflict");
        assert!(unconfirmed_body["message"].as_str().unwrap().contains("请先预览依赖影响并确认"));

        // Running preview -> diagnose -> confirmed delete flow.
        let preview_del = client
            .post(url("/api/instances/inst/mods/impact/preview"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({"action": "delete", "file": "plain.jar"}))
            .send()
            .await
            .unwrap();
        if preview_del.status() == reqwest::StatusCode::ACCEPTED {
            tokio::time::timeout(std::time::Duration::from_secs(10), app.mod_operations().tasks.wait_idle()).await.unwrap();
        }
        let preview_ready = client
            .post(url("/api/instances/inst/mods/impact/preview"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({"action": "delete", "file": "plain.jar"}))
            .send()
            .await
            .unwrap();
        assert_eq!(preview_ready.status(), reqwest::StatusCode::OK, "delete preview: {}", preview_ready.text().await.unwrap());
        let plan: serde_json::Value = preview_ready.json().await.unwrap();
        let token = plan["confirmation_token"].as_str().unwrap();

        // Calling legacy delete with confirmation body forwards to impact commit.
        let deleted = client
            .delete(url("/api/instances/inst/mods/plain.jar"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({
                "action": "delete",
                "file": "plain.jar",
                "confirmation_token": token,
                "acknowledge_risks": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(deleted.status(), reqwest::StatusCode::OK, "delete commit: {}; busy={}; diagnose={:?}", deleted.text().await.unwrap(), app.mod_operations().tasks.busy("inst"), app.mod_operations().tasks.current("inst", crate::mod_operations::Kind::Diagnose));
        let deleted_body: serde_json::Value = deleted.json().await.unwrap();
        assert!(deleted_body["changed"].as_array().unwrap().contains(&serde_json::json!("plain.jar")));
        let log_id = deleted_body["log_id"].as_str().unwrap();
        assert!(log_id.starts_with("moddel-"));
        let event = app.events("inst", 100).await.unwrap().into_iter().find(|event| event.kind == "mod_impact_delete").unwrap();
        assert_eq!(event.log_id.as_deref(), Some(log_id));

        // Detail view for a missing file is 404.
        let missing = client
            .get(url("/api/instances/inst/mods/nope.jar"))
            .header("Cookie", "mcs_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);

        // While the instance is running, every write is a 409 (no queuing).
        let mut running = store.get_instance("inst").await.unwrap();
        running.metadata.state = InstanceState::Running;
        running.metadata.pid = Some(4242);
        store.save_instance(running).await.unwrap();

        // 1. Unconfirmed disable is rejected with 409
        let unconfirmed_dis = client
            .post(url("/api/instances/inst/mods/client.jar/disable"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .send()
            .await
            .unwrap();
        assert_eq!(unconfirmed_dis.status(), reqwest::StatusCode::CONFLICT);

        // Preview client.jar for disable
        let preview_dis = client
            .post(url("/api/instances/inst/mods/impact/preview"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({"action": "disable", "file": "client.jar"}))
            .send()
            .await
            .unwrap();
        if preview_dis.status() == reqwest::StatusCode::ACCEPTED {
            tokio::time::timeout(std::time::Duration::from_secs(10), app.mod_operations().tasks.wait_idle()).await.unwrap();
        }
        let preview_dis_ready = client
            .post(url("/api/instances/inst/mods/impact/preview"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({"action": "disable", "file": "client.jar"}))
            .send()
            .await
            .unwrap();
        assert_eq!(preview_dis_ready.status(), reqwest::StatusCode::OK, "disable preview: {}", preview_dis_ready.text().await.unwrap());
        let plan_dis: serde_json::Value = preview_dis_ready.json().await.unwrap();
        let dis_token = plan_dis["confirmation_token"].as_str().unwrap();

        // 2. Confirmed disable while running is rejected by lifecycle gate
        let refused = client
            .post(url("/api/instances/inst/mods/client.jar/disable"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({
                "action": "disable",
                "file": "client.jar",
                "confirmation_token": dis_token,
                "acknowledge_risks": true
            }))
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

        let preview_cr = client
            .post(url("/api/instances/inst/mods/impact/preview"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({"action": "disable", "file": "client.jar"}))
            .send()
            .await
            .unwrap();
        if preview_cr.status() == reqwest::StatusCode::ACCEPTED {
            tokio::time::timeout(std::time::Duration::from_secs(10), app.mod_operations().tasks.wait_idle()).await.unwrap();
        }
        let preview_cr_ready = client
            .post(url("/api/instances/inst/mods/impact/preview"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({"action": "disable", "file": "client.jar"}))
            .send()
            .await
            .unwrap();
        assert_eq!(preview_cr_ready.status(), reqwest::StatusCode::OK, "crashed preview: {}", preview_cr_ready.text().await.unwrap());
        let plan_cr: serde_json::Value = preview_cr_ready.json().await.unwrap();
        let cr_token = plan_cr["confirmation_token"].as_str().unwrap();

        let accepted = client
            .post(url("/api/instances/inst/mods/client.jar/disable"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({
                "action": "disable",
                "file": "client.jar",
                "confirmation_token": cr_token,
                "acknowledge_risks": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(accepted.status(), reqwest::StatusCode::OK, "crashed commit: {}", accepted.text().await.unwrap());

        // A crashed instance whose old process may still exist is refused with
        // an honest Chinese message telling the operator to recover first.
        let mut unknown = store.get_instance("inst").await.unwrap();
        unknown.recovery_required = true;
        store.save_instance(unknown).await.unwrap();
        let refused = client
            .delete(url("/api/instances/inst/mods/client.jar.disabled"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({
                "action": "delete",
                "file": "client.jar.disabled",
                "confirmation_token": "dummy_token",
                "acknowledge_risks": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), reqwest::StatusCode::CONFLICT);
        let body: serde_json::Value = refused.json().await.unwrap();
        assert_eq!(body["error"], "state_conflict");
        assert!(body["message"].as_str().unwrap().contains("恢复"));
    }

    #[tokio::test]
    async fn http_impact_enforces_tokens_risk_ack_and_stale_hash() {
        let _fixture_guard = operations::mutations::impact::lock_impact_http_fixture().await;
        let (base, app, _store, _temp) = http_fixture().await;
        operations::mutations::impact::install_test_transport(&app).await;
        seed_info(&app).await;
        let ctx = load_context(&app, "inst").await.unwrap();
        let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(10)).build().unwrap();
        let url = |path: &str| format!("{base}{path}");

        // Add a dependent mod so we can test residual risks and acknowledge_risks
        write_jar(
            &ctx.mods_dir(),
            "dep_mod.jar",
            &[("fabric.mod.json", fabric("dep_mod", "1.0.0", r#", "depends": {"plain": "*"}"#).as_slice())],
        );

        // Diagnose so that the instance report includes dep_mod.jar
        app.request_mod_operation("inst", crate::mod_operations::Kind::Diagnose, "test").await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), app.mod_operations().tasks.wait_idle()).await.unwrap();
        let diagnosis = app.mod_operations().tasks.current("inst", crate::mod_operations::Kind::Diagnose).unwrap();
        assert_eq!(diagnosis.status, crate::mod_operations::Status::Succeeded, "{diagnosis:?}");

        // 1. Commit without token -> 409 Conflict, files unchanged
        let no_token_resp = client
            .post(url("/api/instances/inst/mods/impact/commit"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({
                "action": "disable",
                "file": "plain.jar",
                "confirmation_token": "",
                "acknowledge_risks": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(no_token_resp.status(), reqwest::StatusCode::CONFLICT);
        assert!(ctx.mods_dir().join("plain.jar").exists());
        assert!(!ctx.mods_dir().join("plain.jar.disabled").exists());

        // 2. Preview plain.jar with dep_mod.jar unselected (cascade_files: [])
        let preview_resp = client
            .post(url("/api/instances/inst/mods/impact/preview"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({
                "action": "disable",
                "file": "plain.jar",
                "cascade_files": []
            }))
            .send().await.unwrap();
        assert_eq!(preview_resp.status(), reqwest::StatusCode::OK, "impact preview: {}", preview_resp.text().await.unwrap());
        let plan: serde_json::Value = preview_resp.json().await.unwrap();
        assert!(plan["requires_ack"] == true);
        assert!(!plan["residual_risks"].as_array().unwrap().is_empty());
        let token = plan["confirmation_token"].as_str().unwrap();

        // Commit without acknowledging risks -> 409 Conflict, files unchanged
        let unack_resp = client
            .post(url("/api/instances/inst/mods/impact/commit"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({
                "action": "disable",
                "file": "plain.jar",
                "cascade_files": [],
                "confirmation_token": token,
                "acknowledge_risks": false
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(unack_resp.status(), reqwest::StatusCode::CONFLICT);
        let unack_err: serde_json::Value = unack_resp.json().await.unwrap();
        assert!(unack_err["message"].as_str().unwrap().contains("确认风险"), "unack commit: {unack_err}; busy={}; sync={:?}; diagnose={:?}", app.mod_operations().tasks.busy("inst"), app.mod_operations().tasks.current("inst", crate::mod_operations::Kind::Sync), app.mod_operations().tasks.current("inst", crate::mod_operations::Kind::Diagnose));
        assert!(ctx.mods_dir().join("plain.jar").exists());
        assert!(!ctx.mods_dir().join("plain.jar.disabled").exists());

        // 3. Stale hash: modify file on disk before committing
        let path = ctx.mods_dir().join("plain.jar");
        let orig_plain = std::fs::read(&path).unwrap();
        let before = std::fs::metadata(&path).unwrap();
        let mut tampered = orig_plain.clone();
        *tampered.last_mut().unwrap() ^= 1;
        std::fs::write(&path, tampered).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(before.modified().unwrap())).unwrap();
        let after = std::fs::metadata(&path).unwrap();
        assert_eq!(after.len(), before.len());
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());

        let stale_commit = client
            .post(url("/api/instances/inst/mods/impact/commit"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({
                "action": "disable",
                "file": "plain.jar",
                "cascade_files": [],
                "confirmation_token": token,
                "acknowledge_risks": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(stale_commit.status(), reqwest::StatusCode::CONFLICT);
        let stale_err: serde_json::Value = stale_commit.json().await.unwrap();
        assert!(stale_err["message"].as_str().unwrap().contains("校验失败"), "{stale_err}");
        // plain.jar must not be disabled
        assert!(ctx.mods_dir().join("plain.jar").exists());
        assert!(!ctx.mods_dir().join("plain.jar.disabled").exists());

        // Restore file, now commit with acknowledged risks succeeds!
        std::fs::write(ctx.mods_dir().join("plain.jar"), orig_plain).unwrap();
        let ok_commit = client
            .post(url("/api/instances/inst/mods/impact/commit"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({
                "action": "disable",
                "file": "plain.jar",
                "cascade_files": [],
                "confirmation_token": token,
                "acknowledge_risks": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(ok_commit.status(), reqwest::StatusCode::OK, "impact commit: {}", ok_commit.text().await.unwrap());
        assert!(!ctx.mods_dir().join("plain.jar").exists());
        assert!(ctx.mods_dir().join("plain.jar.disabled").exists());
        // dep_mod.jar was not selected, so it remains enabled
        assert!(ctx.mods_dir().join("dep_mod.jar").exists());
    }

    #[tokio::test]
    async fn explicit_information_replaces_scan_refresh_and_cold_get_stays_read_only() {
        let (base, app, _store, _temp) = http_fixture().await;
        let ctx = load_context(&app, "inst").await.unwrap();
        let client = reqwest::Client::new();
        let body: serde_json::Value = client.get(format!("{base}/api/instances/inst/mods")).header("Cookie", "mcs_session=test").send().await.unwrap().json().await.unwrap();
        assert_eq!(body["mods"], json!([]));
        assert_eq!(body["counts"]["pending"], 3);
        assert!(!ctx.dir.join(".mcs/mod-metadata").exists());
        assert!(app.events("inst", 100).await.unwrap().is_empty());
        let old = client.post(format!("{base}/api/instances/inst/mods/scan")).header("Cookie", "mcs_session=test").header("Origin", "http://localhost:3000").header("X-MCS-Request", "1").json(&json!({"mode":"full"})).send().await.unwrap();
        assert_eq!(old.status(), reqwest::StatusCode::GONE);
        seed_info(&app).await;
        let body: serde_json::Value = client.get(format!("{base}/api/instances/inst/mods")).header("Cookie", "mcs_session=test").send().await.unwrap().json().await.unwrap();
        assert_eq!(body["mods"].as_array().unwrap().len(), 3);
        assert!(body["diagnostic"].is_null());
        assert!(body["mods"].as_array().unwrap().iter().all(|row| row["diagnosis"].is_null()));
        let desc = client.get(format!("{base}/api/instances/inst/mods/plain.jar/description?provider=modrinth")).header("Cookie", "mcs_session=test").send().await.unwrap();
        assert_eq!(desc.status(), reqwest::StatusCode::NOT_FOUND);
    }
}
