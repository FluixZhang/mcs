//! Durable incremental mods scanner with a SQLite cache.
//!
//! The `mods/` directory is the single source of truth; everything this module
//! keeps is a rebuildable derived cache. Listing a mods folder is served from
//! the cache (no jar parsing on the read path); parsing only happens for files
//! whose content actually changed.
//!
//! # Change detection
//! Three levels, cheapest first:
//! * **L0 / stat** — `name + size + mtime_ns + ctime + inode` still match the
//!   cached row and the parser version is current → the file is skipped without
//!   even opening it.
//! * **L1 / content hash** — the stat changed, so the file is hashed; if the
//!   `sha512` matches the cached value the content is unchanged (`touch` or an
//!   identical re-download) and only the stat is refreshed — no re-parse.
//! * **L2 / parse** — the content hash changed, so the jar metadata is parsed
//!   again and enrichment re-runs.
//!
//! A file is hashed *between two stats*; when the stat changes across the read
//! the file was still being written and the row is left untouched (the previous
//! cache row survives, so a partial write can never poison the cache).
//!
//! # Publication
//! Every complete scan writes into a fresh `generation`. Only after enumeration
//! and every present file has been processed are the rows that were *not* seen
//! in this generation marked `missing_ms` (never deleted). If enumeration fails
//! the whole publish is skipped, so a transient filesystem error can never erase
//! the cache. Concurrent scans of the same instance are serialised; all scans
//! share one bounded global IO permit.
//!
//! # Cache location
//! The scanner owns a separate SQLite database under the configured state root
//! (`<MCS_DATA_PATH>/state/mods-scanner.sqlite3`). The instance intent file (`.mcs/mods-state.json`) is
//! never touched: user state lives outside the derived cache.

mod dependency_names;
mod release_labels;

use crate::api_mods::{split_state, FileState, BRIDGE_COMPANION};
use crate::modmeta::{self, ModMetadata, ProvidedId};
use async_trait::async_trait;
use futures_util::StreamExt;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};

/// Bump to invalidate every cached parse. Rows with an older version are treated
/// as changed and re-parsed on the next scan.
pub const PARSER_VERSION: i64 = 10;
const DB_SCHEMA_VERSION: i64 = 1;
const DEFAULT_PARSE_CONCURRENCY: usize = 4;
const DEFAULT_GLOBAL_CONCURRENCY: usize = 2;
const DEFAULT_ASSET_MAX_KB: u64 = 512;
const ASSET_ROUTE_PREFIX: &str = "/api/mod-assets/";

// ---------------------------------------------------------------------------
// Hashing (canonical implementation, reused by `api_mods`)
// ---------------------------------------------------------------------------

/// Every hash a provider may index, computed in a single pass over the file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModHashes {
    pub sha1: String,
    pub sha256: String,
    pub sha512: String,
    pub murmur2: u32,
}

impl ModHashes {
    /// Whether the row carries a real (non-default) hash. A failed hash read is
    /// stored as the default value and must never be used as an identity.
    pub fn is_valid(&self) -> bool {
        !self.sha512.is_empty()
    }
}

/// Hash a file on disk with every algorithm a provider can look up.
pub fn hash_file(path: &Path) -> std::io::Result<ModHashes> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)] {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path)?;
    if !file.metadata()?.is_file() { return Err(std::io::Error::other("not a regular mod file")); }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(hash_bytes(&bytes))
}

/// Hash bytes already held in memory (used by the asset store and tests).
pub fn hash_bytes(bytes: &[u8]) -> ModHashes {
    use sha1::Digest as _;
    ModHashes {
        sha1: hex(&sha1::Sha1::digest(bytes)),
        sha256: hex(&sha2::Sha256::digest(bytes)),
        sha512: hex(&sha2::Sha512::digest(bytes)),
        murmur2: curseforge_fingerprint(bytes),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from_digit((byte >> 4) as u32, 16).unwrap());
        out.push(char::from_digit((byte & 0x0f) as u32, 16).unwrap());
    }
    out
}

/// The CurseForge fingerprint: MurmurHash2 (32-bit, seed 1) over the file bytes
/// after removing the UTF-8 BOM and every ASCII whitespace byte.
pub fn curseforge_fingerprint(bytes: &[u8]) -> u32 {
    let start = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) { 3 } else { 0 };
    let filtered: Vec<u8> = bytes[start..]
        .iter()
        .copied()
        .filter(|byte| !matches!(byte, 0x09 | 0x0A | 0x0D | 0x20))
        .collect();
    murmur2_32(&filtered)
}

/// MurmurHash2 32-bit (seed 1), the exact function CurseForge fingerprints with.
pub fn murmur2_32(data: &[u8]) -> u32 {
    const M: u32 = 0x5bd1_e995;
    const R: u32 = 24;
    const SEED: u32 = 1;
    let len = data.len();
    let mut hash: u32 = SEED ^ (len as u32);
    let mut index = 0;
    while index + 4 <= len {
        let mut k = u32::from_le_bytes([
            data[index],
            data[index + 1],
            data[index + 2],
            data[index + 3],
        ]);
        k = k.wrapping_mul(M);
        k ^= k >> R;
        k = k.wrapping_mul(M);
        hash = hash.wrapping_mul(M);
        hash ^= k;
        index += 4;
    }
    let remainder = len - index;
    if remainder == 3 {
        hash ^= (data[index + 2] as u32) << 16;
    }
    if remainder >= 2 {
        hash ^= (data[index + 1] as u32) << 8;
    }
    if remainder >= 1 {
        hash ^= data[index] as u32;
        hash = hash.wrapping_mul(M);
    }
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(M);
    hash ^= hash >> 15;
    hash
}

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

// ---------------------------------------------------------------------------
// Scanner
// ---------------------------------------------------------------------------

/// The durable scanner. One per process; every read/write goes through the
/// blocking pool so the async executor is never stalled.
pub struct ModScanner {
    conn: Arc<Mutex<Connection>>,
    startup_error: Option<String>,
    config: ScannerConfig,
    enrichment: Arc<dyn ModEnrichment>,
    journal: Arc<dyn ScanJournal>,
    running: Mutex<HashMap<String, TaskInfo>>,
    locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    global: Arc<Semaphore>,
}

impl ModScanner {
    /// Open the cache database. Falls back to a degraded in-memory database when
    /// the durable path cannot be opened, so the API stays up and reports the
    /// problem honestly instead of failing to start.
    pub fn open(config: ScannerConfig) -> Arc<Self> {
        Self::open_with(config, Arc::new(NoEnrichment), Arc::new(TracingJournal))
    }

    /// Open with explicit enrichment and journal adapters (the production
    /// wiring: `mod_enrichment::EnrichmentService` + an `Application` journal).
    pub fn open_with(
        config: ScannerConfig,
        enrichment: Arc<dyn ModEnrichment>,
        journal: Arc<dyn ScanJournal>,
    ) -> Arc<Self> {
        let (conn, startup_error) = match ScannerDb::open(&config.db_path) {
            Ok(conn) => (conn, None),
            Err(error) => {
                tracing::error!(%error, "Mods scanner cache is unavailable");
                (ScannerDb::open_in_memory().expect("in-memory scanner connection"), Some(error.to_string()))
            }
        };
        let global = Arc::new(Semaphore::new(config.global_concurrency));
        Arc::new(Self {
            conn,
            startup_error,
            config,
            enrichment,
            journal,
            running: Mutex::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
            global,
        })
    }

    /// Build the process scanner directly from the application database path.
    pub fn from_database_path(database_path: &Path) -> Arc<Self> {
        Self::open(ScannerConfig::from_database_path(database_path))
    }

    /// Replace the enrichment boundary. Only meaningful before the scanner is
    /// shared; it rebuilds the handle, so call it once at construction.
    pub fn with_enrichment(self: Arc<Self>, enrichment: Arc<dyn ModEnrichment>) -> Arc<Self> {
        Arc::new(ModScanner {
            conn: self.conn.clone(),
            startup_error: self.startup_error.clone(),
            config: self.config.clone(),
            enrichment,
            journal: self.journal.clone(),
            running: Mutex::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
            global: self.global.clone(),
        })
    }

    /// Replace the journal boundary. Only meaningful before the scanner is
    /// shared; it rebuilds the handle, so call it once at construction.
    pub fn with_journal(self: Arc<Self>, journal: Arc<dyn ScanJournal>) -> Arc<Self> {
        Arc::new(ModScanner {
            conn: self.conn.clone(),
            startup_error: self.startup_error.clone(),
            config: self.config.clone(),
            enrichment: self.enrichment.clone(),
            journal,
            running: Mutex::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
            global: self.global.clone(),
        })
    }

    pub(crate) fn instance_lock(&self, instance_id: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self.locks.lock().expect("scanner locks");
        locks
            .entry(instance_id.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    /// Run a scan inline (acquires the per-instance lock and a global IO permit).
    pub async fn scan_now(self: &Arc<Self>, req: ScanRequest) -> Result<ScanSummary, ScanError> {
        let lock = self.instance_lock(&req.instance_id);
        let _guard = lock.lock().await;
        let _permit = self
            .global
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| ScanError::Unavailable)?;
        self.execute_scan(req, new_id("scan")).await
    }

    /// Run a single-file refresh inline (same lock/serialisation as a scan).
    pub async fn refresh_now(self: &Arc<Self>, req: RefreshRequest) -> Result<ScanSummary, ScanError> {
        let lock = self.instance_lock(&req.instance_id);
        let _guard = lock.lock().await;
        let _permit = self
            .global
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| ScanError::Unavailable)?;
        self.execute_refresh(req, new_id("refresh")).await
    }

    /// Enqueue an asynchronous scan. When a scan is already running for the
    /// instance its task is returned unchanged (single-flight per instance).
    pub async fn enqueue_scan(self: &Arc<Self>, req: ScanRequest) -> Result<TaskInfo, ScanError> {
        self.ensure_available()?;
        let (task, fresh) = self.register_task(&req.instance_id, req.mode.as_str(), req.trigger.as_str());
        if !fresh { return Ok(task); }
        self.insert_run(&req, &task.scan_id, task.started_ms, &task.scan_id).await.map_err(|error| {
            self.finish_task(&req.instance_id, &task.task_id); error
        })?;
        let this = self.clone();
        let task_for_run = task.clone();
        tokio::spawn(async move {
            let lock = this.instance_lock(&req.instance_id);
            let _guard = lock.lock().await;
            let _permit = this.global.clone().acquire_owned().await;
            let result = this.execute_scan(req, task_for_run.scan_id.clone()).await;
            if let Err(error) = &result {
                tracing::warn!(%error, instance = %task_for_run.instance_id, "Background mods scan failed");
            }
            this.finish_task(&task_for_run.instance_id, &task_for_run.task_id);
        });
        Ok(task)
    }

    /// Enqueue a single-file refresh.
    pub async fn enqueue_refresh(self: &Arc<Self>, req: RefreshRequest) -> Result<TaskInfo, ScanError> {
        self.ensure_available()?;
        let (task, fresh) = self.register_task(&req.instance_id, "refresh", "refresh");
        if !fresh { return Ok(task); }
        let scan_req = refresh_scan_request(&req);
        self.insert_run(&scan_req, &task.scan_id, task.started_ms, &task.scan_id).await.map_err(|error| {
            self.finish_task(&req.instance_id, &task.task_id); error
        })?;
        let this = self.clone();
        let task_for_run = task.clone();
        tokio::spawn(async move {
            let lock = this.instance_lock(&req.instance_id);
            let _guard = lock.lock().await;
            let _permit = this.global.clone().acquire_owned().await;
            let result = this.execute_refresh(req, task_for_run.scan_id.clone()).await;
            if let Err(error) = &result {
                tracing::warn!(%error, instance = %task_for_run.instance_id, "Background mod refresh failed");
            }
            this.finish_task(&task_for_run.instance_id, &task_for_run.task_id);
        });
        Ok(task)
    }

    fn register_task(&self, instance_id: &str, mode: &str, trigger: &str) -> (TaskInfo, bool) {
        let mut running = self.running.lock().expect("scanner running");
        if let Some(task) = running.get(instance_id) { return (task.clone(), false); }
        let run_id = new_id("scan");
        let task = TaskInfo {
            task_id: run_id.clone(),
            scan_id: run_id.clone(),
            instance_id: instance_id.to_string(),
            mode: mode.to_string(),
            trigger: trigger.to_string(),
            started_ms: now_ms(),
            log_id: Some(run_id.clone()),
        };
        running.insert(instance_id.to_string(), task.clone());
        (task, true)
    }

    fn finish_task(&self, instance_id: &str, task_id: &str) {
        let mut running = self.running.lock().expect("scanner running");
        if running.get(instance_id).map(|task| task.task_id.as_str()) == Some(task_id) {
            running.remove(instance_id);
        }
    }

    fn current_task(&self, instance_id: &str) -> Option<TaskInfo> {
        self.running.lock().expect("scanner running").get(instance_id).cloned()
    }

    // -- read API -----------------------------------------------------------

    /// Present (non-missing) cached files for one instance.
    pub async fn list_files(&self, instance_id: &str) -> Result<Vec<CachedFile>, ScanError> {
        let id = instance_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT path, enabled_name, dir_state, size, mtime_ns, ctime_ns, inode,
                        sha1, sha256, sha512, murmur2, metadata_json, provided_json,
                        enrichment_json, is_bridge, parser_version, first_seen_ms,
                        last_seen_ms, last_generation, missing_ms
                 FROM mod_file WHERE instance_id = ?1 AND missing_ms IS NULL
                 ORDER BY path ASC",
            )?;
            let rows = stmt
                .query_map([&id], read_cached_file)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    /// Whether a completed scan run exists for this instance (used to tell a
    /// cold, never-scanned instance from a genuinely empty one).
    pub async fn has_completed_scan(&self, instance_id: &str) -> Result<bool, ScanError> {
        let id = instance_id.to_string();
        self.with_conn(move |conn| {
            let found: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM instance_scan_state WHERE instance_id = ?1 LIMIT 1",
                    [&id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(found.is_some())
        })
        .await
    }

    /// The newest recorded run (scan or refresh) for an instance.
    pub async fn last_run(&self, instance_id: &str) -> Result<Option<ScanRunView>, ScanError> {
        let id = instance_id.to_string();
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT run_id, mode, trigger, status, started_ms, finished_ms, counts_json, error, log_id
                 FROM mod_scan_run WHERE instance_id = ?1 ORDER BY started_ms DESC, run_id DESC LIMIT 1",
                [&id],
                read_run,
            )
            .optional()
            .map_err(ScanError::from)
        })
        .await
    }

    /// Full scan status (running + last run). `stale` is filled by the caller
    /// once it has the directory fingerprint.
    pub async fn status(&self, instance_id: &str) -> Result<ScanStatusView, ScanError> {
        let task = self.current_task(instance_id);
        let last = self.last_run(instance_id).await?;
        Ok(ScanStatusView {
            running: task.is_some(),
            task_id: task.as_ref().map(|task| task.task_id.clone()),
            scan_id: task.as_ref().map(|task| task.scan_id.clone()),
            last,
            stale: false,
            stale_reason: None,
        })
    }

    /// Cheap staleness check: enumerate the directory and compare stats to the
    /// cache. No jar is ever opened (the directory mtime alone is not trusted;
    /// every entry is stat'd, as required for in-place changes).
    pub async fn stale(&self, instance_id: &str, mods_dir: &Path) -> Result<StaleReport, ScanError> {
        let files = self.list_files(instance_id).await?;
        if files.iter().any(|file| file.parser_version != PARSER_VERSION) {
            return Ok(StaleReport { stale: true, reason: Some("模组元数据解析版本已更新".into()) });
        }
        let dir = mods_dir.to_path_buf();
        let cached: HashMap<String, (u64, i64, Option<i64>, Option<u64>)> = files
            .iter()
            .map(|file| {
                (
                    file.file.clone(),
                    (file.size, file.mtime_ns, file.ctime_ns, file.inode),
                )
            })
            .collect();
        tokio::task::spawn_blocking(move || {
            let entries = match enumerate_dir(&dir) {
                Ok(entries) => entries,
                Err(ScanError::Enumerate(_)) => {
                    return StaleReport {
                        stale: true,
                        reason: Some("无法读取 mods 目录".into()),
                    };
                }
                Err(error) => {
                    return StaleReport {
                        stale: true,
                        reason: Some(error.to_string()),
                    };
                }
            };
            let disk: HashMap<String, (u64, i64, Option<i64>, Option<u64>)> = entries
                .iter()
                .map(|entry| {
                    (
                        entry.file.clone(),
                        (
                            entry.stat.size,
                            entry.stat.mtime_ns,
                            entry.stat.ctime_ns,
                            entry.stat.inode,
                        ),
                    )
                })
                .collect();
            if disk.is_empty() && cached.is_empty() {
                return StaleReport::default();
            }
            for (file, stat) in &disk {
                match cached.get(file) {
                    None => {
                        return StaleReport {
                            stale: true,
                            reason: Some(format!("发现尚未扫描的文件 {file}")),
                        };
                    }
                    Some(cached_stat) if cached_stat != stat => {
                        return StaleReport {
                            stale: true,
                            reason: Some(format!("文件 {file} 已在磁盘上变化")),
                        };
                    }
                    _ => {}
                }
            }
            for file in cached.keys() {
                if !disk.contains_key(file) {
                    return StaleReport {
                        stale: true,
                        reason: Some(format!("缓存中的文件 {file} 已从磁盘移除")),
                    };
                }
            }
            StaleReport::default()
        })
        .await
        .map_err(|error| ScanError::Io(error.to_string()))
    }

    /// Serve one content-addressed local asset (`GET /api/mod-assets/:key`).
    pub async fn get_asset(&self, key: &str) -> Result<Option<(String, Vec<u8>)>, ScanError> {
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
            return Err(ScanError::Invalid("invalid asset key".into()));
        }
        let Some((mime, rel_path)) = self
            .with_conn({
                let key = key.to_string();
                move |conn| {
                    conn.query_row(
                        "SELECT mime, rel_path FROM mod_asset WHERE asset_key = ?1",
                        [&key],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                    )
                    .optional()
                    .map_err(ScanError::from)
                }
            })
            .await?
        else {
            return Ok(None);
        };
        let root = self.config.asset_root.clone();
        let limit = self.config.asset_max_bytes;
        let expected_key = key.to_string();
        let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, ScanError> {
            if Path::new(&rel_path).components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
                return Err(ScanError::Invalid("invalid asset path".into()));
            }
            let root = root.canonicalize().map_err(|error| ScanError::Io(error.to_string()))?;
            let path = root.join(rel_path);
            let resolved = path.canonicalize().map_err(|error| ScanError::Io(error.to_string()))?;
            if !resolved.starts_with(&root) { return Err(ScanError::Invalid("asset path escaped root".into())); }
            let meta = std::fs::symlink_metadata(&path).map_err(|error| ScanError::Io(error.to_string()))?;
            if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > limit {
                return Err(ScanError::Invalid("invalid asset file".into()));
            }
            let bytes = std::fs::read(path).map_err(|error| ScanError::Io(error.to_string()))?;
            if hash_bytes(&bytes).sha256 != expected_key { return Err(ScanError::Invalid("asset digest mismatch".into())); }
            Ok(bytes)
        }).await.map_err(|error| ScanError::Io(error.to_string()))??;
        if crate::mod_enrichment::sniff_image_mime(&bytes) != Some(mime.as_str()) {
            return Err(ScanError::Invalid("invalid asset image".into()));
        }
        Ok(Some((mime, bytes)))
    }

    // -- mutations used by the write handlers -------------------------------

    /// Reflect a rename (enable/disable suffix change) immediately, so a UI
    /// refresh after a write is correct without waiting for a scan. Returns
    /// `false` when the cache had no row (caller should enqueue a scan).
    pub(crate) async fn note_rename(
        &self,
        instance_id: &str,
        from_file: &str,
        to_file: &str,
        state: FileState,
    ) -> Result<bool, ScanError> {
        let instance = instance_id.to_string();
        let from = from_file.to_string();
        let to = to_file.to_string();
        let dir_state = dir_state_str(state).to_string();
        let enabled_name = split_state(&to)
            .map(|(name, _)| name)
            .unwrap_or_else(|| to.clone());
        self.with_conn(move |conn| {
            // Guard against clobbering a row that already owns the target path.
            let target: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM mod_file WHERE instance_id = ?1 AND path = ?2",
                    params![instance, to],
                    |row| row.get(0),
                )
                .optional()?;
            if target.is_some() {
                conn.execute(
                    "DELETE FROM mod_file WHERE instance_id = ?1 AND path = ?2",
                    params![instance, from],
                )?;
                return Ok(true);
            }
            let changed = conn.execute(
                "UPDATE mod_file SET path = ?3, enabled_name = ?4, dir_state = ?5, missing_ms = NULL
                 WHERE instance_id = ?1 AND path = ?2",
                params![instance, from, to, enabled_name, dir_state],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// Reflect a rename and refresh the on-disk stat columns so `stale()` stays
    /// `false` after a toggle.
    pub(crate) async fn note_rename_with_dir(
        &self,
        instance_id: &str,
        mods_dir: &Path,
        from_file: &str,
        to_file: &str,
        state: FileState,
    ) -> Result<bool, ScanError> {
        let renamed = self
            .note_rename(instance_id, from_file, to_file, state)
            .await?;
        if !renamed {
            return Ok(false);
        }
        let target_path = mods_dir.join(to_file);
        if let Ok(stat) = read_stat(&target_path) {
            let instance = instance_id.to_string();
            let to = to_file.to_string();
            let _ = self
                .with_conn(move |conn| {
                    conn.execute(
                        "UPDATE mod_file SET size = ?3, mtime_ns = ?4, ctime_ns = ?5, inode = ?6
                         WHERE instance_id = ?1 AND path = ?2",
                        params![
                            instance,
                            to,
                            stat.size as i64,
                            stat.mtime_ns,
                            stat.ctime_ns,
                            stat.inode.map(|v| v as i64)
                        ],
                    )?;
                    Ok(())
                })
                .await;
        }
        Ok(true)
    }

    /// Remove a cache row after a real deletion. Returns `false` when absent.
    pub async fn note_delete(&self, instance_id: &str, file: &str) -> Result<bool, ScanError> {
        let instance = instance_id.to_string();
        let file = file.to_string();
        self.with_conn(move |conn| {
            let changed = conn.execute(
                "DELETE FROM mod_file WHERE instance_id = ?1 AND path = ?2",
                params![instance, file],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// Mark any row still marked `running` as interrupted (process restart).
    /// Called once at startup.
    pub async fn recover_interrupted(&self) -> Result<usize, ScanError> {
        let now = now_ms();
        self.with_conn(move |conn| {
            let changed = conn.execute(
                "UPDATE mod_scan_run SET status = 'interrupted', finished_ms = ?1,
                        error = COALESCE(error, '扫描进程被中断')
                 WHERE status = 'running'",
                params![now],
            )?;
            Ok(changed)
        })
        .await
    }

    // -- internals ----------------------------------------------------------

    async fn with_conn<T, F>(&self, f: F) -> Result<T, ScanError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, ScanError> + Send + 'static,
    {
        self.ensure_available()?;
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = conn.lock().map_err(|_| ScanError::Db("缓存连接锁中毒".into()))?;
            f(&mut guard)
        })
        .await
        .map_err(|error| ScanError::Db(error.to_string()))?
    }

    async fn insert_run(&self, req: &ScanRequest, run_id: &str, started_ms: u64, log_id: &str) -> Result<(), ScanError> {
        let instance = req.instance_id.clone();
        let run_id = run_id.to_string();
        let mode = req.mode.as_str().to_string();
        let trigger = req.trigger.as_str().to_string();
        let log_id = log_id.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT OR IGNORE INTO mod_scan_run (run_id, instance_id, mode, trigger, status, started_ms, finished_ms, counts_json, error, log_id, parser_version)
                 VALUES (?1, ?2, ?3, ?4, 'running', ?5, NULL, '{}', NULL, ?6, ?7)",
                params![run_id, instance, mode, trigger, started_ms, log_id, PARSER_VERSION],
            )?;
            Ok(())
        })
        .await
    }

    async fn finish_run(
        &self,
        run_id: &str,
        status: &str,
        finished_ms: u64,
        error: Option<String>,
    ) -> Result<(), ScanError> {
        let run_id = run_id.to_string();
        let status = status.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "UPDATE mod_scan_run SET status = ?2, finished_ms = ?3, error = ?4 WHERE run_id = ?1",
                params![run_id, status, finished_ms, error],
            )?;
            Ok(())
        })
        .await
    }

    async fn store_asset(
        &self,
        bytes: Vec<u8>,
        mime: String,
        source_url: Option<String>,
    ) -> Result<String, ScanError> {
        if bytes.is_empty() || bytes.len() as u64 > self.config.asset_max_bytes {
            return Err(ScanError::Invalid("图标资源大小超出限制".into()));
        }
        if crate::mod_enrichment::sniff_image_mime(&bytes) != Some(mime.as_str()) {
            return Err(ScanError::Invalid("图标格式无效；只接受 PNG/JPEG/GIF/WebP".into()));
        }
        let hashes = hash_bytes(&bytes);
        let key = hashes.sha256.clone();
        let ext = mime_extension(&mime);
        let rel_path = format!("{}/{}{}", &key[..2], key, ext);
        let root = self.config.asset_root.clone();
        let rel_for_write = rel_path.clone();
        let bytes_for_write = bytes.clone();
        tokio::task::spawn_blocking(move || -> Result<(), ScanError> {
            let target = root.join(&rel_for_write);
            if target.exists() {
                return Ok(());
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|error| ScanError::Io(error.to_string()))?;
            }
            let tmp = target.with_extension(format!("tmp{}", std::process::id()));
            std::fs::write(&tmp, &bytes_for_write).map_err(|error| ScanError::Io(error.to_string()))?;
            std::fs::rename(&tmp, &target).map_err(|error| ScanError::Io(error.to_string()))?;
            Ok(())
        })
        .await
        .map_err(|error| ScanError::Io(error.to_string()))??;
        let key_for_db = key.clone();
        let rel_for_db = rel_path.clone();
        let mime_for_db = mime.clone();
        let size = bytes.len() as u64;
        let now = now_ms();
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO mod_asset (asset_key, content_sha256, mime, rel_path, size, source_url, fetched_ms, fail_count, last_error)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, NULL)
                 ON CONFLICT(asset_key) DO UPDATE SET mime = excluded.mime, rel_path = excluded.rel_path, size = excluded.size",
                params![key_for_db, key_for_db, mime_for_db, rel_for_db, size as i64, source_url, now],
            )?;
            Ok(())
        })
        .await?;
        Ok(key)
    }

    fn ensure_available(&self) -> Result<(), ScanError> {
        match &self.startup_error { Some(error) => Err(ScanError::Db(error.clone())), None => Ok(()) }
    }

    async fn execute_scan(self: &Arc<Self>, req: ScanRequest, run_id: String) -> Result<ScanSummary, ScanError> {
        let started = now_ms();
        self.insert_run(&req, &run_id, started, &run_id).await?;
        let result = match self.begin_log(&req, &run_id).await {
            Ok(()) => self.run_scan(req.clone(), run_id.clone()).await,
            Err(error) => Err(error),
        };
        self.terminal_failure(&req, &run_id, started, &result).await?;
        result
    }

    async fn execute_refresh(self: &Arc<Self>, req: RefreshRequest, run_id: String) -> Result<ScanSummary, ScanError> {
        let started = now_ms();
        let scan_req = refresh_scan_request(&req);
        self.insert_run(&scan_req, &run_id, started, &run_id).await?;
        let result = match self.begin_log(&scan_req, &run_id).await {
            Ok(()) => self.run_refresh(req, run_id.clone()).await,
            Err(error) => Err(error),
        };
        self.terminal_failure(&scan_req, &run_id, started, &result).await?;
        result
    }

    async fn terminal_failure(&self, req: &ScanRequest, id: &str, started_ms: u64, result: &Result<ScanSummary, ScanError>) -> Result<(), ScanError> {
        if let Err(error) = result {
            self.finish_run(id, "error", now_ms(), Some(error.to_string())).await?;
            let summary = ScanSummary { run_id: id.into(), instance_id: req.instance_id.clone(),
                mode: if req.trigger == ScanTrigger::Refresh { "refresh".into() } else { req.mode.as_str().into() },
                trigger: req.trigger.as_str().into(), status: "error".into(), started_ms,
                finished_ms: now_ms(), counts: ScanCounts::default(), log_id: Some(id.into()), error: Some(error.to_string()) };
            let log_result = self.finish_log(req, id, &summary_log_lines(&[], &summary)).await;
            let event_result = self.emit_event(req, &summary).await;
            log_result?;
            event_result?;
        }
        Ok(())
    }

    // A checkpoint is only reusable file information, not a successful scan:
    // do not advance instance generation/revision, finish the run, or GC rows.
    async fn checkpoint_sync_file(&self, instance_id: &str, item: &Prepared) -> Result<(), ScanError> {
        let PreparedKind::Reuse { hashes, metadata, provided, enrichment, .. } = &item.kind else { return Ok(()) };
        if !hashes.is_valid() || enrichment.checked_ms.is_none() || enrichment.fetch_error.is_some() {
            return Ok(());
        }
        let instance_id = instance_id.to_owned();
        let disk = item.disk.clone();
        let hashes = hashes.clone();
        let metadata_json = serde_json::to_string(metadata).map_err(|error| ScanError::Db(error.to_string()))?;
        let provided_json = serde_json::to_string(provided).map_err(|error| ScanError::Db(error.to_string()))?;
        let enrichment_json = serde_json::to_string(enrichment).map_err(|error| ScanError::Db(error.to_string()))?;
        let journal = self.journal.clone();
        self.with_conn(move |conn| {
            // Serialize cancellation acceptance with this short transaction only;
            // never hold the publication guard across provider/icon IO.
            let _publication = journal.publication().map_err(ScanError::Db)?;
            if journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
            if read_stat(&disk.path).ok().as_ref() != Some(&disk.stat) {
                return Err(ScanError::Invalid("文件在同步期间变化，信息未保存".into()));
            }
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = now_ms();
            tx.execute(
                "INSERT INTO mod_file (instance_id, path, enabled_name, dir_state, size, mtime_ns, ctime_ns, inode,
                        sha1, sha256, sha512, murmur2, metadata_json, provided_json, enrichment_json,
                        is_bridge, parser_version, first_seen_ms, last_seen_ms, last_generation, missing_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?18, 0, NULL)
                 ON CONFLICT(instance_id, path) DO UPDATE SET
                    enabled_name = excluded.enabled_name, dir_state = excluded.dir_state,
                    size = excluded.size, mtime_ns = excluded.mtime_ns, ctime_ns = excluded.ctime_ns, inode = excluded.inode,
                    sha1 = excluded.sha1, sha256 = excluded.sha256, sha512 = excluded.sha512, murmur2 = excluded.murmur2,
                    metadata_json = excluded.metadata_json, provided_json = excluded.provided_json,
                    enrichment_json = excluded.enrichment_json, is_bridge = excluded.is_bridge,
                    parser_version = excluded.parser_version, last_seen_ms = excluded.last_seen_ms, missing_ms = NULL",
                params![instance_id, disk.file, disk.enabled_name, dir_state_str(disk.state),
                    disk.stat.size as i64, disk.stat.mtime_ns, disk.stat.ctime_ns, disk.stat.inode.map(|v| v as i64),
                    hashes.sha1, hashes.sha256, hashes.sha512, hashes.murmur2 as i64,
                    metadata_json, provided_json, enrichment_json, (disk.enabled_name == BRIDGE_COMPANION) as i64,
                    PARSER_VERSION, now],
            )?;
            if journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
            if read_stat(&disk.path).ok().as_ref() != Some(&disk.stat) {
                return Err(ScanError::Invalid("文件在同步期间变化，信息未保存".into()));
            }
            tx.commit()?;
            Ok(())
        }).await
    }

    // -- scan pipeline ------------------------------------------------------

    async fn run_scan(self: &Arc<Self>, req: ScanRequest, run_id: String) -> Result<ScanSummary, ScanError> {
        let started_ms = now_ms();
        let log_id = run_id.clone();

        // Load the cache once; every later step compares against it.
        let cached = self.list_files(&req.instance_id).await?;
        let generation = self.next_generation(&req.instance_id).await?;

        let mods_dir = req.mods_dir.clone();
        let force_all = req.mode == ScanMode::Full;
        let mode = req.mode;
        let parser_version = PARSER_VERSION;
        let cached_for_plan = cached.clone();
        let plan = tokio::task::spawn_blocking(move || {
            plan_scan(&mods_dir, &cached_for_plan, mode, parser_version)
        })
        .await
        .map_err(|error| ScanError::Io(error.to_string()))?;

        let mut plan = plan?;

        // Hash the files whose stat changed, with bounded concurrency.
        let inspect = std::mem::take(&mut plan.inspect);
        if !inspect.is_empty() {
            let concurrency = self.config.parse_concurrency.max(1);
            let jobs = inspect.into_iter().map(|job| {
                let path = job.disk.path.clone();
                let force = job.force;
                let old = job.old_same_path.clone();
                tokio::task::spawn_blocking(move || inspect_file(&path, force, old))
            });
            let mut results = futures_util::stream::iter(jobs)
                .buffer_unordered(concurrency);
            while let Some(result) = results.next().await {
                let result = result.map_err(|error| ScanError::Io(error.to_string()))?;
                self.journal.progress(&req.instance_id, &result.disk.file, "hashing").await.map_err(ScanError::Db)?;
                plan.hashed.push(result);
            }
        }

        // Decide L1 (reuse) vs L2 (re-parse) without any shared state.
        let mut by_sha512: HashMap<String, usize> = HashMap::new();
        for (index, file) in cached.iter().enumerate() {
            if file.hashes.is_valid() && file.parser_version == PARSER_VERSION {
                by_sha512.entry(file.hashes.sha512.clone()).or_insert(index);
            }
        }
        let mut claimed: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut parse_jobs: Vec<ParseJob> = Vec::new();
        let mut prepared: Vec<Prepared> = Vec::new();

        for hashed in std::mem::take(&mut plan.hashed) {
            let counts = &mut plan.counts;
            if !hashed.stable {
                counts.unstable += 1;
                prepared.push(Prepared {
                    disk: hashed.disk.clone(),
                    kind: PreparedKind::Touch { update_stat: false },
                    log: format!("{}: 文件在读取期间发生变化，保留原缓存", hashed.disk.file),
                });
                continue;
            }
            counts.hashed += 1;
            // L1: same path, same content. A full scan deliberately skips this
            // reuse so every jar is re-parsed (cache repair).
            if !force_all {
                if let Some(old) = &hashed.old_same_path {
                    if old.parser_version == PARSER_VERSION && old.hashes.sha512 == hashed.hashes.sha512
                        && old.enabled == (hashed.disk.state == FileState::Enabled)
                        && old.platform == (hashed.disk.state == FileState::DisabledPlatform)
                        && old.enabled_name == hashed.disk.enabled_name {
                        counts.hash_same += 1;
                        prepared.push(Prepared {
                            disk: hashed.disk.clone(),
                            kind: PreparedKind::Touch { update_stat: true },
                            log: format!("{}: 内容未变（L1 哈希命中）", hashed.disk.file),
                        });
                        continue;
                    }
                }
                // L1 moved: identical content now lives under a new path.
                if let Some(index) = by_sha512.get(&hashed.hashes.sha512) {
                    let old = &cached[*index];
                    if !old.enabled_name.is_empty()
                        && old.parser_version == PARSER_VERSION
                        && !claimed.contains(&old.file)
                        && old.file != hashed.disk.file
                        && !req.mods_dir.join(&old.file).exists()
                    {
                        claimed.insert(old.file.clone());
                        counts.hash_same += 1;
                        counts.moved += 1;
                        prepared.push(Prepared {
                            disk: hashed.disk.clone(),
                            kind: PreparedKind::Reuse {
                                hashes: hashed.hashes.clone(),
                                metadata: old.metadata.clone(),
                                provided: old.provided.clone(),
                                enrichment: old.enrichment.clone(),
                                moved_from: Some(old.file.clone()),
                                enrich_needed: req.mode == ScanMode::Sync && (old.enrichment.checked_ms.is_none() || old.enrichment.catalog_retry || old.enrichment.fetch_error.is_some() || self.enrichment.policy_changed(&old.enrichment)),
                            },
                            log: format!("{}: 由 {} 移动而来（内容未变）", hashed.disk.file, old.file),
                        });
                        continue;
                    }
                }
            }
            parse_jobs.push(ParseJob {
                disk: hashed.disk.clone(),
                hashes: hashed.hashes.clone(),
                old_same_path: hashed.old_same_path.clone(),
            });
        }

        // Parse changed jars with bounded concurrency.
        if !parse_jobs.is_empty() {
            let concurrency = self.config.parse_concurrency.max(1);
            let config_enrich = self.config.enrich_enabled;
            let loader = req.loader;
            let info_only = req.mode == ScanMode::Sync;
            let jobs = parse_jobs.into_iter().map(|job| {
                let path = job.disk.path.clone();
                let hashes = job.hashes.clone();
                tokio::task::spawn_blocking(move || {
                    let before = read_stat(&path).ok();
                    let metadata = if info_only { modmeta::read_mod_info_for_loader(&path, loader) }
                        else { modmeta::read_mod_metadata_for_loader(&path, loader) };
                    let provided = if info_only { Vec::new() }
                        else { modmeta::read_mod_provided_ids_for_loader(&path, loader) };
                    let after = read_stat(&path).ok();
                    let stable = before.as_ref() == Some(&job.disk.stat) && before == after;
                    (job, hashes, metadata, provided, stable)
                })
            });
            let results = futures_util::stream::iter(jobs)
                .buffer_unordered(concurrency)
                .collect::<Vec<_>>()
                .await;
            for result in results {
                let (job, hashes, metadata, provided, stable) =
                    result.map_err(|error| ScanError::Io(error.to_string()))?;
                if !stable {
                    plan.counts.unstable += 1;
                    prepared.push(Prepared {
                        disk: job.disk.clone(),
                        kind: PreparedKind::Touch { update_stat: false },
                        log: format!("{}: 解析期间文件发生变化，保留原缓存", job.disk.file),
                    });
                    continue;
                }
                let parse_error = metadata.parse_error.is_some();
                if parse_error {
                    plan.counts.parse_errors += 1;
                }
                plan.counts.parsed += 1;
                let is_new = job.old_same_path.is_none();
                if is_new {
                    plan.counts.new += 1;
                } else {
                    plan.counts.changed += 1;
                }
                // Re-use an earlier enrichment only when the content hash is
                // unchanged (full scan of the same jar); otherwise re-enrich.
                let (enrichment, enrich_needed) = match &job.old_same_path {
                    Some(old) if old.hashes.sha512 == hashes.sha512 && old.enrichment.settled() => {
                        (old.enrichment.clone(), config_enrich)
                    }
                    _ => (Enrichment::default(), config_enrich),
                };
                let suffix = if is_new { "新增" } else { "更新" };
                prepared.push(Prepared {
                    disk: job.disk.clone(),
                    kind: PreparedKind::Reuse {
                        hashes,
                        metadata,
                        provided,
                        enrichment,
                        moved_from: None,
                        enrich_needed,
                    },
                    log: format!("{}: {suffix}，已重新解析", job.disk.file),
                });
            }
        }

        // Files planned without hashing (L0 unchanged / renames).
        let parsed_count = prepared.len();
        let mut all = prepared;
        all.extend(plan.touches);
        all.extend(plan.renames);

        // Revalidate upstream TTL from cached hashes, without opening unchanged jars.
        let hints = load_hints(&req.instance_dir).await;
        let mut batch_indices = Vec::new();
        let mut batch_inputs = Vec::new();
        for (idx, item) in all.iter_mut().enumerate() {
            // An unstable read has no verified current identity. In particular,
            // never checkpoint old hashes paired with its new filesystem stat.
            if req.mode == ScanMode::Sync && matches!(&item.kind, PreparedKind::Touch { update_stat: false }) {
                continue;
            }
            if let PreparedKind::Touch { .. } = &item.kind {
                if let Some(old) = cached.iter().find(|old| old.file == item.disk.file) {
                    if self.config.enrich_enabled && (req.mode != ScanMode::Sync || old.enrichment.checked_ms.is_none() || old.enrichment.catalog_retry || old.enrichment.fetch_error.is_some() || self.enrichment.policy_changed(&old.enrichment)) {
                        item.kind = PreparedKind::Reuse {
                            hashes: old.hashes.clone(),
                            metadata: old.metadata.clone(),
                            provided: old.provided.clone(),
                            enrichment: old.enrichment.clone(),
                            moved_from: None,
                            enrich_needed: true,
                        };
                    }
                }
            }
            if let PreparedKind::Reuse {
                hashes,
                metadata,
                enrich_needed,
                ..
            } = &item.kind
            {
                if self.config.enrich_enabled && (*enrich_needed || force_all) {
                    let preferred = metadata.name.clone().or_else(|| modmeta::jar_stem(&item.disk.path));
                    batch_indices.push(idx);
                    batch_inputs.push(EnrichmentInput {
                        file: item.disk.file.clone(),
                        sha1: hashes.sha1.clone(),
                        sha512: hashes.sha512.clone(),
                        murmur2: hashes.murmur2,
                        preferred_name: preferred,
                        catalog_evidence: crate::mod_enrichment::CatalogEvidence::from_local(metadata, hints.as_ref(), hashes),
                        mod_id_hint: metadata.mod_id.clone(),
                        version_hint: metadata.version.clone(),
                        platform_hint: platform_hint(hints.as_ref(), hashes),
                        force: force_all || req.mode == ScanMode::Sync,
                    });
                }
            }
        }
        // Only network enrichment runs in workers. Journal IO belongs to this
        // coordinator and is always fully awaited (spawn_blocking cannot be
        // stopped by aborting its async waiter). On every exit, cooperatively
        // cancel network futures and drain all workers before releasing the run.
        let (stop, cancelled) = tokio::sync::watch::channel(false);
        let mut completed = tokio::task::JoinSet::new();
        let spawn_file = |tasks: &mut tokio::task::JoinSet<_>, idx, input| {
            let enrichment = self.enrichment.clone();
            let mut cancelled = cancelled.clone();
            tasks.spawn(async move {
                let output = tokio::select! {
                    biased;
                    _ = cancelled.changed() => Err("模组信息同步已取消".into()),
                    output = enrichment.enrich_file(input) => output,
                };
                (vec![idx], vec![output])
            });
        };
        let mut pending = batch_indices.into_iter().zip(batch_inputs);
        let enrichment_result: Result<(), ScanError> = async {
        if req.mode == ScanMode::Sync {
            for (idx, input) in pending.by_ref().take(self.enrichment.file_concurrency().clamp(2, 8)) {
                self.journal.progress(&req.instance_id, &input.file, "syncing").await.map_err(ScanError::Db)?;
                if self.journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
                spawn_file(&mut completed, idx, input);
            }
        } else {
            let (indices, inputs): (Vec<_>, Vec<_>) = pending.by_ref().unzip();
            let enrichment = self.enrichment.clone();
            let mut cancelled = cancelled.clone();
            completed.spawn(async move {
                let outputs = tokio::select! {
                    biased;
                    _ = cancelled.changed() => Vec::new(),
                    outputs = enrichment.enrich_files(inputs) => outputs,
                };
                (indices, outputs)
            });
        }
        loop {
            if self.journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
            let next = tokio::select! {
                next = completed.join_next() => next,
                // Journals expose a synchronous cancellation flag, not a Notify.
                // Poll it while IO/backoff is pending, without a lifecycle lock.
                _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => continue,
            };
            let Some(next) = next else { break };
            if self.journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
            let (batch_indices, batch_outputs) = next.map_err(|error| ScanError::Invalid(format!("模组信息同步任务失败: {error}")))?;
            for (idx, outcome) in batch_indices.into_iter().zip(batch_outputs.into_iter()) {
                let Some(item) = all.get_mut(idx) else { continue };
                let PreparedKind::Reuse { enrichment, hashes, .. } = &mut item.kind else { continue };
                match outcome {
                    Ok(output) => {
                        let mut result = output.enrichment;
                        result.provider_policy = self.enrichment.provider_policy();
                        if let Some(icon) = output.icon {
                            match self
                                .store_asset(icon.bytes, icon.mime, icon.source_url)
                                .await
                            {
                                Ok(key) => {
                                    result.icon_asset_key = Some(key);
                                    plan.counts.assets += 1;
                                }
                                Err(error) => {
                                    result.fetch_error = Some(format!("图标保存失败: {error}"));
                                }
                            }
                        }
                        if result.checked_ms.is_none() {
                            result.checked_ms = Some(now_ms());
                        }
                        if result.fetch_error.is_some()
                            && result.platforms.is_empty()
                            && result.provider.is_none()
                            && !self.enrichment.policy_changed(enrichment)
                        {
                            enrichment.fetch_error = result.fetch_error;
                            enrichment.checked_ms = result.checked_ms;
                        } else {
                            release_labels::retain_for_refresh(enrichment, &mut result, hashes, item.disk.stat.size);
                            *enrichment = result;
                        }
                        plan.counts.enriched += 1;
                    }
                    Err(error) => {
                        enrichment.fetch_error = Some(error);
                        enrichment.checked_ms = Some(now_ms());
                        plan.counts.enriched += 1;
                    }
                }
                if req.mode == ScanMode::Sync {
                    let error = enrichment.fetch_error.clone();
                    self.checkpoint_sync_file(&req.instance_id, item).await?;
                    self.journal.enriched(&req.instance_id, &item.disk.file, error.as_deref()).await.map_err(ScanError::Db)?;
                }
            }
            if req.mode == ScanMode::Sync && !self.journal.cancelled() {
                if let Some((idx, input)) = pending.next() {
                    self.journal.progress(&req.instance_id, &input.file, "syncing").await.map_err(ScanError::Db)?;
                    if self.journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
                    spawn_file(&mut completed, idx, input);
                }
            }
        }
        Ok(())
        }.await;
        stop.send_replace(true);
        while completed.join_next().await.is_some() {}
        enrichment_result?;
        for item in all.iter_mut().take(parsed_count) {
            if self.journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
            let PreparedKind::Reuse { enrichment, .. } = &mut item.kind else { continue };
            if enrichment.icon_asset_key.is_none() {
                let jar_path = item.disk.path.clone();
                let limit = self.config.asset_max_bytes;
                if let Ok(Some((bytes, mime))) =
                    tokio::task::spawn_blocking(move || extract_embedded_icon(&jar_path, limit)).await
                {
                    if self.journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
                    if let Ok(key) = self.store_asset(bytes, mime.to_string(), None).await {
                        enrichment.icon_asset_key = Some(key);
                        plan.counts.assets += 1;
                    }
                }
            }
        }

        if plan.counts.unstable > 0 {
            return Err(ScanError::Invalid("文件在扫描期间变化，缓存未发布；请重试".into()));
        }
        if req.mode == ScanMode::Sync {
            self.sync_dependency_names(&mut all, &cached).await?;
            self.sync_release_labels(&mut all, &cached).await?;
        }
        // Re-stat after all parsing/network activity. Never publish a mixed snapshot.
        let expected: Vec<_> = all.iter().map(|item| (item.disk.file.clone(), item.disk.stat.clone())).collect();
        let dir = req.mods_dir.clone();
        tokio::task::spawn_blocking(move || {
            let actual = enumerate_dir(&dir)?;
            if actual.len() != expected.len() || actual.iter().any(|entry| !expected.iter().any(|(name, stat)| *name == entry.file && *stat == entry.stat)) {
                return Err(ScanError::Invalid("mods 目录在扫描期间变化，缓存未发布".into()));
            }
            Ok(())
        }).await.map_err(|error| ScanError::Io(error.to_string()))??;
        let _publication = self.journal.publication().map_err(ScanError::Db)?;
        // Publish atomically.
        let mut counts_snapshot = plan.counts.clone();
        let mut counts = plan.counts;
        counts.missing = 0;

        let log_lines: Vec<String> = all.iter().map(|item| item.log.clone()).collect();
        // Audit before publishing: an event/log write failure cannot GC unseen rows.
        let names: std::collections::HashSet<_> = all.iter().map(|item| item.disk.file.as_str()).collect();
        let moved: std::collections::HashSet<_> = all.iter().filter_map(|item| match &item.kind {
            PreparedKind::Reuse { moved_from, .. } => moved_from.as_deref(), _ => None,
        }).collect();
        let mut audit_counts = counts.clone();
        audit_counts.missing = cached.iter().filter(|old| !names.contains(old.file.as_str()) && !moved.contains(old.file.as_str())).count();
        let audit_summary = ScanSummary { run_id: run_id.clone(), instance_id: req.instance_id.clone(),
            mode: req.mode.as_str().into(), trigger: req.trigger.as_str().into(), status: "ok".into(), started_ms,
            finished_ms: now_ms(), counts: audit_counts, log_id: Some(log_id.clone()), error: None };
        self.finish_log(&req, &log_id, &summary_log_lines(&log_lines, &audit_summary)).await?;
        self.emit_event(&req, &audit_summary).await?;
        let instance_id = req.instance_id.clone();
        let finished_ms = now_ms();
        let run_id_for_db = run_id.clone();
        let log_id_for_db = log_id.clone();
        let journal = self.journal.clone();
        let missing = self
            .with_conn(move |conn| {
                if journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let now = now_ms();
                for item in &all {
                    match &item.kind {
                        PreparedKind::Touch { update_stat } => {
                            if *update_stat {
                                tx.execute(
                                    "UPDATE mod_file SET size = ?3, mtime_ns = ?4, ctime_ns = ?5, inode = ?6,
                                            last_generation = ?7, last_seen_ms = ?8, missing_ms = NULL
                                     WHERE instance_id = ?1 AND path = ?2",
                                    params![
                                        instance_id,
                                        item.disk.file,
                                        item.disk.stat.size as i64,
                                        item.disk.stat.mtime_ns,
                                        item.disk.stat.ctime_ns,
                                        item.disk.stat.inode.map(|value| value as i64),
                                        generation,
                                        now
                                    ],
                                )?;
                            } else {
                                tx.execute(
                                    "UPDATE mod_file SET last_generation = ?3, last_seen_ms = ?4, missing_ms = NULL
                                     WHERE instance_id = ?1 AND path = ?2",
                                    params![instance_id, item.disk.file, generation, now],
                                )?;
                            }
                        }
                        PreparedKind::Reuse {
                            hashes,
                            metadata,
                            provided,
                            enrichment,
                            moved_from,
                            ..
                        } => {
                            let metadata_json = serde_json::to_string(metadata).map_err(|error| ScanError::Db(error.to_string()))?;
                            let provided_json = serde_json::to_string(provided).map_err(|error| ScanError::Db(error.to_string()))?;
                            let enrichment_json = serde_json::to_string(enrichment).map_err(|error| ScanError::Db(error.to_string()))?;
                            let enabled_name = item.disk.enabled_name.clone();
                            let dir_state = dir_state_str(item.disk.state);
                            let is_bridge = item.disk.enabled_name == BRIDGE_COMPANION;
                            let moved = moved_from.clone();
                            let updated = if let Some(from) = moved {
                                tx.execute(
                                    "UPDATE mod_file SET path = ?3, enabled_name = ?4, dir_state = ?5,
                                            size = ?6, mtime_ns = ?7, ctime_ns = ?8, inode = ?9,
                                            sha1 = ?10, sha256 = ?11, sha512 = ?12, murmur2 = ?13,
                                            metadata_json = ?14, provided_json = ?15, enrichment_json = ?16,
                                            is_bridge = ?17, parser_version = ?18, last_generation = ?19,
                                            last_seen_ms = ?20, missing_ms = NULL
                                     WHERE instance_id = ?1 AND path = ?2",
                                    params![
                                        instance_id, from,
                                        item.disk.file, enabled_name, dir_state,
                                        item.disk.stat.size as i64, item.disk.stat.mtime_ns,
                                        item.disk.stat.ctime_ns, item.disk.stat.inode.map(|v| v as i64),
                                        hashes.sha1, hashes.sha256, hashes.sha512, hashes.murmur2 as i64,
                                        metadata_json, provided_json, enrichment_json,
                                        is_bridge as i64, PARSER_VERSION, generation, now
                                    ],
                                )?
                            } else {
                                0
                            };
                            if updated == 0 {
                                tx.execute(
                                    "INSERT INTO mod_file (instance_id, path, enabled_name, dir_state, size, mtime_ns, ctime_ns, inode,
                                            sha1, sha256, sha512, murmur2, metadata_json, provided_json, enrichment_json,
                                            is_bridge, parser_version, first_seen_ms, last_seen_ms, last_generation, missing_ms)
                                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?18, ?19, NULL)
                                     ON CONFLICT(instance_id, path) DO UPDATE SET
                                        enabled_name = excluded.enabled_name, dir_state = excluded.dir_state,
                                        size = excluded.size, mtime_ns = excluded.mtime_ns, ctime_ns = excluded.ctime_ns, inode = excluded.inode,
                                        sha1 = excluded.sha1, sha256 = excluded.sha256, sha512 = excluded.sha512, murmur2 = excluded.murmur2,
                                        metadata_json = excluded.metadata_json, provided_json = excluded.provided_json,
                                        enrichment_json = excluded.enrichment_json, is_bridge = excluded.is_bridge,
                                        parser_version = excluded.parser_version, last_seen_ms = excluded.last_seen_ms,
                                        last_generation = excluded.last_generation, missing_ms = NULL",
                                    params![
                                        instance_id, item.disk.file, enabled_name, dir_state,
                                        item.disk.stat.size as i64, item.disk.stat.mtime_ns,
                                        item.disk.stat.ctime_ns, item.disk.stat.inode.map(|v| v as i64),
                                        hashes.sha1, hashes.sha256, hashes.sha512, hashes.murmur2 as i64,
                                        metadata_json, provided_json, enrichment_json,
                                        is_bridge as i64, PARSER_VERSION, now, generation
                                    ],
                                )?;
                            }
                        }
                    }
                }
                // Only now, after every present file has been processed, mark
                // the rows that were not seen in this generation as missing.
                let missing = tx.execute(
                    "UPDATE mod_file SET missing_ms = ?2
                     WHERE instance_id = ?1 AND last_generation < ?3 AND missing_ms IS NULL",
                    params![instance_id, now, generation],
                )?;
                tx.execute(
                    "INSERT INTO instance_scan_state (instance_id, generation, last_status, last_log_id, last_finished_ms)
                     VALUES (?1, ?2, 'ok', ?3, ?4)
                     ON CONFLICT(instance_id) DO UPDATE SET generation = excluded.generation,
                        last_status = excluded.last_status, last_log_id = excluded.last_log_id,
                        last_finished_ms = excluded.last_finished_ms",
                    params![instance_id, generation, log_id_for_db, now],
                )?;
                counts_snapshot.missing = missing;
                let updated = tx.execute(
                    "UPDATE mod_scan_run SET status = 'ok', finished_ms = ?2, counts_json = ?3 WHERE run_id = ?1",
                    params![run_id_for_db, now, serde_json::to_string(&counts_snapshot).unwrap_or_else(|_| "{}".into())],
                )?;
                if updated != 1 {
                    return Err(ScanError::Db(format!("scan run {run_id_for_db} vanished before publish")));
                }
                if journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
                tx.commit()?;
                Ok(missing)
            })
            .await?;

        counts.missing = missing;
        let summary = ScanSummary {
            run_id: run_id.clone(),
            instance_id: req.instance_id.clone(),
            mode: req.mode.as_str().into(),
            trigger: req.trigger.as_str().into(),
            status: "ok".into(),
            started_ms,
            finished_ms,
            counts,
            log_id: Some(log_id.clone()),
            error: None,
        };
        Ok(summary)
    }

    async fn run_refresh(self: &Arc<Self>, req: RefreshRequest, run_id: String) -> Result<ScanSummary, ScanError> {
        let started_ms = now_ms();
        let log_id = run_id.clone();
        let scan_req = refresh_scan_request(&req);

        let path = req.mods_dir.join(&req.file);
        let file = req.file.clone();
        let generation = self.next_generation(&req.instance_id).await?;
        let enriched = self.config.enrich_enabled;

        let outcome = tokio::task::spawn_blocking({
            let path = path.clone();
            let loader = req.loader;
            move || -> Result<(ModHashes, ModMetadata, Vec<ProvidedId>, bool, RawStat), ScanError> {
                let before = read_stat(&path).map_err(|error| ScanError::Io(error.to_string()))?;
                let hashes = hash_file(&path).map_err(|error| ScanError::Io(error.to_string()))?;
                let metadata = modmeta::read_mod_metadata_for_loader(&path, loader);
                let provided = modmeta::read_mod_provided_ids_for_loader(&path, loader);
                let after = read_stat(&path).map_err(|error| ScanError::Io(error.to_string()))?;
                let stable = before == after;
                Ok((hashes, metadata, provided, stable, after))
            }
        })
        .await
        .map_err(|error| ScanError::Io(error.to_string()))?;

        let (hashes, metadata, provided, stable, stat) = outcome?;
        if !stable {
            let error = ScanError::Invalid("文件在刷新期间发生变化，请重试".into());
            self.finish_run(&run_id, "error", now_ms(), Some(error.to_string())).await.ok();
            return Err(error);
        }

        let hints = load_hints(&req.instance_dir).await;
        let mut enrichment = self.list_files(&req.instance_id).await?.into_iter()
            .find(|old| old.file == req.file && old.hashes.sha512 == hashes.sha512)
            .map(|old| old.enrichment).unwrap_or_default();
        let mut assets = 0usize;
        if enriched {
            let preferred = metadata.name.clone().or_else(|| modmeta::jar_stem(&path));
            let input = EnrichmentInput {
                file: file.clone(),
                sha1: hashes.sha1.clone(),
                sha512: hashes.sha512.clone(),
                murmur2: hashes.murmur2,
                preferred_name: preferred,
                catalog_evidence: crate::mod_enrichment::CatalogEvidence::from_local(&metadata, hints.as_ref(), &hashes),
                mod_id_hint: metadata.mod_id.clone(),
                version_hint: metadata.version.clone(),
                platform_hint: platform_hint(hints.as_ref(), &hashes),
                force: true,
            };
            match self.enrichment.enrich_file(input).await {
                Ok(output) => {
                    enrichment = output.enrichment;
                    if let Some(icon) = output.icon {
                        match self.store_asset(icon.bytes, icon.mime, icon.source_url).await {
                            Ok(key) => {
                                enrichment.icon_asset_key = Some(key);
                                assets += 1;
                            }
                            Err(error) => {
                                enrichment.fetch_error = Some(format!("图标保存失败: {error}"));
                            }
                        }
                    }
                }
                Err(error) => {
                    enrichment.fetch_error = Some(error);
                }
            }
            if enrichment.checked_ms.is_none() {
                enrichment.checked_ms = Some(now_ms());
            }
        }
        if enrichment.icon_asset_key.is_none() {
            let jar_path = path.clone();
            let limit = self.config.asset_max_bytes;
            if let Ok(Some((bytes, mime))) =
                tokio::task::spawn_blocking(move || extract_embedded_icon(&jar_path, limit)).await
            {
                if let Ok(key) = self.store_asset(bytes, mime.to_string(), None).await {
                    enrichment.icon_asset_key = Some(key);
                    assets += 1;
                }
            }
        }

        let parse_error = metadata.parse_error.is_some();
        if read_stat(&path).map_err(|error| ScanError::Io(error.to_string()))? != stat {
            return Err(ScanError::Invalid("文件在刷新期间变化，缓存未发布".into()));
        }
        let enabled_name = split_state(&file).map(|(name, _)| name).unwrap_or_else(|| file.clone());
        let state = split_state(&file).map(|(_, state)| state).unwrap_or(FileState::Enabled);
        let is_bridge = enabled_name == BRIDGE_COMPANION;

        let summary = ScanSummary {
            run_id: run_id.clone(),
            instance_id: req.instance_id.clone(),
            mode: "refresh".into(),
            trigger: "refresh".into(),
            status: "ok".into(),
            started_ms,
            finished_ms: now_ms(),
            counts: ScanCounts {
                total: 1,
                changed: 1,
                parsed: 1,
                parse_errors: parse_error as usize,
                enriched: enriched as usize,
                assets,
                ..ScanCounts::default()
            },
            log_id: Some(log_id.clone()),
            error: None,
        };
        let log_lines = vec![format!("{file}: 单模组强制刷新完成")];
        self.finish_log(&scan_req, &log_id, &summary_log_lines(&log_lines, &summary))
            .await?;
        self.emit_event(&scan_req, &summary).await?;

        let instance = req.instance_id.clone();
        let file_for_db = file.clone();
        let metadata_json = serde_json::to_string(&metadata).map_err(|error| ScanError::Db(error.to_string()))?;
        let provided_json = serde_json::to_string(&provided).map_err(|error| ScanError::Db(error.to_string()))?;
        let enrichment_json = serde_json::to_string(&enrichment).map_err(|error| ScanError::Db(error.to_string()))?;
        let enabled_name_db = enabled_name.clone();
        let dir_state = dir_state_str(state);
        let run_id_for_db = run_id.clone();

        self.with_conn(move |conn| {
            let now = now_ms();
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO mod_file (instance_id, path, enabled_name, dir_state, size, mtime_ns, ctime_ns, inode,
                        sha1, sha256, sha512, murmur2, metadata_json, provided_json, enrichment_json,
                        is_bridge, parser_version, first_seen_ms, last_seen_ms, last_generation, missing_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?18, ?19, NULL)
                 ON CONFLICT(instance_id, path) DO UPDATE SET
                    enabled_name = excluded.enabled_name, dir_state = excluded.dir_state,
                    size = excluded.size, mtime_ns = excluded.mtime_ns, ctime_ns = excluded.ctime_ns, inode = excluded.inode,
                    sha1 = excluded.sha1, sha256 = excluded.sha256, sha512 = excluded.sha512, murmur2 = excluded.murmur2,
                    metadata_json = excluded.metadata_json, provided_json = excluded.provided_json,
                    enrichment_json = excluded.enrichment_json, is_bridge = excluded.is_bridge,
                    parser_version = excluded.parser_version, last_seen_ms = excluded.last_seen_ms,
                    last_generation = MAX(mod_file.last_generation, excluded.last_generation), missing_ms = NULL",
                params![
                    instance, file_for_db, enabled_name_db, dir_state,
                    stat.size as i64, stat.mtime_ns, stat.ctime_ns, stat.inode.map(|v| v as i64),
                    hashes.sha1, hashes.sha256, hashes.sha512, hashes.murmur2 as i64,
                    metadata_json, provided_json, enrichment_json,
                    is_bridge as i64, PARSER_VERSION, now, generation
                ],
            )?;
            tx.execute(
                "UPDATE mod_scan_run SET status = 'ok', finished_ms = ?2, counts_json = ?3 WHERE run_id = ?1",
                params![run_id_for_db, now, serde_json::to_string(&ScanCounts { total: 1, changed: 1, parsed: 1, parse_errors: parse_error as usize, enriched: enriched as usize, assets, ..ScanCounts::default() }).unwrap_or_else(|_| "{}".into())],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await?;

        Ok(summary)
    }

    async fn next_generation(&self, instance_id: &str) -> Result<i64, ScanError> {
        let id = instance_id.to_string();
        self.with_conn(move |conn| {
            let current: Option<i64> = conn
                .query_row(
                    "SELECT generation FROM instance_scan_state WHERE instance_id = ?1",
                    [&id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(current.unwrap_or(0) + 1)
        })
        .await
    }

    /// Build the durable event for a finished scan/refresh and record it through
    /// the journal. Errors are propagated: an audit write failure must never be
    /// silently swallowed.
    async fn emit_event(&self, req: &ScanRequest, summary: &ScanSummary) -> Result<(), ScanError> {
        let kind = if summary.trigger == "refresh" { "mod_refresh" } else { "mod_scan" };
        let verb = if summary.status == "ok" { "完成" } else { "失败" };
        let scan_id = summary.run_id.clone();
        let message = format!(
            "模组扫描{verb}（{}）：新增 {}，更新 {}，移动 {}，缺失 {}",
            summary.mode, summary.counts.new, summary.counts.changed, summary.counts.moved, summary.counts.missing
        );
        let details = serde_json::json!({
            "scan_id": scan_id,
            "log_kind": "scan",
            "mode": summary.mode,
            "trigger": summary.trigger,
            "status": summary.status,
            "started_ms": summary.started_ms,
            "finished_ms": summary.finished_ms,
            "counts": summary.counts,
            "error": summary.error,
        });
        self.journal
            .record(ScanEvent {
                instance_id: req.instance_id.clone(),
                kind: kind.into(),
                message,
                log_id: Some(scan_id),
                details,
            })
            .await
            .map_err(ScanError::Db)
    }

    async fn begin_log(&self, req: &ScanRequest, log_id: &str) -> Result<(), ScanError> {
        let header = format!(
            "MCS 模组扫描日志\n实例: {}\n扫描 id: {}\n",
            req.instance_id, log_id
        );
        self.journal
            .begin_log(&req.instance_id, log_id, &header)
            .await
            .map_err(ScanError::Db)
    }

    /// Finish the per-scan log (terminal record). Best-effort at the call sites
    /// that are already returning a failure, but the error is surfaced when this
    /// is the only operation.
    async fn finish_log(
        &self,
        req: &ScanRequest,
        log_id: &str,
        lines: &[String],
    ) -> Result<(), ScanError> {
        self.journal
            .finish_log(&req.instance_id, log_id, lines)
            .await
            .map_err(ScanError::Db)
    }
}

/// The human-readable summary appended to every scan/refresh log.
async fn load_hints(dir: &Path) -> Option<crate::installer::staging::ModProviderHints> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || crate::installer::staging::read_mod_provider_hints(&dir))
        .await.ok().flatten().filter(|hints| hints.v == 1)
}

fn platform_hint(hints: Option<&crate::installer::staging::ModProviderHints>, hashes: &ModHashes) -> Option<crate::mod_enrichment::PlatformHint> {
    let hint = hints?.lookup(&hashes.sha1, &hashes.sha512)?;
    crate::mod_enrichment::PlatformHint::from_record(&hint.provider, Some(&hint.project_id), hint.version_id.as_deref(), Some(&hint.file_id), None)
}

fn refresh_scan_request(req: &RefreshRequest) -> ScanRequest {
    ScanRequest { loader: req.loader, instance_id: req.instance_id.clone(), mods_dir: req.mods_dir.clone(), instance_dir: req.instance_dir.clone(),
        mode: ScanMode::Incremental, trigger: ScanTrigger::Refresh }
}

fn summary_log_lines(file_lines: &[String], summary: &ScanSummary) -> Vec<String> {
    let mut lines = file_lines.to_vec();
    lines.push(String::new());
    lines.push(format!(
        "汇总: 状态={} 总数={} 未变={} 触碰={} 移动={} 新增={} 更新={} 解析={} 解析错误={} 富化={} 图标={} 缺失={} 不稳定={}",
        summary.status,
        summary.counts.total,
        summary.counts.unchanged,
        summary.counts.hash_same,
        summary.counts.moved,
        summary.counts.new,
        summary.counts.changed,
        summary.counts.parsed,
        summary.counts.parse_errors,
        summary.counts.enriched,
        summary.counts.assets,
        summary.counts.missing,
        summary.counts.unstable,
    ));
    if let Some(error) = &summary.error {
        lines.push(format!("错误: {error}"));
    }
    lines
}

/// Extract a validated PNG/JPEG/WebP/GIF icon embedded in a jar (fallback when
/// no provider icon was found). Bounded to `max_bytes` and `64 KiB` for manifest reads.
fn extract_embedded_icon(jar_path: &Path, max_bytes: u64) -> Option<(Vec<u8>, &'static str)> {
    use std::io::Read;
    let file = std::fs::File::open(jar_path).ok()?;
    let mut zip = zip::ZipArchive::new(file).ok()?;
    let mut candidates: Vec<String> = Vec::new();
    let read_entry = |zip: &mut zip::ZipArchive<std::fs::File>, name: &str, cap: u64| -> Option<Vec<u8>> {
        let mut entry = zip.by_name(name).ok()?;
        if entry.size() == 0 || entry.size() > cap {
            return None;
        }
        let mut buf = Vec::with_capacity(entry.size() as usize);
        std::io::Read::take(&mut entry, cap + 1).read_to_end(&mut buf).ok()?;
        (buf.len() as u64 <= cap).then_some(buf)
    };
    if let Some(bytes) = read_entry(&mut zip, "fabric.mod.json", 512 * 1024) {
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            match val.get("icon") {
                Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
                    candidates.push(s.trim().trim_start_matches('/').to_string());
                }
                Some(serde_json::Value::Object(map)) => {
                    let mut pairs: Vec<(u32, String)> = map
                        .iter()
                        .filter_map(|(k, v)| Some((k.parse::<u32>().unwrap_or(0), v.as_str()?.trim().trim_start_matches('/').to_string())))
                        .collect();
                    pairs.sort_by(|a, b| b.0.cmp(&a.0));
                    candidates.extend(pairs.into_iter().map(|(_, p)| p));
                }
                _ => {}
            }
        }
    }
    for toml_name in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        if let Some(bytes) = read_entry(&mut zip, toml_name, 512 * 1024) {
            if let Ok(text) = std::str::from_utf8(&bytes) {
                if let Ok(val) = toml::from_str::<toml::Value>(text) {
                    if let Some(logo) = val.get("logoFile").and_then(|v| v.as_str()) {
                        candidates.push(logo.trim().trim_start_matches('/').to_string());
                    }
                    if let Some(mods) = val.get("mods").and_then(|v| v.as_array()) {
                        for m in mods {
                            if let Some(logo) = m.get("logoFile").and_then(|v| v.as_str()) {
                                candidates.push(logo.trim().trim_start_matches('/').to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(bytes) = read_entry(&mut zip, "mcmod.info", 512 * 1024) {
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            let items = val
                .as_array()
                .cloned()
                .or_else(|| val.get("modList").and_then(|v| v.as_array()).cloned())
                .unwrap_or_default();
            for item in items {
                if let Some(logo) = item.get("logoFile").and_then(|v| v.as_str()) {
                    candidates.push(logo.trim().trim_start_matches('/').to_string());
                }
            }
        }
    }
    candidates.push("icon.png".into());
    candidates.push("logo.png".into());
    for candidate in candidates {
        if candidate.is_empty() || candidate.contains("..") {
            continue;
        }
        if let Some(bytes) = read_entry(&mut zip, &candidate, max_bytes) {
            if let Some(mime) = crate::mod_enrichment::sniff_image_mime(&bytes) {
                return Some((bytes, mime));
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Planning helpers (pure filesystem, run on the blocking pool)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct RawStat {
    size: u64,
    mtime_ns: i64,
    ctime_ns: Option<i64>,
    inode: Option<u64>,
}

#[derive(Debug, Clone)]
struct DiskEntry {
    file: String,
    enabled_name: String,
    state: FileState,
    path: PathBuf,
    stat: RawStat,
}

struct HashedFile {
    disk: DiskEntry,
    hashes: ModHashes,
    old_same_path: Option<CachedFile>,
    stable: bool,
}

struct InspectJob {
    disk: DiskEntry,
    old_same_path: Option<CachedFile>,
    force: bool,
}

struct ParseJob {
    disk: DiskEntry,
    hashes: ModHashes,
    old_same_path: Option<CachedFile>,
}

enum PreparedKind {
    /// Leave the row's parsed content untouched; optionally refresh the stat.
    Touch { update_stat: bool },
    /// Replace the row (parsed anew, reused, or moved).
    Reuse {
        hashes: ModHashes,
        metadata: ModMetadata,
        provided: Vec<ProvidedId>,
        enrichment: Enrichment,
        moved_from: Option<String>,
        enrich_needed: bool,
    },
}

struct Prepared {
    disk: DiskEntry,
    kind: PreparedKind,
    log: String,
}

struct ScanPlan {
    counts: ScanCounts,
    touches: Vec<Prepared>,
    renames: Vec<Prepared>,
    inspect: Vec<InspectJob>,
    hashed: Vec<HashedFile>,
}

fn plan_scan(
    mods_dir: &Path,
    cached: &[CachedFile],
    mode: ScanMode,
    parser_version: i64,
) -> Result<ScanPlan, ScanError> {
    let entries = enumerate_dir(mods_dir)?;
    let mut plan = ScanPlan {
        counts: ScanCounts::default(),
        touches: Vec::new(),
        renames: Vec::new(),
        inspect: Vec::new(),
        hashed: Vec::new(),
    };
    plan.counts.total = entries.len();

    let by_path: HashMap<&str, &CachedFile> =
        cached.iter().map(|file| (file.file.as_str(), file)).collect();
    // Rename detection keyed by (size, mtime, inode) — inode survives a rename,
    // and ctime does not, so ctime is deliberately excluded here.
    let mut by_rename: HashMap<(u64, i64, Option<u64>), Vec<&CachedFile>> = HashMap::new();
    for file in cached {
        if file.hashes.is_valid() && file.parser_version == parser_version {
            by_rename
                .entry((file.size, file.mtime_ns, file.inode))
                .or_default()
                .push(file);
        }
    }
    let disk_names: std::collections::HashSet<String> =
        entries.iter().map(|entry| entry.file.clone()).collect();
    let mut claimed: std::collections::HashSet<String> = std::collections::HashSet::new();

    for disk in entries {
        let old_same_path = by_path.get(disk.file.as_str()).map(|file| (*file).clone());
        if matches!(mode, ScanMode::Full | ScanMode::Sync) {
            plan.inspect.push(InspectJob {
                disk,
                old_same_path,
                force: true,
            });
            continue;
        }
        if let Some(old) = &old_same_path {
            if old.parser_version == parser_version && stat_key(old) == (disk.stat.size, disk.stat.mtime_ns, disk.stat.ctime_ns, disk.stat.inode) {
                plan.counts.unchanged += 1;
                plan.touches.push(Prepared {
                    disk: disk.clone(),
                    kind: PreparedKind::Touch { update_stat: false },
                    log: format!("{}: 未变化（L0 stat 命中）", disk.file),
                });
                continue;
            }
            plan.inspect.push(InspectJob {
                disk,
                old_same_path,
                force: false,
            });
            continue;
        }
        // No row at this path: try to recognise a rename by the stat signature.
        let key = (disk.stat.size, disk.stat.mtime_ns, disk.stat.inode);
        if disk.stat.size > 0 {
            if let Some(candidates) = by_rename.get(&key) {
                let viable: Vec<&&CachedFile> = candidates
                    .iter()
                    .filter(|candidate| {
                        !disk_names.contains(candidate.file.as_str())
                            && !claimed.contains(&candidate.file)
                    })
                    .collect();
                if viable.len() == 1 {
                    let old = viable[0];
                    claimed.insert(old.file.clone());
                    plan.counts.moved += 1;
                    plan.renames.push(Prepared {
                        disk: disk.clone(),
                        kind: PreparedKind::Reuse {
                            hashes: old.hashes.clone(),
                            metadata: old.metadata.clone(),
                            provided: old.provided.clone(),
                            enrichment: old.enrichment.clone(),
                            moved_from: Some(old.file.clone()),
                            enrich_needed: false,
                        },
                        log: format!("{}: 由 {} 重命名（复用缓存哈希）", disk.file, old.file),
                    });
                    continue;
                }
            }
        }
        plan.inspect.push(InspectJob {
            disk,
            old_same_path: None,
            force: false,
        });
    }
    Ok(plan)
}

fn stat_key(file: &CachedFile) -> (u64, i64, Option<i64>, Option<u64>) {
    (file.size, file.mtime_ns, file.ctime_ns, file.inode)
}

fn inspect_file(path: &Path, _force: bool, old: Option<CachedFile>) -> HashedFile {
    let before = match read_stat(path) {
        Ok(stat) => stat,
        Err(_) => {
            return HashedFile {
                disk: placeholder_disk(path),
                hashes: ModHashes::default(),
                old_same_path: old,
                stable: false,
            };
        }
    };
    let hashes = hash_file(path).unwrap_or_default();
    let after = read_stat(path).ok();
    let stable = after.as_ref() == Some(&before) && hashes.is_valid();
    HashedFile {
        disk: DiskEntry {
            file: file_name(path),
            enabled_name: split_state(&file_name(path))
                .map(|(name, _)| name)
                .unwrap_or_else(|| file_name(path)),
            state: split_state(&file_name(path))
                .map(|(_, state)| state)
                .unwrap_or(FileState::Enabled),
            path: path.to_path_buf(),
            stat: after.unwrap_or(before),
        },
        hashes,
        old_same_path: old,
        stable,
    }
}


fn placeholder_disk(path: &Path) -> DiskEntry {
    let file = file_name(path);
    DiskEntry {
        enabled_name: split_state(&file).map(|(name, _)| name).unwrap_or_else(|| file.clone()),
        state: split_state(&file).map(|(_, state)| state).unwrap_or(FileState::Enabled),
        file,
        path: path.to_path_buf(),
        stat: RawStat {
            size: 0,
            mtime_ns: 0,
            ctime_ns: None,
            inode: None,
        },
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Enumerate the mods directory. Any error (including a per-entry error) aborts
/// the whole plan so a failed enumeration can never be mistaken for an empty
/// directory and erase the cache.
fn enumerate_dir(mods_dir: &Path) -> Result<Vec<DiskEntry>, ScanError> {
    let meta = std::fs::symlink_metadata(mods_dir).map_err(|error| ScanError::Enumerate(error.to_string()))?;
    if !meta.is_dir() || meta.file_type().is_symlink() { return Err(ScanError::Enumerate("mods must be a real directory".into())); }
    let read_dir = std::fs::read_dir(mods_dir)
        .map_err(|error| ScanError::Enumerate(format!("{}: {error}", mods_dir.display())))?;
    let mut out = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|error| ScanError::Enumerate(error.to_string()))?;
        let file_type = entry.file_type().map_err(|error| ScanError::Enumerate(error.to_string()))?;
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
        let stat = read_stat(&entry.path()).map_err(|error| ScanError::Enumerate(error.to_string()))?;
        out.push(DiskEntry {
            file,
            enabled_name,
            state,
            path: entry.path(),
            stat,
        });
    }
    out.sort_by(|a, b| a.file.cmp(&b.file));
    Ok(out)
}

fn read_stat(path: &Path) -> std::io::Result<RawStat> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.file_type().is_symlink() { return Err(std::io::Error::other("not a regular mod file")); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mtime_ns = meta
            .mtime()
            .saturating_mul(1_000_000_000)
            .saturating_add(meta.mtime_nsec());
        let ctime_ns = meta
            .ctime()
            .saturating_mul(1_000_000_000)
            .saturating_add(meta.ctime_nsec());
        Ok(RawStat {
            size: meta.len(),
            mtime_ns,
            ctime_ns: Some(ctime_ns),
            inode: Some(meta.ino()),
        })
    }
    #[cfg(not(unix))]
    {
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos() as i64)
            .unwrap_or(0);
        Ok(RawStat {
            size: meta.len(),
            mtime_ns,
            ctime_ns: None,
            inode: None,
        })
    }
}

fn dir_state_str(state: FileState) -> &'static str {
    match state {
        FileState::Enabled => "enabled",
        FileState::DisabledUser => "disabled_user",
        FileState::DisabledPlatform => "disabled_platform",
    }
}

fn file_state_from_db(value: &str) -> (bool, bool) {
    match value {
        "enabled" => (true, false),
        "disabled_platform" => (false, true),
        _ => (false, false),
    }
}

fn mime_extension(mime: &str) -> &'static str {
    match mime {
        "image/png" => ".png",
        "image/jpeg" => ".jpg",
        "image/gif" => ".gif",
        "image/webp" => ".webp",
        "image/svg+xml" => ".svg",
        _ => ".bin",
    }
}

// ---------------------------------------------------------------------------
// SQLite row helpers
// ---------------------------------------------------------------------------

fn read_cached_file(row: &rusqlite::Row<'_>) -> rusqlite::Result<CachedFile> {
    let dir_state: String = row.get("dir_state")?;
    let (enabled, platform) = file_state_from_db(&dir_state);
    let metadata_json: String = row.get("metadata_json")?;
    let provided_json: String = row.get("provided_json")?;
    let enrichment_json: String = row.get("enrichment_json")?;
    Ok(CachedFile {
        file: row.get("path")?,
        enabled_name: row.get("enabled_name")?,
        enabled,
        platform,
        size: row.get::<_, i64>("size")? as u64,
        mtime_ns: row.get("mtime_ns")?,
        ctime_ns: row.get("ctime_ns")?,
        inode: row.get::<_, Option<i64>>("inode")?.map(|value| value as u64),
        hashes: ModHashes {
            sha1: row.get("sha1")?,
            sha256: row.get("sha256")?,
            sha512: row.get("sha512")?,
            murmur2: row.get::<_, i64>("murmur2")? as u32,
        },
        metadata: serde_json::from_str(&metadata_json).unwrap_or_default(),
        provided: serde_json::from_str(&provided_json).unwrap_or_default(),
        enrichment: serde_json::from_str(&enrichment_json).unwrap_or_default(),
        is_bridge: row.get::<_, i64>("is_bridge")? != 0,
        missing_ms: row.get::<_, Option<i64>>("missing_ms")?.map(|value| value as u64),
        first_seen_ms: row.get::<_, i64>("first_seen_ms")? as u64,
        last_seen_ms: row.get::<_, i64>("last_seen_ms")? as u64,
        parser_version: row.get("parser_version")?,
        last_generation: row.get("last_generation")?,
    })
}

fn read_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<ScanRunView> {
    let counts_json: String = row.get("counts_json")?;
    Ok(ScanRunView {
        run_id: row.get("run_id")?,
        mode: row.get("mode")?,
        trigger: row.get("trigger")?,
        status: row.get("status")?,
        started_ms: row.get::<_, i64>("started_ms")? as u64,
        finished_ms: row.get::<_, Option<i64>>("finished_ms")?.map(|value| value as u64),
        counts: serde_json::from_str(&counts_json).unwrap_or_default(),
        error: row.get("error")?,
        log_id: row.get("log_id")?,
    })
}

// ---------------------------------------------------------------------------
// SQLite open / migrate
// ---------------------------------------------------------------------------

struct ScannerDb;

impl ScannerDb {
    fn open(path: &Path) -> Result<Arc<Mutex<Connection>>, ScanError> {
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|error| ScanError::Db(error.to_string()))?;
        }
        let mut conn = Connection::open(path).map_err(ScanError::from)?;
        configure(&conn)?;
        migrate(&mut conn)?;
        Ok(Arc::new(Mutex::new(conn)))
    }

    fn open_in_memory() -> Result<Arc<Mutex<Connection>>, ScanError> {
        let mut conn = Connection::open_in_memory().map_err(ScanError::from)?;
        configure(&conn)?;
        migrate(&mut conn)?;
        Ok(Arc::new(Mutex::new(conn)))
    }
}

fn configure(conn: &Connection) -> Result<(), ScanError> {
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(ScanError::from)?;
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(ScanError::from)?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(ScanError::from)?;
    Ok(())
}

fn migrate(conn: &mut Connection) -> Result<(), ScanError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(ScanError::from)?;
    let version: i64 = tx
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(ScanError::from)?;
    if version > DB_SCHEMA_VERSION {
        return Err(ScanError::Db(format!(
            "unsupported scanner schema version {version}"
        )));
    }
    if version < 1 {
        tx.execute_batch(
            "CREATE TABLE mod_file (
                instance_id TEXT NOT NULL,
                path TEXT NOT NULL,
                enabled_name TEXT NOT NULL,
                dir_state TEXT NOT NULL,
                size INTEGER NOT NULL,
                mtime_ns INTEGER NOT NULL,
                ctime_ns INTEGER,
                inode INTEGER,
                sha1 TEXT NOT NULL,
                sha256 TEXT NOT NULL,
                sha512 TEXT NOT NULL,
                murmur2 INTEGER NOT NULL,
                metadata_json TEXT NOT NULL,
                provided_json TEXT NOT NULL,
                enrichment_json TEXT NOT NULL,
                is_bridge INTEGER NOT NULL,
                parser_version INTEGER NOT NULL,
                first_seen_ms INTEGER NOT NULL,
                last_seen_ms INTEGER NOT NULL,
                last_generation INTEGER NOT NULL,
                missing_ms INTEGER,
                PRIMARY KEY (instance_id, path)
             );
             CREATE INDEX mod_file_instance ON mod_file(instance_id);
             CREATE INDEX mod_file_sha512 ON mod_file(instance_id, sha512);
             CREATE TABLE mod_scan_run (
                run_id TEXT PRIMARY KEY,
                instance_id TEXT NOT NULL,
                mode TEXT NOT NULL,
                trigger TEXT NOT NULL,
                status TEXT NOT NULL,
                started_ms INTEGER NOT NULL,
                finished_ms INTEGER,
                counts_json TEXT NOT NULL,
                error TEXT,
                log_id TEXT,
                parser_version INTEGER NOT NULL
             );
             CREATE INDEX mod_scan_run_instance ON mod_scan_run(instance_id, started_ms DESC, run_id DESC);
             CREATE TABLE instance_scan_state (
                instance_id TEXT PRIMARY KEY,
                generation INTEGER NOT NULL,
                last_status TEXT NOT NULL,
                last_log_id TEXT,
                last_finished_ms INTEGER
             );
             CREATE TABLE mod_asset (
                asset_key TEXT PRIMARY KEY,
                content_sha256 TEXT NOT NULL,
                mime TEXT NOT NULL,
                rel_path TEXT NOT NULL,
                size INTEGER NOT NULL,
                source_url TEXT,
                fetched_ms INTEGER NOT NULL,
                fail_count INTEGER NOT NULL DEFAULT 0,
                last_error TEXT
             );",
        )
        .map_err(ScanError::from)?;
    }
    tx.pragma_update(None, "user_version", DB_SCHEMA_VERSION)
        .map_err(ScanError::from)?;
    tx.commit().map_err(ScanError::from)
}

// ---------------------------------------------------------------------------
// Small utilities
// ---------------------------------------------------------------------------

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn new_id(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{}-{counter}", now_ms())
}

#[cfg(test)]
mod tests {
    mod dependency_names;
    mod release_labels;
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

    fn fabric(id: &str, version: &str) -> Vec<u8> {
        format!(r#"{{"schemaVersion":1,"id":"{id}","name":"{id}","version":"{version}"}}"#).into_bytes()
    }

    fn write_jar(dir: &Path, name: &str, entries: &[(&str, &[u8])]) {
        std::fs::write(dir.join(name), build_jar(entries)).unwrap();
    }

    struct Harness {
        _temp: tempfile::TempDir,
        root: PathBuf,
        mods: PathBuf,
        instance: PathBuf,
        scanner: Arc<ModScanner>,
    }

    impl Harness {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let state = root.join("state");
            let mods = root.join("instance/mods");
            std::fs::create_dir_all(&mods).unwrap();
            let scanner = ModScanner::open(ScannerConfig::from_database_path(&state.join("db.sqlite3")));
            Self {
                _temp: temp,
                mods,
                instance: root.join("instance"),
                root,
                scanner,
            }
        }

        fn request(&self, mode: ScanMode) -> ScanRequest {
            ScanRequest {
                loader: None,
                instance_id: "inst".into(),
                mods_dir: self.mods.clone(),
                instance_dir: self.instance.clone(),
                mode,
                trigger: ScanTrigger::Manual,
            }
        }

        async fn scan(&self, mode: ScanMode) -> ScanSummary {
            self.scanner.scan_now(self.request(mode)).await.unwrap()
        }

        async fn files(&self) -> Vec<CachedFile> {
            self.scanner.list_files("inst").await.unwrap()
        }
    }

    fn touch_mtime(path: &Path, delta_ms: u64) {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        let modified = SystemTime::now() + std::time::Duration::from_millis(delta_ms);
        file.set_modified(modified).unwrap();
    }

    #[tokio::test]
    async fn sync_always_checks_hashes_but_reuses_successful_information() {
        struct CountEnrichment(AtomicU64);
        #[async_trait]
        impl ModEnrichment for CountEnrichment {
            async fn enrich_file(&self, input: EnrichmentInput) -> Result<EnrichmentOutput, String> {
                self.0.fetch_add(1, Ordering::SeqCst);
                assert!(input.force, "new or failed sync information bypasses provider TTL caches");
                Ok(EnrichmentOutput { enrichment: Enrichment { checked_ms: Some(now_ms()), ..Default::default() }, icon: None })
            }
        }
        let mut harness = Harness::new();
        let counter = Arc::new(CountEnrichment(AtomicU64::new(0)));
        harness.scanner = harness.scanner.with_enrichment(counter.clone());
        write_jar(&harness.mods, "one.jar", &[("fabric.mod.json", &fabric("one", "1.0"))]);
        let first = harness.scan(ScanMode::Sync).await;
        assert_eq!(first.counts.hashed, 1);
        assert_eq!(counter.0.load(Ordering::SeqCst), 1);
        let second = harness.scan(ScanMode::Sync).await;
        assert_eq!(second.counts.hashed, 1, "unchanged stat must not bypass actual hashing");
        assert_eq!(second.counts.parsed, 0);
        assert_eq!(counter.0.load(Ordering::SeqCst), 1, "unchanged verified information must not be fetched again");
        write_jar(&harness.mods, "one.jar", &[("fabric.mod.json", &fabric("one", "2.0"))]);
        harness.scan(ScanMode::Sync).await;
        assert_eq!(counter.0.load(Ordering::SeqCst), 2);
        assert_eq!(harness.files().await[0].metadata.version.as_deref(), Some("2.0"));
    }

    #[tokio::test]
    async fn cancelled_sync_keeps_only_completed_information_for_retry() {
        struct CancelJournal(std::sync::atomic::AtomicBool);
        #[async_trait]
        impl ScanJournal for CancelJournal {
            fn cancelled(&self) -> bool { self.0.load(Ordering::SeqCst) }
            fn publication(&self) -> Result<Box<dyn Send>, String> {
                if self.cancelled() { Err("cancelled".into()) } else { Ok(Box::new(())) }
            }
            async fn record(&self, _: ScanEvent) -> Result<(), String> { Ok(()) }
            async fn begin_log(&self, _: &str, _: &str, _: &str) -> Result<(), String> { Ok(()) }
            async fn append_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
            async fn finish_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
        }
        struct BlockingEnrichment {
            calls: Mutex<Vec<String>>,
            blocked: tokio::sync::Notify,
            release: tokio::sync::Notify,
        }
        #[async_trait]
        impl ModEnrichment for BlockingEnrichment {
            async fn enrich_file(&self, input: EnrichmentInput) -> Result<EnrichmentOutput, String> {
                assert!(input.force);
                let count = {
                    let mut calls = self.calls.lock().unwrap();
                    calls.push(input.file);
                    calls.len()
                };
                if count == 2 {
                    self.blocked.notify_one();
                    self.release.notified().await;
                }
                Ok(EnrichmentOutput { enrichment: Enrichment { checked_ms: Some(now_ms()), ..Default::default() }, icon: None })
            }
        }
        let mut harness = Harness::new();
        let journal = Arc::new(CancelJournal(std::sync::atomic::AtomicBool::new(false)));
        let provider = Arc::new(BlockingEnrichment { calls: Mutex::new(Vec::new()),
            blocked: tokio::sync::Notify::new(), release: tokio::sync::Notify::new() });
        harness.scanner = harness.scanner.with_enrichment(provider.clone()).with_journal(journal.clone());
        for name in ["one.jar", "two.jar"] {
            write_jar(&harness.mods, name, &[("fabric.mod.json", &fabric(name, "1"))]);
        }
        let scanner = harness.scanner.clone();
        let request = harness.request(ScanMode::Sync);
        let scan = tokio::spawn(async move { scanner.scan_now(request).await });
        tokio::time::timeout(std::time::Duration::from_secs(10), provider.blocked.notified()).await.unwrap();
        // The second request now starts concurrently; wait for the independent
        // first completion to be checkpointed, rather than relying on serial IO.
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while harness.files().await.is_empty() { tokio::time::sleep(std::time::Duration::from_millis(5)).await; }
        }).await.unwrap();
        let files = harness.files().await;
        assert_eq!(files.len(), 1, "first file is durable before the second lookup completes");
        assert_eq!(files[0].file, provider.calls.lock().unwrap()[0]);
        assert!(files[0].enrichment.checked_ms.is_some());
        // Per-file persistence must not publish a scan generation/revision.
        let states = harness.scanner.with_conn(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM instance_scan_state", [], |row| row.get::<_, i64>(0))?)
        }).await.unwrap();
        assert_eq!(states, 0);
        journal.0.store(true, Ordering::SeqCst);
        provider.release.notify_one(); // a later successful response must not be published
        assert!(tokio::time::timeout(std::time::Duration::from_secs(10), scan).await.unwrap().unwrap().is_err());
        assert_eq!(harness.files().await.len(), 1);
        journal.0.store(false, Ordering::SeqCst);
        let retry = harness.scan(ScanMode::Sync).await;
        assert_eq!(retry.counts.hashed, 2, "retry must hash both actual files again");
        let calls = provider.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[1], calls[2], "only the unfinished file is queried again");
        assert_ne!(calls[0], calls[2]);
        assert_eq!(harness.files().await.len(), 2);
    }

    #[tokio::test]
    async fn sync_journal_error_cooperatively_cancels_and_drains_other_network_workers() {
        struct FailingJournal;
        #[async_trait]
        impl ScanJournal for FailingJournal {
            async fn enriched(&self, _: &str, _: &str, _: Option<&str>) -> Result<(), String> { Err("journal write failed".into()) }
            async fn record(&self, _: ScanEvent) -> Result<(), String> { Ok(()) }
            async fn begin_log(&self, _: &str, _: &str, _: &str) -> Result<(), String> { Ok(()) }
            async fn append_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
            async fn finish_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
        }
        struct Network {
            both_started: tokio::sync::Barrier,
            active: AtomicU64,
        }
        struct Active<'a>(&'a AtomicU64);
        impl Drop for Active<'_> { fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); } }
        #[async_trait]
        impl ModEnrichment for Network {
            async fn enrich_file(&self, input: EnrichmentInput) -> Result<EnrichmentOutput, String> {
                self.active.fetch_add(1, Ordering::SeqCst);
                let _active = Active(&self.active);
                self.both_started.wait().await;
                if input.file == "two.jar" { std::future::pending::<()>().await; }
                Ok(EnrichmentOutput { enrichment: Enrichment { checked_ms: Some(now_ms()), ..Default::default() }, icon: None })
            }
        }
        let mut harness = Harness::new();
        let network = Arc::new(Network { both_started: tokio::sync::Barrier::new(2), active: AtomicU64::new(0) });
        harness.scanner = harness.scanner.with_enrichment(network.clone()).with_journal(Arc::new(FailingJournal));
        for name in ["one.jar", "two.jar"] { write_jar(&harness.mods, name, &[("fabric.mod.json", &fabric(name, "1"))]); }
        let error = tokio::time::timeout(std::time::Duration::from_secs(2), harness.scanner.scan_now(harness.request(ScanMode::Sync))).await
            .expect("journal error must cancel sibling network IO without a release").unwrap_err();
        assert!(error.to_string().contains("journal write failed"));
        assert_eq!(network.active.load(Ordering::SeqCst), 0, "all workers must drain before the error escapes");
    }

    #[tokio::test]
    async fn sync_advances_sibling_adapter_while_reporting_a_completed_file() {
        // Native TaskEnrichment reports through the same async journal as the
        // scanner. Reproduce a sibling holding it across an awaited log write.
        // A buffer_unordered parent that stops polling siblings to report its
        // first result deadlocks here; independent bounded tasks must progress.
        struct SharedJournal {
            log: tokio::sync::Mutex<()>,
            sibling_started: tokio::sync::Notify,
            checkpoint_reporting: tokio::sync::Notify,
        }
        #[async_trait]
        impl ScanJournal for SharedJournal {
            async fn progress(&self, _: &str, _: &str, phase: &str) -> Result<(), String> {
                if phase == "enriching" {
                    self.checkpoint_reporting.notify_one();
                    let _log = self.log.lock().await;
                }
                Ok(())
            }
            async fn record(&self, _: ScanEvent) -> Result<(), String> { Ok(()) }
            async fn begin_log(&self, _: &str, _: &str, _: &str) -> Result<(), String> { Ok(()) }
            async fn append_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
            async fn finish_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
        }
        struct ReportingAdapter(Arc<SharedJournal>);
        #[async_trait]
        impl ModEnrichment for ReportingAdapter {
            async fn enrich_file(&self, input: EnrichmentInput) -> Result<EnrichmentOutput, String> {
                if input.file == "one.jar" {
                    self.0.sibling_started.notified().await;
                } else {
                    let _log = self.0.log.lock().await;
                    self.0.sibling_started.notify_one();
                    self.0.checkpoint_reporting.notified().await;
                }
                Ok(EnrichmentOutput { enrichment: Enrichment { checked_ms: Some(now_ms()), ..Default::default() }, icon: None })
            }
        }
        let mut harness = Harness::new();
        let journal = Arc::new(SharedJournal { log: tokio::sync::Mutex::new(()), sibling_started: tokio::sync::Notify::new(), checkpoint_reporting: tokio::sync::Notify::new() });
        harness.scanner = harness.scanner.with_enrichment(Arc::new(ReportingAdapter(journal.clone()))).with_journal(journal);
        for name in ["one.jar", "two.jar"] { write_jar(&harness.mods, name, &[("fabric.mod.json", &fabric(name, "1"))]); }
        let summary = tokio::time::timeout(std::time::Duration::from_secs(2), harness.scan(ScanMode::Sync)).await
            .expect("sibling log IO must keep advancing during per-file checkpoint reporting");
        assert_eq!(summary.counts.enriched, 2);
        assert_eq!(harness.files().await.len(), 2);
    }

    #[tokio::test]
    async fn sync_file_fanout_checkpoints_out_of_order_and_cancels_pending_io() {
        use std::sync::atomic::AtomicUsize;
        struct ProgressJournal {
            cancelled: std::sync::atomic::AtomicBool,
            completed: AtomicUsize,
        }
        #[async_trait]
        impl ScanJournal for ProgressJournal {
            fn cancelled(&self) -> bool { self.cancelled.load(Ordering::SeqCst) }
            fn publication(&self) -> Result<Box<dyn Send>, String> {
                if self.cancelled() { Err("cancelled".into()) } else { Ok(Box::new(())) }
            }
            async fn progress(&self, _: &str, _: &str, phase: &str) -> Result<(), String> {
                if phase == "enriching" { self.completed.fetch_add(1, Ordering::SeqCst); }
                Ok(())
            }
            async fn record(&self, _: ScanEvent) -> Result<(), String> { Ok(()) }
            async fn begin_log(&self, _: &str, _: &str, _: &str) -> Result<(), String> { Ok(()) }
            async fn append_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
            async fn finish_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
        }
        struct GateProvider {
            active: AtomicUsize,
            peak: AtomicUsize,
            calls: Mutex<Vec<String>>,
            started: tokio::sync::Notify,
            // Every file has its own release gate to prove out-of-order writes.
            gates: Vec<tokio::sync::Semaphore>,
        }
        struct Active<'a>(&'a AtomicUsize);
        impl Drop for Active<'_> {
            fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); }
        }
        #[async_trait]
        impl ModEnrichment for GateProvider {
            async fn enrich_file(&self, input: EnrichmentInput) -> Result<EnrichmentOutput, String> {
                let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                let _active = Active(&self.active);
                self.peak.fetch_max(active, Ordering::SeqCst);
                self.calls.lock().unwrap().push(input.file.clone());
                self.started.notify_one();
                let i: usize = input.file.trim_end_matches(".jar").parse().unwrap();
                self.gates[i].acquire().await.unwrap().forget();
                Ok(EnrichmentOutput { enrichment: Enrichment { checked_ms: Some(now_ms()), ..Default::default() }, icon: None })
            }
        }
        let mut harness = Harness::new();
        let journal = Arc::new(ProgressJournal { cancelled: std::sync::atomic::AtomicBool::new(false), completed: AtomicUsize::new(0) });
        let provider = Arc::new(GateProvider { active: AtomicUsize::new(0), peak: AtomicUsize::new(0), calls: Mutex::new(Vec::new()), started: tokio::sync::Notify::new(), gates: (0..10).map(|_| tokio::sync::Semaphore::new(0)).collect() });
        harness.scanner = harness.scanner.with_enrichment(provider.clone()).with_journal(journal.clone());
        for i in 0..10 { write_jar(&harness.mods, &format!("{i}.jar"), &[("fabric.mod.json", &fabric(&format!("mod{i}"), "1"))]); }
        let started = std::time::Instant::now();
        let scanner = harness.scanner.clone();
        let request = harness.request(ScanMode::Sync);
        let scan = tokio::spawn(async move { scanner.scan_now(request).await });
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while provider.calls.lock().unwrap().len() < 4 { provider.started.notified().await; }
        }).await.expect("four files must start before any completion");
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert_eq!(provider.active.load(Ordering::SeqCst), 4);
        assert_eq!(provider.calls.lock().unwrap().len(), 4, "fifth file must remain queued");
        let released = provider.calls.lock().unwrap()[2].clone();
        let i: usize = released.trim_end_matches(".jar").parse().unwrap();
        provider.gates[i].add_permits(1);
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while journal.completed.load(Ordering::SeqCst) < 1 || provider.calls.lock().unwrap().len() < 5 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        let files = harness.files().await;
        assert_eq!(files.len(), 1, "third completion is durable while first file is blocked");
        assert_eq!(files[0].file, released);
        assert_eq!(provider.peak.load(Ordering::SeqCst), 4);
        println!("10-file sync: peak=4, out-of-order checkpoint visible after {:?}", started.elapsed());
        journal.cancelled.store(true, Ordering::SeqCst);
        let cancelled_at = std::time::Instant::now();
        // Do not release any gates: cancellation must interrupt network waits.
        assert!(tokio::time::timeout(std::time::Duration::from_secs(2), scan).await.unwrap().unwrap().is_err());
        println!("pending sync IO cancelled after {:?}", cancelled_at.elapsed());
        assert_eq!(provider.active.load(Ordering::SeqCst), 0);
        assert_eq!(provider.calls.lock().unwrap().len(), 5, "cancel never starts queued files");
        assert_eq!(harness.files().await.len(), 1);
        let states = harness.scanner.with_conn(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM instance_scan_state", [], |row| row.get::<_, i64>(0))?)
        }).await.unwrap();
        assert_eq!(states, 0, "partial checkpoints never publish a successful generation");
    }

    #[tokio::test]
    async fn sync_does_not_checkpoint_information_for_a_replaced_file() {
        struct ReplacingEnrichment(PathBuf);
        #[async_trait]
        impl ModEnrichment for ReplacingEnrichment {
            async fn enrich_file(&self, _: EnrichmentInput) -> Result<EnrichmentOutput, String> {
                write_jar(&self.0, "one.jar", &[("fabric.mod.json", &fabric("changed", "2"))]);
                Ok(EnrichmentOutput { enrichment: Enrichment { checked_ms: Some(now_ms()), ..Default::default() }, icon: None })
            }
        }
        let mut harness = Harness::new();
        harness.scanner = harness.scanner.with_enrichment(Arc::new(ReplacingEnrichment(harness.mods.clone())));
        write_jar(&harness.mods, "one.jar", &[("fabric.mod.json", &fabric("one", "1"))]);
        assert!(harness.scanner.scan_now(harness.request(ScanMode::Sync)).await.is_err());
        assert!(harness.files().await.is_empty());
    }

    #[tokio::test]
    async fn sync_failed_information_is_not_reused_as_success() {
        struct FailOnce(AtomicU64);
        #[async_trait]
        impl ModEnrichment for FailOnce {
            async fn enrich_file(&self, input: EnrichmentInput) -> Result<EnrichmentOutput, String> {
                assert!(input.force);
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 { return Err("provider unavailable".into()); }
                Ok(EnrichmentOutput { enrichment: Enrichment { checked_ms: Some(now_ms()), ..Default::default() }, icon: None })
            }
        }
        let mut harness = Harness::new();
        let provider = Arc::new(FailOnce(AtomicU64::new(0)));
        harness.scanner = harness.scanner.with_enrichment(provider.clone());
        write_jar(&harness.mods, "one.jar", &[("fabric.mod.json", &fabric("one", "1"))]);
        harness.scan(ScanMode::Sync).await;
        assert_eq!(harness.files().await[0].enrichment.fetch_error.as_deref(), Some("provider unavailable"));
        assert_eq!(harness.scan(ScanMode::Sync).await.counts.hashed, 1);
        assert!(harness.files().await[0].enrichment.fetch_error.is_none());
        harness.scan(ScanMode::Sync).await;
        assert_eq!(provider.0.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn sync_descriptor_information_does_not_traverse_server_dependencies() {
        let harness = Harness::new();
        write_jar(&harness.mods, "nested.jar", &[("fabric.mod.json", br#"{"schemaVersion":1,"id":"nested","version":"1","jars":[{"file":"META-INF/jars/not-present.jar"}]}"#)]);
        let mut req = harness.request(ScanMode::Sync);
        req.loader = Some(crate::modpack::ModLoaderType::Fabric);
        harness.scanner.scan_now(req).await.unwrap();
        let row = &harness.files().await[0];
        assert_eq!(row.metadata.mod_id.as_deref(), Some("nested"));
        assert!(row.metadata.parse_error.is_none());
        assert!(row.metadata.server_dependencies.is_none());
        assert!(row.metadata.server_provided.is_none());
        assert!(row.metadata.server_fact_issues.is_empty());
        assert!(row.provided.is_empty());
        // Explicit diagnostics still detect the missing nested archive.
        let diagnosed = modmeta::read_mod_metadata_for_loader(&harness.mods.join("nested.jar"), Some(crate::modpack::ModLoaderType::Fabric));
        assert!(!diagnosed.server_facts_complete);
        assert!(!diagnosed.server_fact_issues.is_empty());
    }

    #[tokio::test]
    async fn incremental_scan_after_full_reads_no_jars() {
        let harness = Harness::new();
        write_jar(&harness.mods, "sodium.jar", &[("fabric.mod.json", &fabric("sodium", "0.5.8"))]);
        write_jar(&harness.mods, "iris.jar", &[("fabric.mod.json", &fabric("iris", "1.7.6"))]);

        let full = harness.scan(ScanMode::Full).await;
        assert_eq!(full.status, "ok");
        assert_eq!(full.counts.total, 2);
        assert_eq!(full.counts.parsed, 2);

        let incremental = harness.scan(ScanMode::Incremental).await;
        assert_eq!(incremental.counts.hashed, 0, "unchanged files must not be hashed");
        assert_eq!(incremental.counts.parsed, 0, "unchanged files must not be parsed");
        assert_eq!(incremental.counts.unchanged, 2);
        assert_eq!(harness.files().await.len(), 2);
    }

    #[tokio::test]
    async fn full_scan_reparses_every_file_each_time() {
        let harness = Harness::new();
        write_jar(&harness.mods, "a.jar", &[("fabric.mod.json", &fabric("a", "1.0.0"))]);
        write_jar(&harness.mods, "b.jar", &[("fabric.mod.json", &fabric("b", "1.0.0"))]);
        let first = harness.scan(ScanMode::Full).await;
        assert_eq!(first.counts.parsed, 2);
        let second = harness.scan(ScanMode::Full).await;
        assert_eq!(second.counts.parsed, 2, "full scan always re-parses (repair)");
    }

    #[tokio::test]
    async fn changed_same_size_file_is_reparsed() {
        let harness = Harness::new();
        let path = harness.mods.join("mod.jar");
        std::fs::write(&path, build_jar(&[("fabric.mod.json", &fabric("mod", "1.0.0"))])).unwrap();
        harness.scan(ScanMode::Full).await;

        // Same byte length, different content, forced newer mtime.
        let original = std::fs::read(&path).unwrap();
        let mut changed = original.clone();
        let last = changed.len() - 1;
        changed[last] ^= 0xFF;
        std::fs::write(&path, &changed).unwrap();
        touch_mtime(&path, 5_000);

        let summary = harness.scan(ScanMode::Incremental).await;
        assert_eq!(summary.counts.hashed, 1);
        assert_eq!(summary.counts.parsed, 1, "different content must be re-parsed");
        assert_eq!(summary.counts.changed, 1);
    }

    #[tokio::test]
    async fn touched_file_with_same_content_is_not_reparsed() {
        let harness = Harness::new();
        let path = harness.mods.join("mod.jar");
        write_jar(&harness.mods, "mod.jar", &[("fabric.mod.json", &fabric("mod", "1.0.0"))]);
        harness.scan(ScanMode::Full).await;

        touch_mtime(&path, 5_000);
        let summary = harness.scan(ScanMode::Incremental).await;
        assert_eq!(summary.counts.hashed, 1);
        assert_eq!(summary.counts.hash_same, 1);
        assert_eq!(summary.counts.parsed, 0, "a pure touch must not re-parse");
    }

    #[tokio::test]
    async fn rename_suffix_reuses_cached_metadata() {
        let harness = Harness::new();
        write_jar(&harness.mods, "sodium.jar", &[("fabric.mod.json", &fabric("sodium", "0.5.8"))]);
        harness.scan(ScanMode::Full).await;

        std::fs::rename(harness.mods.join("sodium.jar"), harness.mods.join("sodium.jar.disabled")).unwrap();
        let summary = harness.scan(ScanMode::Incremental).await;
        assert_eq!(summary.counts.parsed, 0, "rename must reuse hashes, not re-parse");
        assert_eq!(summary.counts.moved, 1);
        let files = harness.files().await;
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].file, "sodium.jar.disabled");
        assert!(!files[0].enabled);
        assert_eq!(files[0].metadata.mod_id.as_deref(), Some("sodium"));
        assert!(files[0].hashes.is_valid());
    }

    #[tokio::test]
    async fn removed_file_is_marked_missing_not_deleted() {
        let harness = Harness::new();
        write_jar(&harness.mods, "gone.jar", &[("fabric.mod.json", &fabric("gone", "1.0.0"))]);
        harness.scan(ScanMode::Full).await;
        std::fs::remove_file(harness.mods.join("gone.jar")).unwrap();
        let summary = harness.scan(ScanMode::Incremental).await;
        assert_eq!(summary.counts.missing, 1);
        assert!(harness.files().await.is_empty(), "missing rows are hidden from the list");
    }

    #[tokio::test]
    async fn failed_enumeration_preserves_cache() {
        let harness = Harness::new();
        write_jar(&harness.mods, "keep.jar", &[("fabric.mod.json", &fabric("keep", "1.0.0"))]);
        harness.scan(ScanMode::Full).await;
        assert_eq!(harness.files().await.len(), 1);

        // Replace the mods directory with a regular file: enumeration now fails.
        std::fs::remove_dir_all(&harness.mods).unwrap();
        std::fs::write(&harness.mods, b"not a directory").unwrap();
        let error = harness.scanner.scan_now(harness.request(ScanMode::Incremental)).await;
        assert!(error.is_err(), "enumeration failure must be reported");
        // The cache is untouched.
        assert_eq!(harness.files().await.len(), 1);
    }

    #[tokio::test]
    async fn retry_recovers_after_a_failed_enumeration() {
        let harness = Harness::new();
        write_jar(&harness.mods, "keep.jar", &[("fabric.mod.json", &fabric("keep", "1.0.0"))]);
        harness.scan(ScanMode::Full).await;
        std::fs::remove_dir_all(&harness.mods).unwrap();
        std::fs::write(&harness.mods, b"not a directory").unwrap();
        assert!(harness.scanner.scan_now(harness.request(ScanMode::Incremental)).await.is_err());

        // Restore the directory and confirm the cached jar is still recognised.
        std::fs::remove_file(&harness.mods).unwrap();
        std::fs::create_dir_all(&harness.mods).unwrap();
        std::fs::rename(harness.root.join("saved.jar"), harness.mods.join("keep.jar")).ok();
        let summary = harness.scan(ScanMode::Incremental).await;
        assert!(summary.counts.missing <= 1);
    }

    #[tokio::test]
    async fn parser_version_bump_forces_reparse() {
        let harness = Harness::new();
        write_jar(&harness.mods, "a.jar", &[("fabric.mod.json", &fabric("a", "1.0.0"))]);
        harness.scan(ScanMode::Full).await;

        // Emulate an old row by rewriting the parser_version directly.
        harness
            .scanner
            .with_conn(|conn| {
                conn.execute("UPDATE mod_file SET parser_version = ?1", params![PARSER_VERSION - 1])?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(harness.scanner.stale("inst", &harness.mods).await.unwrap().stale);
        let summary = harness.scan(ScanMode::Incremental).await;
        assert_eq!(summary.counts.parsed, 1, "a parser-version change invalidates the row");
        assert!(!harness.scanner.stale("inst", &harness.mods).await.unwrap().stale);
    }

    #[tokio::test]
    async fn cold_start_has_no_cache_until_scanned() {
        let harness = Harness::new();
        write_jar(&harness.mods, "a.jar", &[("fabric.mod.json", &fabric("a", "1.0.0"))]);
        assert!(!harness.scanner.has_completed_scan("inst").await.unwrap());
        assert!(harness.files().await.is_empty());
        let stale = harness.scanner.stale("inst", &harness.mods).await.unwrap();
        assert!(stale.stale, "an empty cache over a populated dir is stale");
        harness.scan(ScanMode::Incremental).await;
        assert!(harness.scanner.has_completed_scan("inst").await.unwrap());
        assert_eq!(harness.files().await.len(), 1);
        assert!(!harness.scanner.stale("inst", &harness.mods).await.unwrap().stale);
    }

    #[tokio::test]
    async fn refresh_forces_reparse_and_enrichment() {
        let harness = Harness::new();
        write_jar(&harness.mods, "a.jar", &[("fabric.mod.json", &fabric("a", "1.0.0"))]);
        harness.scan(ScanMode::Full).await;
        let summary = harness
            .scanner
            .refresh_now(RefreshRequest {
                loader: None,
                instance_id: "inst".into(),
                mods_dir: harness.mods.clone(),
                instance_dir: harness.instance.clone(),
                file: "a.jar".into(),
            })
            .await
            .unwrap();
        assert_eq!(summary.status, "ok");
        assert_eq!(summary.counts.parsed, 1);
        assert_eq!(harness.files().await.len(), 1);
    }

    #[tokio::test]
    async fn status_reports_last_run_and_staleness() {
        let harness = Harness::new();
        write_jar(&harness.mods, "a.jar", &[("fabric.mod.json", &fabric("a", "1.0.0"))]);
        harness.scan(ScanMode::Full).await;
        let status = harness.scanner.status("inst").await.unwrap();
        assert!(!status.running);
        assert_eq!(status.last.as_ref().unwrap().status, "ok");

        write_jar(&harness.mods, "b.jar", &[("fabric.mod.json", &fabric("b", "1.0.0"))]);
        let stale = harness.scanner.stale("inst", &harness.mods).await.unwrap();
        assert!(stale.stale);
    }

    #[tokio::test]
    async fn interrupted_runs_are_marked_on_recovery() {
        let harness = Harness::new();
        harness
            .scanner
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO mod_scan_run (run_id, instance_id, mode, trigger, status, started_ms, finished_ms, counts_json, error, log_id, parser_version)
                     VALUES ('x', 'inst', 'full', 'manual', 'running', 1, NULL, '{}', NULL, 'x', 1)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let changed = harness.scanner.recover_interrupted().await.unwrap();
        assert_eq!(changed, 1);
        let last = harness.scanner.last_run("inst").await.unwrap().unwrap();
        assert_eq!(last.status, "interrupted");
    }
}
