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


mod db;
mod execution;
mod hashing;
mod planner;
mod queries;
mod types;

pub use hashing::{curseforge_fingerprint, hash_bytes, hash_file, hash_file_sha512, murmur2_32, ModHashes};
pub use types::{
    icon_route, AssetInput, CachedFile, Enrichment, EnrichmentInput, EnrichmentOutput,
    ModEnrichment, NoEnrichment, PlatformAssociation, RefreshRequest, ScanCounts, ScanError,
    ScanEvent, ScanJournal, ScanMode, ScanRequest, ScanRunView, ScanStatusView, ScanSummary,
    ScanTrigger, ScannerConfig, StaleReport, TaskInfo, TracingJournal,
};
use db::{dir_state_str, mime_extension, new_id, now_ms, read_cached_file, read_run, ScannerDb};
use planner::{
    enumerate_dir, extract_embedded_icon, inspect_file, load_hints, plan_scan, platform_hint,
    read_stat, refresh_scan_request, summary_log_lines, ParseJob, Prepared, PreparedKind, RawStat,
};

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
}

#[cfg(test)]
mod tests;
