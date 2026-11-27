use super::*;

// ---------------------------------------------------------------------------
// Public value types
// ---------------------------------------------------------------------------

/// An exact-hash verified association, never inferred from names or paths.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformAssociation {
    pub provider: String,
    pub project_id: String,
    pub file_id: Option<String>,
    pub version_id: Option<String>,
    pub url: Option<String>,
}

/// Both verified identities plus a preferred display provider.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Enrichment {
    pub platforms: Vec<PlatformAssociation>,
    /// Display/catalog only. Not an installed release or a dependency source.
    pub catalog_projects: Vec<crate::mod_enrichment::CatalogProject>,
    pub catalog_retry: bool,
    /// Preserve each provider's file/version facts independently of display preference.
    pub file_metadata: Vec<crate::mod_enrichment::ProviderMatch>,
    pub preferred_provider: Option<String>,
    pub provider: Option<String>,
    pub provider_mod_id: Option<String>,
    pub provider_file_id: Option<String>,
    pub provider_url: Option<String>,
    pub title: Option<String>,
    pub author: Option<String>,
    pub summary: Option<String>,
    pub downloads: Option<u64>,
    pub categories: Vec<String>,
    pub updated_ms: Option<u64>,
    pub checked_ms: Option<u64>,
    /// Effective remote-provider policy for this attempt, not match verification.
    /// None on legacy snapshots forces a policy-aware adapter to revisit the row.
    pub provider_policy: Option<u8>,
    /// Content-addressed local icon key; served by `GET /api/mod-assets/:key`.
    pub icon_asset_key: Option<String>,
    /// Honest reason a lookup failed (kept empty on success and while pending).
    pub fetch_error: Option<String>,
}

impl Enrichment {
    /// Whether a provider lookup already produced durable information (or an
    /// honest failure). While false the hash is still a candidate for enrichment.
    pub fn settled(&self) -> bool {
        self.provider.is_some()
            || self.title.is_some()
            || self.fetch_error.is_some()
            || self.icon_asset_key.is_some()
    }
}

/// The local asset route path for an icon key.
pub fn icon_route(key: &str) -> String {
    format!("{ASSET_ROUTE_PREFIX}{key}")
}

/// One enrichment request. The enrichment agent maps this onto
/// `mod_enrichment::enrich_file(hashes, preferred hint, force)`.
#[derive(Debug, Clone)]
pub struct EnrichmentInput {
    pub file: String,
    pub sha1: String,
    pub sha512: String,
    pub murmur2: u32,
    /// A display-name hint (metadata name, then jar stem).
    pub preferred_name: Option<String>,
    pub mod_id_hint: Option<String>,
    pub catalog_evidence: crate::mod_enrichment::CatalogEvidence,
    pub version_hint: Option<String>,
    /// The installer's recorded platform provenance for this exact content hash
    /// (only ever set from an exact-hash hint, never guessed).
    pub platform_hint: Option<crate::mod_enrichment::PlatformHint>,
    pub force: bool,
}

/// An icon returned by enrichment, already downloaded.
#[derive(Debug, Clone)]
pub struct AssetInput {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub source_url: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct EnrichmentOutput {
    pub enrichment: Enrichment,
    pub icon: Option<AssetInput>,
}

/// The cancellable network enrichment boundary. Implementations must not write
/// operation journals here: progress/log IO is owned and drained by ScanJournal
/// on the coordinator, outside the cancellable network future. A no-op default
/// keeps the scanner fully functional (and network-free) on its own.
#[async_trait]
pub trait ModEnrichment: Send + Sync {
    /// Independent files in flight; each file may query both platforms at once.
    fn file_concurrency(&self) -> usize { 4 }
    /// None preserves legacy/custom adapters' cache behavior.
    fn provider_policy(&self) -> Option<u8> { None }
    fn policy_changed(&self, enrichment: &Enrichment) -> bool {
        self.provider_policy().is_some_and(|policy| enrichment.provider_policy != Some(policy))
    }
    async fn enrich_release_labels(&self, _cache: crate::mod_enrichment::ReleaseCache) -> crate::mod_enrichment::ReleaseCache { Default::default() }
    /// One bounded, non-recursive display pass per explicit Sync (not per file).
    async fn enrich_dependency_names(&self, _projects: Vec<crate::mod_enrichment::ProjectName>) -> Result<Vec<crate::mod_enrichment::ProjectName>, String> { Ok(Vec::new()) }
    async fn enrich_file(&self, input: EnrichmentInput) -> Result<EnrichmentOutput, String>;
    async fn enrich_files(
        &self,
        inputs: Vec<EnrichmentInput>,
    ) -> Vec<Result<EnrichmentOutput, String>> {
        let mut out = Vec::with_capacity(inputs.len());
        for input in inputs {
            out.push(self.enrich_file(input).await);
        }
        out
    }
}

/// Default enrichment: never invents data and never touches the network.
pub struct NoEnrichment;

#[async_trait]
impl ModEnrichment for NoEnrichment {
    async fn enrich_file(&self, _input: EnrichmentInput) -> Result<EnrichmentOutput, String> {
        Ok(EnrichmentOutput::default())
    }
}

/// The scanner's observation boundary: durable events plus the per-scan log.
///
/// The production adapter (owned by `api_mods`) forwards to
/// `Application::record_mod_event` and the scan-log helpers; errors are
/// propagated so a scan can never be reported successful when its audit trail
/// was not written. A default sink logs through `tracing` only (tests, and a
/// degraded build with no `Application`).
#[async_trait]
pub trait ScanJournal: Send + Sync {
    fn cancelled(&self) -> bool { false }
    fn publication(&self) -> Result<Box<dyn Send>, String> { Ok(Box::new(())) }
    async fn record(&self, event: ScanEvent) -> Result<(), String>;
    /// A bounded per-file observation, independent of legacy scan summaries.
    async fn progress(&self, _instance_id: &str, _file: &str, _phase: &str) -> Result<(), String> { Ok(()) }
    /// Completion observation is awaited outside cancellable network workers.
    async fn enriched(&self, instance_id: &str, file: &str, _error: Option<&str>) -> Result<(), String> {
        self.progress(instance_id, file, "enriching").await
    }
    async fn begin_log(&self, instance_id: &str, scan_id: &str, header: &str)
        -> Result<(), String>;
    async fn append_log(&self, instance_id: &str, scan_id: &str, lines: &[String])
        -> Result<(), String>;
    async fn finish_log(&self, instance_id: &str, scan_id: &str, lines: &[String])
        -> Result<(), String>;
}

/// Default journal: structured `tracing`, no durable row and no log file.
pub struct TracingJournal;

#[async_trait]
impl ScanJournal for TracingJournal {
    async fn record(&self, event: ScanEvent) -> Result<(), String> {
        tracing::info!(
            instance = %event.instance_id,
            kind = %event.kind,
            log_id = event.log_id.as_deref().unwrap_or("-"),
            "{}",
            event.message
        );
        Ok(())
    }

    async fn begin_log(&self, _instance_id: &str, _scan_id: &str, _header: &str) -> Result<(), String> {
        Ok(())
    }

    async fn append_log(
        &self,
        instance_id: &str,
        scan_id: &str,
        lines: &[String],
    ) -> Result<(), String> {
        tracing::debug!(instance = instance_id, scan_id = scan_id, lines = lines.len(), "mods scan log");
        Ok(())
    }

    async fn finish_log(
        &self,
        instance_id: &str,
        scan_id: &str,
        lines: &[String],
    ) -> Result<(), String> {
        tracing::debug!(instance = instance_id, scan_id = scan_id, lines = lines.len(), "mods scan log finished");
        Ok(())
    }
}

/// One recorded scan event, forwarded to the durable `InstanceEvent` timeline.
#[derive(Debug, Clone, Serialize)]
pub struct ScanEvent {
    pub instance_id: String,
    pub kind: String,
    pub message: String,
    pub log_id: Option<String>,
    pub details: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanMode {
    /// Verify every actual hash, reusing metadata only for unchanged content.
    Sync,
    Full,
    Incremental,
}

impl ScanMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ScanMode::Sync => "sync",
            ScanMode::Full => "full",
            ScanMode::Incremental => "incremental",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanTrigger {
    Manual,
    ColdStart,
    Write,
    Install,
    Refresh,
}

impl ScanTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            ScanTrigger::Manual => "manual",
            ScanTrigger::ColdStart => "cold_start",
            ScanTrigger::Write => "write",
            ScanTrigger::Install => "install",
            ScanTrigger::Refresh => "refresh",
        }
    }
}

/// Everything one scan needs. The caller (api layer) resolves the paths and the
/// registered loader versions so the scanner never re-reads instance metadata.
#[derive(Debug, Clone)]
pub struct ScanRequest {
    pub loader: Option<crate::modpack::ModLoaderType>,
    pub instance_id: String,
    pub mods_dir: PathBuf,
    pub instance_dir: PathBuf,
    pub mode: ScanMode,
    pub trigger: ScanTrigger,
}

#[derive(Debug, Clone)]
pub struct RefreshRequest {
    pub loader: Option<crate::modpack::ModLoaderType>,
    pub instance_id: String,
    pub mods_dir: PathBuf,
    pub instance_dir: PathBuf,
    pub file: String,
}

/// A live (in-memory) scan/refresh task.
#[derive(Debug, Clone, Serialize)]
pub struct TaskInfo {
    pub task_id: String,
    pub scan_id: String,
    pub instance_id: String,
    pub mode: String,
    pub trigger: String,
    pub started_ms: u64,
    pub log_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScanCounts {
    pub total: usize,
    pub unchanged: usize,
    pub hash_same: usize,
    pub moved: usize,
    pub new: usize,
    pub changed: usize,
    pub parsed: usize,
    pub parse_errors: usize,
    pub enriched: usize,
    pub assets: usize,
    pub unstable: usize,
    pub missing: usize,
    pub hashed: usize,
}

/// One cached file row, as served to the API without touching the jar.
#[derive(Debug, Clone, Serialize)]
pub struct CachedFile {
    pub file: String,
    pub enabled_name: String,
    pub enabled: bool,
    pub platform: bool,
    pub size: u64,
    pub mtime_ns: i64,
    pub ctime_ns: Option<i64>,
    pub inode: Option<u64>,
    pub hashes: ModHashes,
    pub metadata: ModMetadata,
    pub provided: Vec<ProvidedId>,
    pub enrichment: Enrichment,
    pub is_bridge: bool,
    pub missing_ms: Option<u64>,
    pub first_seen_ms: u64,
    pub last_seen_ms: u64,
    #[serde(skip)]
    pub parser_version: i64,
    #[serde(skip)]
    pub last_generation: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanRunView {
    pub run_id: String,
    pub mode: String,
    pub trigger: String,
    pub status: String,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
    pub counts: ScanCounts,
    pub error: Option<String>,
    pub log_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanStatusView {
    pub running: bool,
    pub task_id: Option<String>,
    pub scan_id: Option<String>,
    pub last: Option<ScanRunView>,
    pub stale: bool,
    pub stale_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanSummary {
    pub run_id: String,
    pub instance_id: String,
    pub mode: String,
    pub trigger: String,
    pub status: String,
    pub started_ms: u64,
    pub finished_ms: u64,
    pub counts: ScanCounts,
    pub log_id: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct StaleReport {
    pub stale: bool,
    pub reason: Option<String>,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    #[error("扫描缓存存储不可用: {0}")]
    Db(String),
    #[error("文件系统错误: {0}")]
    Io(String),
    #[error("无法枚举 mods 目录: {0}")]
    Enumerate(String),
    #[error("模组文件不存在")]
    NotFound,
    #[error("扫描服务不可用")]
    Unavailable,
    #[error("{0}")]
    Invalid(String),
}

impl From<rusqlite::Error> for ScanError {
    fn from(error: rusqlite::Error) -> Self {
        ScanError::Db(error.to_string())
    }
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ScannerConfig {
    pub db_path: PathBuf,
    pub asset_root: PathBuf,
    pub parse_concurrency: usize,
    pub global_concurrency: usize,
    pub enrich_enabled: bool,
    pub asset_max_bytes: u64,
}

impl ScannerConfig {
    /// Derive every path from the configured application database path, so the
    /// scanner always lives inside the production service data (never the build
    /// tree) and shares the same trust boundary as the rest of the state.
    pub fn from_database_path(database_path: &Path) -> Self {
        let state_root = database_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let data_root = state_root
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| state_root.clone());
        let db_path = state_root.join("mods-scanner.sqlite3");
        let asset_root = data_root.join("mod-assets");
        Self {
            db_path,
            asset_root,
            parse_concurrency: env_usize("MCS_MODS_SCAN_CONCURRENCY", DEFAULT_PARSE_CONCURRENCY)
                .clamp(1, 32),
            global_concurrency: env_usize("MCS_MODS_SCAN_GLOBAL_CONCURRENCY", DEFAULT_GLOBAL_CONCURRENCY)
                .clamp(1, 16),
            enrich_enabled: env_bool("MCS_MODS_ENRICH", true),
            asset_max_bytes: env_u64("MCS_MODS_ASSET_MAX_KB", DEFAULT_ASSET_MAX_KB)
                .saturating_mul(1024),
        }
    }
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(default)
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(default)
}

fn env_bool(name: &str, default: bool) -> bool {
    match std::env::var(name) {
        Ok(value) => matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        Err(_) => default,
    }
}

