//! Independent SQLite catalog storage at `<data_root>/server-metadata/catalog.sqlite`.
//!
//! Security & concurrency hygiene:
//! - Private directory (`0o700`), nofollow checks on directory and SQLite sidecars,
//!   and `SQLITE_OPEN_NOFOLLOW`.
//! - `foreign_keys = ON`, `journal_mode = WAL`, `synchronous = NORMAL`, `busy_timeout = 5000`.
//! - Never hold a write transaction across network I/O.

use super::types::*;
use crate::instance::manager::open_directory_nofollow;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const DIR_NAME: &str = "server-metadata";
pub const DB_FILE: &str = "catalog.sqlite";
const SCHEMA_VERSION: i64 = 1;
/// Retain recently retired generations for active paginated cursors (15 minutes).
const RETIRED_GRACE_SECS: i64 = 15 * 60;

const SCHEMA_SQL: &str = "
BEGIN IMMEDIATE;

CREATE TABLE IF NOT EXISTS source_state (
    source_name TEXT PRIMARY KEY,
    etag TEXT,
    commit_sha TEXT,
    fingerprint TEXT,
    last_checked_at INTEGER,
    last_succeeded_at INTEGER,
    retry_after_at INTEGER,
    last_error TEXT
);

CREATE TABLE IF NOT EXISTS generation (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    prism_sha TEXT,
    mojang_fingerprint TEXT,
    fabric_loader_fingerprint TEXT,
    fabric_installer_fingerprint TEXT,
    parser_version TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('staging', 'active', 'retired', 'aborted')),
    created_at INTEGER NOT NULL,
    published_at INTEGER,
    retired_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_generation_status ON generation(status, id DESC);

CREATE TABLE IF NOT EXISTS raw_blob (
    sha256 TEXT PRIMARY KEY,
    size_bytes INTEGER NOT NULL,
    content BLOB NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS entry (
    generation_id INTEGER NOT NULL REFERENCES generation(id) ON DELETE CASCADE,
    entry_key TEXT NOT NULL,
    blob_sha256 TEXT NOT NULL REFERENCES raw_blob(sha256),
    PRIMARY KEY (generation_id, entry_key)
);
CREATE INDEX IF NOT EXISTS idx_entry_blob ON entry(blob_sha256);

CREATE TABLE IF NOT EXISTS release (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    generation_id INTEGER NOT NULL REFERENCES generation(id) ON DELETE CASCADE,
    component_uid TEXT NOT NULL,
    version TEXT NOT NULL,
    raw_type TEXT,
    official_stable INTEGER,
    recommended INTEGER,
    release_time_raw TEXT,
    release_time_utc INTEGER,
    sources_json TEXT NOT NULL,
    conflicts_json TEXT,
    entry_key TEXT,
    UNIQUE (generation_id, component_uid, version)
);
CREATE INDEX IF NOT EXISTS idx_release_gen_comp_time
    ON release(generation_id, component_uid, release_time_utc DESC, version DESC);

CREATE TABLE IF NOT EXISTS requirement (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    generation_id INTEGER NOT NULL REFERENCES generation(id) ON DELETE CASCADE,
    release_id INTEGER NOT NULL REFERENCES release(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL,
    target_uid TEXT NOT NULL,
    constraint_kind TEXT NOT NULL,
    target_version TEXT,
    evidence TEXT
);
CREATE INDEX IF NOT EXISTS idx_req_release ON requirement(release_id, ordinal);
CREATE INDEX IF NOT EXISTS idx_req_target
    ON requirement(generation_id, target_uid, constraint_kind, target_version);

CREATE TABLE IF NOT EXISTS asset (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    asset_key TEXT NOT NULL UNIQUE,
    purpose TEXT NOT NULL,
    group_id TEXT,
    artifact_id TEXT,
    version TEXT,
    classifier TEXT,
    maven_path TEXT,
    url TEXT,
    hash_algo TEXT,
    hash_value TEXT,
    size_bytes INTEGER,
    source_name TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS release_asset (
    generation_id INTEGER NOT NULL REFERENCES generation(id) ON DELETE CASCADE,
    release_id INTEGER NOT NULL REFERENCES release(id) ON DELETE CASCADE,
    asset_id INTEGER NOT NULL REFERENCES asset(id),
    PRIMARY KEY (release_id, asset_id)
);
CREATE INDEX IF NOT EXISTS idx_release_asset_gen ON release_asset(generation_id, asset_id);

CREATE TABLE IF NOT EXISTS mc_detail (
    generation_id INTEGER NOT NULL REFERENCES generation(id) ON DELETE CASCADE,
    mc_version TEXT NOT NULL,
    mojang_detail_url TEXT,
    mojang_detail_sha1 TEXT,
    detail_status TEXT NOT NULL,
    java_major INTEGER,
    prism_java_majors_json TEXT,
    server_asset_id INTEGER REFERENCES asset(id),
    missing_reason TEXT,
    checked_at INTEGER,
    PRIMARY KEY (generation_id, mc_version)
);
CREATE INDEX IF NOT EXISTS idx_mc_detail_sha1 ON mc_detail(mojang_detail_sha1);

CREATE TABLE IF NOT EXISTS provider_answer (
    provider TEXT NOT NULL,
    query_kind TEXT NOT NULL,
    query_key TEXT NOT NULL,
    answer_rev INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL,
    payload_json TEXT,
    input_fingerprint TEXT,
    checked_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    retry_after_at INTEGER,
    last_error TEXT,
    PRIMARY KEY (provider, query_kind, query_key)
);

CREATE TABLE IF NOT EXISTS sync_run (
    run_id TEXT PRIMARY KEY,
    status TEXT NOT NULL,
    stage TEXT NOT NULL,
    trigger TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    finished_at INTEGER,
    bytes_read INTEGER NOT NULL DEFAULT 0,
    entries_read INTEGER NOT NULL DEFAULT 0,
    supplemental_fetched INTEGER NOT NULL DEFAULT 0,
    prism_not_modified INTEGER NOT NULL DEFAULT 0,
    published_generation_id INTEGER,
    error TEXT,
    summary_json TEXT
);
CREATE INDEX IF NOT EXISTS idx_sync_run_started ON sync_run(started_at DESC);

PRAGMA user_version = 1;
COMMIT;
";

#[derive(Debug, Clone)]
pub struct StagedRelease {
    pub component_uid: String,
    pub version: String,
    pub raw_type: Option<String>,
    pub official_stable: Option<bool>,
    pub recommended: Option<bool>,
    pub release_time_raw: Option<String>,
    pub release_time_utc: Option<i64>,
    pub sources_json: String,
    pub conflicts_json: Option<String>,
    pub entry_key: Option<String>,
    pub requirements: Vec<RequirementRecord>,
    pub assets: Vec<StagedAsset>,
}

#[derive(Debug, Clone)]
pub struct StagedAsset {
    pub purpose: String,
    pub group_id: Option<String>,
    pub artifact_id: Option<String>,
    pub version: Option<String>,
    pub classifier: Option<String>,
    pub maven_path: Option<String>,
    pub url: Option<String>,
    pub hash_algo: Option<String>,
    pub hash_value: Option<String>,
    pub size_bytes: Option<u64>,
    pub source_name: String,
}

impl StagedAsset {
    pub fn dedup_key(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            self.purpose,
            self.group_id.as_deref().unwrap_or(""),
            self.artifact_id.as_deref().unwrap_or(""),
            self.version.as_deref().unwrap_or(""),
            self.classifier.as_deref().unwrap_or(""),
            self.maven_path.as_deref().unwrap_or(""),
            self.url.as_deref().unwrap_or(""),
            self.hash_algo.as_deref().unwrap_or(""),
            self.hash_value.as_deref().unwrap_or(""),
            self.size_bytes.map(|n| n.to_string()).unwrap_or_default(),
            self.source_name,
        )
    }
}

#[derive(Debug, Clone)]
pub struct StagedMcDetail {
    pub mc_version: String,
    pub mojang_detail_url: Option<String>,
    pub mojang_detail_sha1: Option<String>,
    pub detail_status: String,
    pub java_major: Option<u32>,
    pub prism_java_majors_json: Option<String>,
    pub server_asset: Option<StagedAsset>,
    pub missing_reason: Option<String>,
    pub checked_at: Option<i64>,
}

#[derive(Clone)]
pub struct CatalogStore {
    db_path: PathBuf,
    writer: Arc<Mutex<Connection>>,
}

fn db_err(e: impl std::fmt::Display) -> MetadataError {
    MetadataError::Storage(e.to_string())
}

fn trusted_meta(m: &fs::Metadata) -> bool {
    m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o022 == 0
}

fn ensure_private_dir(dir: &Path) -> Result<(), MetadataError> {
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(db_err)?;
    }
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(db_err(e)),
    }
    let handle = open_directory_nofollow(dir).map_err(db_err)?;
    let meta = handle.metadata().map_err(db_err)?;
    if !meta.is_dir() || !trusted_meta(&meta) {
        return Err(MetadataError::Storage(
            "untrusted server-metadata directory permissions or ownership".into(),
        ));
    }
    Ok(())
}

fn check_sidecars(dir: &Path) -> Result<(), MetadataError> {
    for name in [
        DB_FILE,
        "catalog.sqlite-wal",
        "catalog.sqlite-shm",
        "catalog.sqlite-journal",
    ] {
        match fs::symlink_metadata(dir.join(name)) {
            Ok(m) if m.is_file() && trusted_meta(&m) && m.nlink() == 1 => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(db_err(e)),
            _ => {
                return Err(MetadataError::Storage(format!(
                    "unsafe server-metadata file: {name}"
                )));
            }
        }
    }
    Ok(())
}

fn configure_conn(conn: &Connection) -> Result<(), MetadataError> {
    conn.busy_timeout(Duration::from_secs(5)).map_err(db_err)?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(db_err)?;
    Ok(())
}

impl CatalogStore {
    pub fn open(data_root: &Path) -> Result<Self, MetadataError> {
        let dir = data_root.join(DIR_NAME);
        ensure_private_dir(&dir)?;
        check_sidecars(&dir)?;
        let db_path = dir.join(DB_FILE);
        let conn = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(db_err)?;
        configure_conn(&conn)?;
        let ver: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(db_err)?;
        if ver > SCHEMA_VERSION {
            return Err(MetadataError::Storage(format!(
                "unsupported server-metadata schema version {ver}"
            )));
        }
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(db_err)?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(db_err)?;
        if ver == 0 {
            conn.execute_batch(SCHEMA_SQL).map_err(db_err)?;
        }
        let store = Self {
            db_path,
            writer: Arc::new(Mutex::new(conn)),
        };
        store.recover_aborted_staging()?;
        Ok(store)
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Open a lightweight read-only connection (WAL allows concurrent readers during sync).
    fn open_reader(&self) -> Result<Connection, MetadataError> {
        let conn = Connection::open_with_flags(
            &self.db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(db_err)?;
        configure_conn(&conn)?;
        Ok(conn)
    }

    pub fn with_writer<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T, MetadataError>,
    ) -> Result<T, MetadataError> {
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| MetadataError::Storage("metadata store mutex poisoned".into()))?;
        f(&mut guard)
    }

    pub fn with_reader<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, MetadataError>,
    ) -> Result<T, MetadataError> {
        let conn = self.open_reader()?;
        f(&conn)
    }

    /// Mark any leftover `staging` generations as `aborted` and clean up unreferenced rows/blobs.
    pub fn recover_aborted_staging(&self) -> Result<u64, MetadataError> {
        self.with_writer(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let aborted = tx
                .execute(
                    "UPDATE generation SET status = 'aborted' WHERE status = 'staging'",
                    [],
                )
                .map_err(db_err)? as u64;
            tx.execute("DELETE FROM generation WHERE status = 'aborted'", [])
                .map_err(db_err)?;
            // Mark any still-running sync_runs from a previous process as interrupted.
            let now = now_unix_secs();
            tx.execute(
                "UPDATE sync_run
                 SET status = 'interrupted', finished_at = COALESCE(finished_at, ?1),
                     error = COALESCE(error, 'process restarted before sync completed')
                 WHERE status IN ('running', 'cancelling')",
                [now],
            )
            .map_err(db_err)?;
            cleanup_orphans_tx(&tx)?;
            tx.commit().map_err(db_err)?;
            Ok(aborted)
        })
    }

    pub fn create_staging_generation(&self) -> Result<i64, MetadataError> {
        self.with_writer(|conn| {
            let now = now_unix_secs();
            conn.execute(
                "INSERT INTO generation(parser_version, status, created_at) VALUES (?1, 'staging', ?2)",
                params![PARSER_VERSION, now],
            )
            .map_err(db_err)?;
            Ok(conn.last_insert_rowid())
        })
    }

    pub fn abort_staging_generation(&self, generation_id: i64) -> Result<(), MetadataError> {
        self.with_writer(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            tx.execute(
                "DELETE FROM generation WHERE id = ?1 AND status = 'staging'",
                [generation_id],
            )
            .map_err(db_err)?;
            cleanup_orphans_tx(&tx)?;
            tx.commit().map_err(db_err)?;
            Ok(())
        })
    }

    /// Batch-insert raw JSON blobs and `entry` mappings into a staging generation.
    pub fn stage_raw_entries(
        &self,
        generation_id: i64,
        batch: &[(String, String, Vec<u8>)],
    ) -> Result<(), MetadataError> {
        if batch.is_empty() {
            return Ok(());
        }
        let now = now_unix_secs();
        self.with_writer(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            {
                let mut blob_stmt = tx
                    .prepare_cached(
                        "INSERT OR IGNORE INTO raw_blob(sha256, size_bytes, content, created_at)
                         VALUES (?1, ?2, ?3, ?4)",
                    )
                    .map_err(db_err)?;
                let mut entry_stmt = tx
                    .prepare_cached(
                        "INSERT INTO entry(generation_id, entry_key, blob_sha256)
                         VALUES (?1, ?2, ?3)",
                    )
                    .map_err(db_err)?;
                for (entry_key, sha256, content) in batch {
                    blob_stmt
                        .execute(params![sha256, content.len() as i64, content, now])
                        .map_err(db_err)?;
                    entry_stmt
                        .execute(params![generation_id, entry_key, sha256])
                        .map_err(db_err)?;
                }
            }
            tx.commit().map_err(db_err)?;
            Ok(())
        })
    }

    /// Store a standalone raw blob (e.g. Mojang detail JSON keyed by SHA-256 or reusable entry).
    pub fn put_raw_blob(&self, sha256: &str, content: &[u8]) -> Result<(), MetadataError> {
        let now = now_unix_secs();
        self.with_writer(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO raw_blob(sha256, size_bytes, content, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![sha256, content.len() as i64, content, now],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    pub fn read_entry_blob(
        &self,
        generation_id: i64,
        entry_key: &str,
    ) -> Result<Option<(String, Vec<u8>)>, MetadataError> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT e.blob_sha256, b.content
                 FROM entry e JOIN raw_blob b ON b.sha256 = e.blob_sha256
                 WHERE e.generation_id = ?1 AND e.entry_key = ?2",
                params![generation_id, entry_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db_err)
        })
    }

    pub fn list_generation_entry_keys(
        &self,
        generation_id: i64,
    ) -> Result<Vec<(String, String)>, MetadataError> {
        self.with_reader(|conn| {
            let mut stmt = conn
                .prepare("SELECT entry_key, blob_sha256 FROM entry WHERE generation_id = ?1")
                .map_err(db_err)?;
            let rows = stmt
                .query_map([generation_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
    }

    /// Clone Prism entries/releases/requirements/assets from an existing active generation
    /// into a new staging generation (used when Prism returned 304 but Mojang/Fabric updated).
    pub fn clone_prism_from_generation(
        &self,
        from_gen_id: i64,
        to_gen_id: i64,
    ) -> Result<(), MetadataError> {
        self.with_writer(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            tx.execute(
                "INSERT INTO entry(generation_id, entry_key, blob_sha256)
                 SELECT ?2, entry_key, blob_sha256 FROM entry
                 WHERE generation_id = ?1 AND entry_key LIKE 'prism:%'",
                params![from_gen_id, to_gen_id],
            )
            .map_err(db_err)?;

            // Clone releases belonging to Prism components (excluding fabric-installer which is refreshed separately).
            let mut old_releases = Vec::new();
            {
                let mut stmt = tx
                    .prepare(
                        "SELECT id, component_uid, version, raw_type, official_stable, recommended,
                                release_time_raw, release_time_utc, sources_json, conflicts_json, entry_key
                         FROM release
                         WHERE generation_id = ?1 AND component_uid != ?2",
                    )
                    .map_err(db_err)?;
                let rows = stmt
                    .query_map(params![from_gen_id, UID_FABRIC_INSTALLER], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, Option<i64>>(4)?,
                            r.get::<_, Option<i64>>(5)?,
                            r.get::<_, Option<String>>(6)?,
                            r.get::<_, Option<i64>>(7)?,
                            r.get::<_, String>(8)?,
                            r.get::<_, Option<String>>(9)?,
                            r.get::<_, Option<String>>(10)?,
                        ))
                    })
                    .map_err(db_err)?;
                for row in rows {
                    old_releases.push(row.map_err(db_err)?);
                }
            }

            let mut id_map = HashMap::with_capacity(old_releases.len());
            {
                let mut ins = tx
                    .prepare(
                        "INSERT INTO release(
                            generation_id, component_uid, version, raw_type, official_stable,
                            recommended, release_time_raw, release_time_utc, sources_json,
                            conflicts_json, entry_key
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    )
                    .map_err(db_err)?;
                for (
                    old_id,
                    uid,
                    ver,
                    raw_type,
                    stable,
                    rec,
                    rt_raw,
                    rt_utc,
                    sources_json,
                    conflicts_json,
                    entry_key,
                ) in old_releases
                {
                    ins.execute(params![
                        to_gen_id,
                        uid,
                        ver,
                        raw_type,
                        stable,
                        rec,
                        rt_raw,
                        rt_utc,
                        sources_json,
                        conflicts_json,
                        entry_key,
                    ])
                    .map_err(db_err)?;
                    id_map.insert(old_id, tx.last_insert_rowid());
                }
            }

            // Copy requirements and release_assets for cloned releases.
            {
                let mut req_sel = tx
                    .prepare(
                        "SELECT release_id, ordinal, target_uid, constraint_kind, target_version, evidence
                         FROM requirement WHERE generation_id = ?1",
                    )
                    .map_err(db_err)?;
                let reqs: Vec<(i64, i64, String, String, Option<String>, Option<String>)> = req_sel
                    .query_map([from_gen_id], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    })
                    .map_err(db_err)?
                    .collect::<Result<_, _>>()
                    .map_err(db_err)?;
                let mut req_ins = tx
                    .prepare(
                        "INSERT INTO requirement(generation_id, release_id, ordinal, target_uid, constraint_kind, target_version, evidence)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    )
                    .map_err(db_err)?;
                for (old_rel, ord, t_uid, kind, t_ver, ev) in reqs {
                    if let Some(&new_rel) = id_map.get(&old_rel) {
                        req_ins
                            .execute(params![to_gen_id, new_rel, ord, t_uid, kind, t_ver, ev])
                            .map_err(db_err)?;
                    }
                }
            }

            {
                let mut ra_sel = tx
                    .prepare(
                        "SELECT release_id, asset_id FROM release_asset WHERE generation_id = ?1",
                    )
                    .map_err(db_err)?;
                let pairs: Vec<(i64, i64)> = ra_sel
                    .query_map([from_gen_id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(db_err)?
                    .collect::<Result<_, _>>()
                    .map_err(db_err)?;
                let mut ra_ins = tx
                    .prepare(
                        "INSERT OR IGNORE INTO release_asset(generation_id, release_id, asset_id)
                         VALUES (?1, ?2, ?3)",
                    )
                    .map_err(db_err)?;
                for (old_rel, asset_id) in pairs {
                    if let Some(&new_rel) = id_map.get(&old_rel) {
                        ra_ins
                            .execute(params![to_gen_id, new_rel, asset_id])
                            .map_err(db_err)?;
                    }
                }
            }

            tx.commit().map_err(db_err)?;
            Ok(())
        })
    }

    /// Upsert staged releases (plus their requirements and assets) into a staging generation.
    pub fn stage_releases(
        &self,
        generation_id: i64,
        releases: &[StagedRelease],
    ) -> Result<(), MetadataError> {
        if releases.is_empty() {
            return Ok(());
        }
        self.with_writer(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            for rel in releases {
                let existing_id: Option<i64> = tx
                    .query_row(
                        "SELECT id FROM release WHERE generation_id = ?1 AND component_uid = ?2 AND version = ?3",
                        params![generation_id, rel.component_uid, rel.version],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(db_err)?;

                let release_id = if let Some(id) = existing_id {
                    tx.execute(
                        "UPDATE release
                         SET raw_type = COALESCE(?1, raw_type),
                             official_stable = COALESCE(?2, official_stable),
                             recommended = COALESCE(?3, recommended),
                             release_time_raw = COALESCE(?4, release_time_raw),
                             release_time_utc = COALESCE(?5, release_time_utc),
                             sources_json = ?6,
                             conflicts_json = COALESCE(?7, conflicts_json),
                             entry_key = COALESCE(?8, entry_key)
                         WHERE id = ?9",
                        params![
                            rel.raw_type,
                            rel.official_stable.map(|b| if b { 1i64 } else { 0 }),
                            rel.recommended.map(|b| if b { 1i64 } else { 0 }),
                            rel.release_time_raw,
                            rel.release_time_utc,
                            rel.sources_json,
                            rel.conflicts_json,
                            rel.entry_key,
                            id,
                        ],
                    )
                    .map_err(db_err)?;
                    id
                } else {
                    tx.execute(
                        "INSERT INTO release(
                            generation_id, component_uid, version, raw_type, official_stable,
                            recommended, release_time_raw, release_time_utc, sources_json,
                            conflicts_json, entry_key
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                        params![
                            generation_id,
                            rel.component_uid,
                            rel.version,
                            rel.raw_type,
                            rel.official_stable.map(|b| if b { 1i64 } else { 0 }),
                            rel.recommended.map(|b| if b { 1i64 } else { 0 }),
                            rel.release_time_raw,
                            rel.release_time_utc,
                            rel.sources_json,
                            rel.conflicts_json,
                            rel.entry_key,
                        ],
                    )
                    .map_err(db_err)?;
                    tx.last_insert_rowid()
                };

                if !rel.requirements.is_empty() {
                    tx.execute("DELETE FROM requirement WHERE release_id = ?1", [release_id])
                        .map_err(db_err)?;
                    let mut req_stmt = tx
                        .prepare_cached(
                            "INSERT INTO requirement(generation_id, release_id, ordinal, target_uid, constraint_kind, target_version, evidence)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        )
                        .map_err(db_err)?;
                    for req in &rel.requirements {
                        req_stmt
                            .execute(params![
                                generation_id,
                                release_id,
                                req.ordinal,
                                req.target_uid,
                                req.constraint_kind,
                                req.target_version,
                                req.evidence,
                            ])
                            .map_err(db_err)?;
                    }
                }

                for asset in &rel.assets {
                    let asset_id = upsert_asset_tx(&tx, asset)?;
                    tx.execute(
                        "INSERT OR IGNORE INTO release_asset(generation_id, release_id, asset_id)
                         VALUES (?1, ?2, ?3)",
                        params![generation_id, release_id, asset_id],
                    )
                    .map_err(db_err)?;
                }
            }
            tx.commit().map_err(db_err)?;
            Ok(())
        })
    }

    pub fn stage_mc_details(
        &self,
        generation_id: i64,
        details: &[StagedMcDetail],
    ) -> Result<(), MetadataError> {
        if details.is_empty() {
            return Ok(());
        }
        self.with_writer(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            for item in details {
                let server_asset_id = match &item.server_asset {
                    Some(asset) => Some(upsert_asset_tx(&tx, asset)?),
                    None => None,
                };
                tx.execute(
                    "INSERT INTO mc_detail(
                        generation_id, mc_version, mojang_detail_url, mojang_detail_sha1,
                        detail_status, java_major, prism_java_majors_json, server_asset_id,
                        missing_reason, checked_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                     ON CONFLICT(generation_id, mc_version) DO UPDATE SET
                        mojang_detail_url = COALESCE(excluded.mojang_detail_url, mc_detail.mojang_detail_url),
                        mojang_detail_sha1 = COALESCE(excluded.mojang_detail_sha1, mc_detail.mojang_detail_sha1),
                        detail_status = excluded.detail_status,
                        java_major = COALESCE(excluded.java_major, mc_detail.java_major),
                        prism_java_majors_json = COALESCE(excluded.prism_java_majors_json, mc_detail.prism_java_majors_json),
                        server_asset_id = COALESCE(excluded.server_asset_id, mc_detail.server_asset_id),
                        missing_reason = excluded.missing_reason,
                        checked_at = COALESCE(excluded.checked_at, mc_detail.checked_at)",
                    params![
                        generation_id,
                        item.mc_version,
                        item.mojang_detail_url,
                        item.mojang_detail_sha1,
                        item.detail_status,
                        item.java_major.map(|v| v as i64),
                        item.prism_java_majors_json,
                        server_asset_id,
                        item.missing_reason,
                        item.checked_at,
                    ],
                )
                .map_err(db_err)?;
            }
            tx.commit().map_err(db_err)?;
            Ok(())
        })
    }

    /// Look up an already verified Mojang detail from any retained generation by its SHA-1,
    /// enabling resumable / zero-refetch incremental syncs.
    pub fn find_reusable_mc_detail_by_sha1(
        &self,
        sha1: &str,
    ) -> Result<Option<(McDetailRecord, Option<AssetRecord>)>, MetadataError> {
        self.with_reader(|conn| {
            let detail = conn
                .query_row(
                    "SELECT generation_id, mc_version, mojang_detail_url, mojang_detail_sha1,
                            detail_status, java_major, prism_java_majors_json, server_asset_id,
                            missing_reason, checked_at
                     FROM mc_detail
                     WHERE mojang_detail_sha1 = ?1 AND detail_status IN ('ok', 'no_server')
                     ORDER BY generation_id DESC
                     LIMIT 1",
                    [sha1],
                    row_to_mc_detail,
                )
                .optional()
                .map_err(db_err)?;
            let Some(detail) = detail else {
                return Ok(None);
            };
            let asset = match detail.server_asset_id {
                Some(id) => conn
                    .query_row(
                        "SELECT id, purpose, group_id, artifact_id, version, classifier,
                                maven_path, url, hash_algo, hash_value, size_bytes, source_name
                         FROM asset WHERE id = ?1",
                        [id],
                        row_to_asset,
                    )
                    .optional()
                    .map_err(db_err)?,
                None => None,
            };
            Ok(Some((detail, asset)))
        })
    }

    /// Look up a previously fetched Fabric installer SHA-256 by version from retained assets.
    pub fn find_reusable_fabric_installer_sha256(
        &self,
        version: &str,
    ) -> Result<Option<String>, MetadataError> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT hash_value FROM asset
                 WHERE purpose = 'installer' AND group_id = 'net.fabricmc'
                   AND artifact_id = 'fabric-installer' AND version = ?1
                   AND hash_algo = 'sha256' AND hash_value IS NOT NULL
                 ORDER BY id DESC LIMIT 1",
                [version],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)
        })
    }

    /// Atomically publish a staged generation, update source cursors, and record the sync_run.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_generation(
        &self,
        generation_id: i64,
        prism_sha: Option<&str>,
        mojang_fingerprint: Option<&str>,
        fabric_loader_fingerprint: Option<&str>,
        fabric_installer_fingerprint: Option<&str>,
        source_updates: &[SourceStateRecord],
        run: &SyncRunRecord,
    ) -> Result<(), MetadataError> {
        let now = now_unix_secs();
        self.with_writer(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            tx.execute(
                "UPDATE generation SET status = 'retired', retired_at = ?1 WHERE status = 'active'",
                [now],
            )
            .map_err(db_err)?;
            let changed = tx
                .execute(
                    "UPDATE generation
                     SET status = 'active',
                         prism_sha = ?1,
                         mojang_fingerprint = ?2,
                         fabric_loader_fingerprint = ?3,
                         fabric_installer_fingerprint = ?4,
                         published_at = ?5
                     WHERE id = ?6 AND status = 'staging'",
                    params![
                        prism_sha,
                        mojang_fingerprint,
                        fabric_loader_fingerprint,
                        fabric_installer_fingerprint,
                        now,
                        generation_id,
                    ],
                )
                .map_err(db_err)?;
            if changed != 1 {
                return Err(MetadataError::Storage(format!(
                    "generation {generation_id} is not in staging state"
                )));
            }
            for src in source_updates {
                upsert_source_state_tx(&tx, src)?;
            }
            upsert_sync_run_tx(&tx, run)?;
            gc_generations_tx(&tx, now)?;
            tx.commit().map_err(db_err)?;
            Ok(())
        })
    }

    pub fn update_source_states(&self, states: &[SourceStateRecord]) -> Result<(), MetadataError> {
        self.with_writer(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            for s in states {
                upsert_source_state_tx(&tx, s)?;
            }
            tx.commit().map_err(db_err)?;
            Ok(())
        })
    }

    pub fn save_sync_run(&self, run: &SyncRunRecord) -> Result<(), MetadataError> {
        self.with_writer(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            upsert_sync_run_tx(&tx, run)?;
            tx.commit().map_err(db_err)?;
            Ok(())
        })
    }

    pub fn get_sync_run(&self, run_id: &str) -> Result<Option<SyncRunRecord>, MetadataError> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT run_id, status, stage, trigger, started_at, finished_at, bytes_read,
                        entries_read, supplemental_fetched, prism_not_modified,
                        published_generation_id, error, summary_json
                 FROM sync_run WHERE run_id = ?1",
                [run_id],
                row_to_sync_run,
            )
            .optional()
            .map_err(db_err)
        })
    }

    pub fn get_source_state(&self, name: &str) -> Result<Option<SourceStateRecord>, MetadataError> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT source_name, etag, commit_sha, fingerprint, last_checked_at,
                        last_succeeded_at, retry_after_at, last_error
                 FROM source_state WHERE source_name = ?1",
                [name],
                row_to_source_state,
            )
            .optional()
            .map_err(db_err)
        })
    }

    pub fn active_generation(&self) -> Result<Option<GenerationInfo>, MetadataError> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT id, prism_sha, mojang_fingerprint, fabric_loader_fingerprint,
                        fabric_installer_fingerprint, parser_version, status, published_at, created_at
                 FROM generation WHERE status = 'active' ORDER BY id DESC LIMIT 1",
                [],
                row_to_generation,
            )
            .optional()
            .map_err(db_err)
        })
    }

    pub fn open_generation(&self, generation_id: i64) -> Result<GenerationInfo, MetadataError> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT id, prism_sha, mojang_fingerprint, fabric_loader_fingerprint,
                        fabric_installer_fingerprint, parser_version, status, published_at, created_at
                 FROM generation WHERE id = ?1 AND status IN ('active', 'retired')",
                [generation_id],
                row_to_generation,
            )
            .optional()
            .map_err(db_err)?
            .ok_or(MetadataError::GenerationExpired(generation_id))
        })
    }

    pub fn list_releases_by_component(
        &self,
        generation_id: i64,
        component_uid: &str,
    ) -> Result<Vec<ReleaseRecord>, MetadataError> {
        self.with_reader(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, generation_id, component_uid, version, raw_type, official_stable,
                            recommended, release_time_raw, release_time_utc, sources_json,
                            conflicts_json, entry_key
                     FROM release
                     WHERE generation_id = ?1 AND component_uid = ?2",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![generation_id, component_uid], row_to_release)
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
    }

    pub fn find_release(
        &self,
        generation_id: i64,
        component_uid: &str,
        version: &str,
    ) -> Result<Option<ReleaseRecord>, MetadataError> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT id, generation_id, component_uid, version, raw_type, official_stable,
                        recommended, release_time_raw, release_time_utc, sources_json,
                        conflicts_json, entry_key
                 FROM release
                 WHERE generation_id = ?1 AND component_uid = ?2 AND version = ?3",
                params![generation_id, component_uid, version],
                row_to_release,
            )
            .optional()
            .map_err(db_err)
        })
    }

    /// Find all releases in `generation_id` that explicitly declare `equals` on `(target_uid, target_version)`.
    pub fn find_releases_requiring_equals(
        &self,
        generation_id: i64,
        component_uid_filter: Option<&str>,
        target_uid: &str,
        target_version: &str,
    ) -> Result<Vec<ReleaseRecord>, MetadataError> {
        self.with_reader(|conn| {
            let mut out = Vec::new();
            if let Some(comp) = component_uid_filter {
                let mut stmt = conn
                    .prepare(
                        "SELECT DISTINCT r.id, r.generation_id, r.component_uid, r.version,
                                r.raw_type, r.official_stable, r.recommended,
                                r.release_time_raw, r.release_time_utc, r.sources_json,
                                r.conflicts_json, r.entry_key
                         FROM requirement q
                         JOIN release r ON r.id = q.release_id
                         WHERE q.generation_id = ?1
                           AND q.target_uid = ?2
                           AND q.constraint_kind = 'equals'
                           AND q.target_version = ?3
                           AND r.component_uid = ?4",
                    )
                    .map_err(db_err)?;
                let rows = stmt
                    .query_map(params![generation_id, target_uid, target_version, comp], row_to_release)
                    .map_err(db_err)?;
                for row in rows {
                    out.push(row.map_err(db_err)?);
                }
            } else {
                let mut stmt = conn
                    .prepare(
                        "SELECT DISTINCT r.id, r.generation_id, r.component_uid, r.version,
                                r.raw_type, r.official_stable, r.recommended,
                                r.release_time_raw, r.release_time_utc, r.sources_json,
                                r.conflicts_json, r.entry_key
                         FROM requirement q
                         JOIN release r ON r.id = q.release_id
                         WHERE q.generation_id = ?1
                           AND q.target_uid = ?2
                           AND q.constraint_kind = 'equals'
                           AND q.target_version = ?3",
                    )
                    .map_err(db_err)?;
                let rows = stmt
                    .query_map(params![generation_id, target_uid, target_version], row_to_release)
                    .map_err(db_err)?;
                for row in rows {
                    out.push(row.map_err(db_err)?);
                }
            }
            Ok(out)
        })
    }

    pub fn release_requirements(
        &self,
        release_id: i64,
    ) -> Result<Vec<RequirementRecord>, MetadataError> {
        self.with_reader(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT ordinal, target_uid, constraint_kind, target_version, evidence
                     FROM requirement WHERE release_id = ?1 ORDER BY ordinal ASC",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map([release_id], |r| {
                    Ok(RequirementRecord {
                        ordinal: r.get(0)?,
                        target_uid: r.get(1)?,
                        constraint_kind: r.get(2)?,
                        target_version: r.get(3)?,
                        evidence: r.get(4)?,
                    })
                })
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
    }

    pub fn release_assets(&self, release_id: i64) -> Result<Vec<AssetRecord>, MetadataError> {
        self.with_reader(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT a.id, a.purpose, a.group_id, a.artifact_id, a.version, a.classifier,
                            a.maven_path, a.url, a.hash_algo, a.hash_value, a.size_bytes, a.source_name
                     FROM release_asset ra
                     JOIN asset a ON a.id = ra.asset_id
                     WHERE ra.release_id = ?1
                     ORDER BY a.id ASC",
                )
                .map_err(db_err)?;
            let rows = stmt.query_map([release_id], row_to_asset).map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
    }

    pub fn release_assets_map(
        &self,
        generation_id: i64,
        release_ids: &[i64],
    ) -> Result<HashMap<i64, Vec<AssetRecord>>, MetadataError> {
        if release_ids.is_empty() {
            return Ok(HashMap::new());
        }
        self.with_reader(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT ra.release_id, a.id, a.purpose, a.group_id, a.artifact_id, a.version,
                            a.classifier, a.maven_path, a.url, a.hash_algo, a.hash_value,
                            a.size_bytes, a.source_name
                     FROM release_asset ra
                     JOIN asset a ON a.id = ra.asset_id
                     WHERE ra.generation_id = ?1",
                )
                .map_err(db_err)?;
            let wanted: std::collections::HashSet<i64> = release_ids.iter().copied().collect();
            let mut map: HashMap<i64, Vec<AssetRecord>> = HashMap::new();
            let rows = stmt
                .query_map([generation_id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        AssetRecord {
                            id: r.get(1)?,
                            purpose: r.get(2)?,
                            group_id: r.get(3)?,
                            artifact_id: r.get(4)?,
                            version: r.get(5)?,
                            classifier: r.get(6)?,
                            maven_path: r.get(7)?,
                            url: r.get(8)?,
                            hash_algo: r.get(9)?,
                            hash_value: r.get(10)?,
                            size_bytes: r.get::<_, Option<i64>>(11)?.map(|n| n.max(0) as u64),
                            source_name: r.get(12)?,
                        },
                    ))
                })
                .map_err(db_err)?;
            for row in rows {
                let (rel_id, asset) = row.map_err(db_err)?;
                if wanted.contains(&rel_id) {
                    map.entry(rel_id).or_default().push(asset);
                }
            }
            Ok(map)
        })
    }

    pub fn get_mc_detail(
        &self,
        generation_id: i64,
        mc_version: &str,
    ) -> Result<Option<(McDetailRecord, Option<AssetRecord>)>, MetadataError> {
        self.with_reader(|conn| {
            let detail = conn
                .query_row(
                    "SELECT generation_id, mc_version, mojang_detail_url, mojang_detail_sha1,
                            detail_status, java_major, prism_java_majors_json, server_asset_id,
                            missing_reason, checked_at
                     FROM mc_detail
                     WHERE generation_id = ?1 AND mc_version = ?2",
                    params![generation_id, mc_version],
                    row_to_mc_detail,
                )
                .optional()
                .map_err(db_err)?;
            let Some(detail) = detail else {
                return Ok(None);
            };
            let asset = match detail.server_asset_id {
                Some(id) => conn
                    .query_row(
                        "SELECT id, purpose, group_id, artifact_id, version, classifier,
                                maven_path, url, hash_algo, hash_value, size_bytes, source_name
                         FROM asset WHERE id = ?1",
                        [id],
                        row_to_asset,
                    )
                    .optional()
                    .map_err(db_err)?,
                None => None,
            };
            Ok(Some((detail, asset)))
        })
    }

    pub fn list_mc_details_map(
        &self,
        generation_id: i64,
    ) -> Result<HashMap<String, McDetailRecord>, MetadataError> {
        self.with_reader(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT generation_id, mc_version, mojang_detail_url, mojang_detail_sha1,
                            detail_status, java_major, prism_java_majors_json, server_asset_id,
                            missing_reason, checked_at
                     FROM mc_detail WHERE generation_id = ?1",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map([generation_id], row_to_mc_detail)
                .map_err(db_err)?;
            let mut map = HashMap::new();
            for row in rows {
                let rec = row.map_err(db_err)?;
                map.insert(rec.mc_version.clone(), rec);
            }
            Ok(map)
        })
    }

    /// Update a single `mc_detail` in-place (used for on-demand backfill of non-release Mojang details
    /// under Plan A without cloning the entire catalog generation).
    pub fn backfill_mc_detail(
        &self,
        generation_id: i64,
        detail: &StagedMcDetail,
    ) -> Result<(), MetadataError> {
        self.stage_mc_details(generation_id, std::slice::from_ref(detail))
    }

    pub fn get_provider_answer(
        &self,
        provider: &str,
        query_kind: &str,
        query_key: &str,
    ) -> Result<Option<ProviderAnswerRecord>, MetadataError> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT provider, query_kind, query_key, answer_rev, status, payload_json,
                        input_fingerprint, checked_at, expires_at, retry_after_at, last_error
                 FROM provider_answer
                 WHERE provider = ?1 AND query_kind = ?2 AND query_key = ?3",
                params![provider, query_kind, query_key],
                row_to_provider_answer,
            )
            .optional()
            .map_err(db_err)
        })
    }

    /// Atomically upsert a `provider_answer`, incrementing `answer_rev` without minting a new generation.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_provider_answer(
        &self,
        provider: &str,
        query_kind: &str,
        query_key: &str,
        status: &str,
        payload_json: Option<&str>,
        input_fingerprint: Option<&str>,
        checked_at: i64,
        expires_at: i64,
        retry_after_at: Option<i64>,
        last_error: Option<&str>,
    ) -> Result<ProviderAnswerRecord, MetadataError> {
        self.with_writer(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            tx.execute(
                "INSERT INTO provider_answer(
                    provider, query_kind, query_key, answer_rev, status, payload_json,
                    input_fingerprint, checked_at, expires_at, retry_after_at, last_error
                 ) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(provider, query_kind, query_key) DO UPDATE SET
                    answer_rev = provider_answer.answer_rev + 1,
                    status = excluded.status,
                    payload_json = COALESCE(excluded.payload_json, provider_answer.payload_json),
                    input_fingerprint = COALESCE(excluded.input_fingerprint, provider_answer.input_fingerprint),
                    checked_at = excluded.checked_at,
                    expires_at = excluded.expires_at,
                    retry_after_at = excluded.retry_after_at,
                    last_error = excluded.last_error",
                params![
                    provider,
                    query_kind,
                    query_key,
                    status,
                    payload_json,
                    input_fingerprint,
                    checked_at,
                    expires_at,
                    retry_after_at,
                    last_error,
                ],
            )
            .map_err(db_err)?;
            let saved = tx
                .query_row(
                    "SELECT provider, query_kind, query_key, answer_rev, status, payload_json,
                            input_fingerprint, checked_at, expires_at, retry_after_at, last_error
                     FROM provider_answer
                     WHERE provider = ?1 AND query_kind = ?2 AND query_key = ?3",
                    params![provider, query_kind, query_key],
                    row_to_provider_answer,
                )
                .map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(saved)
        })
    }

    pub fn status_snapshot(&self) -> Result<CatalogStatusSnapshot, MetadataError> {
        self.with_reader(|conn| {
            let active_generation = conn
                .query_row(
                    "SELECT id, prism_sha, mojang_fingerprint, fabric_loader_fingerprint,
                            fabric_installer_fingerprint, parser_version, status, published_at, created_at
                     FROM generation WHERE status = 'active' ORDER BY id DESC LIMIT 1",
                    [],
                    row_to_generation,
                )
                .optional()
                .map_err(db_err)?;

            let mut src_stmt = conn
                .prepare(
                    "SELECT source_name, etag, commit_sha, fingerprint, last_checked_at,
                            last_succeeded_at, retry_after_at, last_error
                     FROM source_state ORDER BY source_name ASC",
                )
                .map_err(db_err)?;
            let sources = src_stmt
                .query_map([], row_to_source_state)
                .map_err(db_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(db_err)?;

            let latest_run = conn
                .query_row(
                    "SELECT run_id, status, stage, trigger, started_at, finished_at, bytes_read,
                            entries_read, supplemental_fetched, prism_not_modified,
                            published_generation_id, error, summary_json
                     FROM sync_run ORDER BY started_at DESC LIMIT 1",
                    [],
                    row_to_sync_run,
                )
                .optional()
                .map_err(db_err)?;

            let active_run = conn
                .query_row(
                    "SELECT run_id, status, stage, trigger, started_at, finished_at, bytes_read,
                            entries_read, supplemental_fetched, prism_not_modified,
                            published_generation_id, error, summary_json
                     FROM sync_run WHERE status IN ('running', 'cancelling')
                     ORDER BY started_at DESC LIMIT 1",
                    [],
                    row_to_sync_run,
                )
                .optional()
                .map_err(db_err)?;

            let mut component_counts = Vec::new();
            let mut mc_detail_stats = McDetailStats::default();
            if let Some(gen) = &active_generation {
                let mut stmt = conn
                    .prepare(
                        "SELECT component_uid, COUNT(*), SUM(CASE WHEN release_time_utc IS NOT NULL THEN 1 ELSE 0 END)
                         FROM release WHERE generation_id = ?1
                         GROUP BY component_uid ORDER BY component_uid ASC",
                    )
                    .map_err(db_err)?;
                component_counts = stmt
                    .query_map([gen.id], |r| {
                        Ok(ComponentCounts {
                            component_uid: r.get(0)?,
                            total: r.get::<_, i64>(1)? as u64,
                            with_release_time: r.get::<_, Option<i64>>(2)?.unwrap_or(0) as u64,
                        })
                    })
                    .map_err(db_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(db_err)?;

                let mut d_stmt = conn
                    .prepare(
                        "SELECT detail_status, COUNT(*) FROM mc_detail
                         WHERE generation_id = ?1 GROUP BY detail_status",
                    )
                    .map_err(db_err)?;
                let rows = d_stmt
                    .query_map([gen.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                    .map_err(db_err)?;
                for row in rows {
                    let (st, cnt) = row.map_err(db_err)?;
                    let cnt = cnt as u64;
                    mc_detail_stats.total += cnt;
                    match st.as_str() {
                        "ok" => mc_detail_stats.ok += cnt,
                        "no_server" => mc_detail_stats.no_server += cnt,
                        "pending" => mc_detail_stats.pending += cnt,
                        _ => mc_detail_stats.fetch_failed += cnt,
                    }
                }
            }

            let mut pa_stmt = conn
                .prepare("SELECT status, COUNT(*) FROM provider_answer GROUP BY status")
                .map_err(db_err)?;
            let mut provider_answer_stats = ProviderAnswerStats {
                total: 0,
                listed: 0,
                empty_or_unsupported: 0,
                fetch_failed: 0,
            };
            for row in pa_stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                .map_err(db_err)?
            {
                let (st, cnt) = row.map_err(db_err)?;
                let cnt = cnt as u64;
                provider_answer_stats.total += cnt;
                match st.as_str() {
                    "listed" => provider_answer_stats.listed += cnt,
                    "empty_or_unsupported" => provider_answer_stats.empty_or_unsupported += cnt,
                    _ => provider_answer_stats.fetch_failed += cnt,
                }
            }

            Ok(CatalogStatusSnapshot {
                active_generation,
                sources,
                latest_run,
                active_run,
                component_counts,
                mc_detail_stats,
                provider_answer_stats,
            })
        })
    }
}

fn upsert_asset_tx(tx: &rusqlite::Transaction<'_>, asset: &StagedAsset) -> Result<i64, MetadataError> {
    let key = asset.dedup_key();
    tx.execute(
        "INSERT OR IGNORE INTO asset(
            asset_key, purpose, group_id, artifact_id, version, classifier,
            maven_path, url, hash_algo, hash_value, size_bytes, source_name
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            key,
            asset.purpose,
            asset.group_id,
            asset.artifact_id,
            asset.version,
            asset.classifier,
            asset.maven_path,
            asset.url,
            asset.hash_algo,
            asset.hash_value,
            asset.size_bytes.map(|n| n as i64),
            asset.source_name,
        ],
    )
    .map_err(db_err)?;
    tx.query_row("SELECT id FROM asset WHERE asset_key = ?1", [key], |r| r.get(0))
        .map_err(db_err)
}

fn upsert_source_state_tx(
    tx: &rusqlite::Transaction<'_>,
    src: &SourceStateRecord,
) -> Result<(), MetadataError> {
    tx.execute(
        "INSERT INTO source_state(
            source_name, etag, commit_sha, fingerprint, last_checked_at,
            last_succeeded_at, retry_after_at, last_error
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(source_name) DO UPDATE SET
            etag = COALESCE(excluded.etag, source_state.etag),
            commit_sha = COALESCE(excluded.commit_sha, source_state.commit_sha),
            fingerprint = COALESCE(excluded.fingerprint, source_state.fingerprint),
            last_checked_at = COALESCE(excluded.last_checked_at, source_state.last_checked_at),
            last_succeeded_at = COALESCE(excluded.last_succeeded_at, source_state.last_succeeded_at),
            retry_after_at = excluded.retry_after_at,
            last_error = excluded.last_error",
        params![
            src.source_name,
            src.etag,
            src.commit_sha,
            src.fingerprint,
            src.last_checked_at,
            src.last_succeeded_at,
            src.retry_after_at,
            src.last_error,
        ],
    )
    .map_err(db_err)?;
    Ok(())
}

fn upsert_sync_run_tx(
    tx: &rusqlite::Transaction<'_>,
    run: &SyncRunRecord,
) -> Result<(), MetadataError> {
    tx.execute(
        "INSERT INTO sync_run(
            run_id, status, stage, trigger, started_at, finished_at, bytes_read,
            entries_read, supplemental_fetched, prism_not_modified,
            published_generation_id, error, summary_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(run_id) DO UPDATE SET
            status = excluded.status,
            stage = excluded.stage,
            finished_at = COALESCE(excluded.finished_at, sync_run.finished_at),
            bytes_read = excluded.bytes_read,
            entries_read = excluded.entries_read,
            supplemental_fetched = excluded.supplemental_fetched,
            prism_not_modified = excluded.prism_not_modified,
            published_generation_id = COALESCE(excluded.published_generation_id, sync_run.published_generation_id),
            error = excluded.error,
            summary_json = COALESCE(excluded.summary_json, sync_run.summary_json)",
        params![
            run.run_id,
            run.status,
            run.stage,
            run.trigger,
            run.started_at,
            run.finished_at,
            run.bytes_read as i64,
            run.entries_read as i64,
            run.supplemental_fetched as i64,
            if run.prism_not_modified { 1i64 } else { 0 },
            run.published_generation_id,
            run.error,
            run.summary_json,
        ],
    )
    .map_err(db_err)?;
    Ok(())
}

/// Keep the active generation, at least the latest retired generation, and any retired
/// generation retired within the last 15 minutes for in-flight pagination cursors.
fn gc_generations_tx(tx: &rusqlite::Transaction<'_>, now: i64) -> Result<(), MetadataError> {
    let keep_retired: Option<i64> = tx
        .query_row(
            "SELECT id FROM generation WHERE status = 'retired' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_err)?;
    let cutoff = now.saturating_sub(RETIRED_GRACE_SECS);
    if let Some(keep_id) = keep_retired {
        tx.execute(
            "DELETE FROM generation
             WHERE status = 'retired' AND id != ?1 AND COALESCE(retired_at, 0) < ?2",
            params![keep_id, cutoff],
        )
        .map_err(db_err)?;
    }
    cleanup_orphans_tx(tx)
}

fn cleanup_orphans_tx(tx: &rusqlite::Transaction<'_>) -> Result<(), MetadataError> {
    tx.execute(
        "DELETE FROM raw_blob
         WHERE sha256 NOT IN (SELECT DISTINCT blob_sha256 FROM entry)",
        [],
    )
    .map_err(db_err)?;
    tx.execute(
        "DELETE FROM asset
         WHERE id NOT IN (SELECT DISTINCT asset_id FROM release_asset)
           AND id NOT IN (SELECT DISTINCT server_asset_id FROM mc_detail WHERE server_asset_id IS NOT NULL)",
        [],
    )
    .map_err(db_err)?;
    Ok(())
}

fn row_to_generation(r: &rusqlite::Row<'_>) -> rusqlite::Result<GenerationInfo> {
    Ok(GenerationInfo {
        id: r.get(0)?,
        prism_sha: r.get(1)?,
        mojang_fingerprint: r.get(2)?,
        fabric_loader_fingerprint: r.get(3)?,
        fabric_installer_fingerprint: r.get(4)?,
        parser_version: r.get(5)?,
        status: r.get(6)?,
        published_at: r.get(7)?,
        created_at: r.get(8)?,
    })
}

fn row_to_source_state(r: &rusqlite::Row<'_>) -> rusqlite::Result<SourceStateRecord> {
    Ok(SourceStateRecord {
        source_name: r.get(0)?,
        etag: r.get(1)?,
        commit_sha: r.get(2)?,
        fingerprint: r.get(3)?,
        last_checked_at: r.get(4)?,
        last_succeeded_at: r.get(5)?,
        retry_after_at: r.get(6)?,
        last_error: r.get(7)?,
    })
}

fn row_to_release(r: &rusqlite::Row<'_>) -> rusqlite::Result<ReleaseRecord> {
    Ok(ReleaseRecord {
        id: r.get(0)?,
        generation_id: r.get(1)?,
        component_uid: r.get(2)?,
        version: r.get(3)?,
        raw_type: r.get(4)?,
        official_stable: r.get::<_, Option<i64>>(5)?.map(|v| v != 0),
        recommended: r.get::<_, Option<i64>>(6)?.map(|v| v != 0),
        release_time_raw: r.get(7)?,
        release_time_utc: r.get(8)?,
        sources_json: r.get(9)?,
        conflicts_json: r.get(10)?,
        entry_key: r.get(11)?,
    })
}

fn row_to_mc_detail(r: &rusqlite::Row<'_>) -> rusqlite::Result<McDetailRecord> {
    Ok(McDetailRecord {
        generation_id: r.get(0)?,
        mc_version: r.get(1)?,
        mojang_detail_url: r.get(2)?,
        mojang_detail_sha1: r.get(3)?,
        detail_status: r.get(4)?,
        java_major: r.get::<_, Option<i64>>(5)?.map(|v| v as u32),
        prism_java_majors_json: r.get(6)?,
        server_asset_id: r.get(7)?,
        missing_reason: r.get(8)?,
        checked_at: r.get(9)?,
    })
}

fn row_to_asset(r: &rusqlite::Row<'_>) -> rusqlite::Result<AssetRecord> {
    Ok(AssetRecord {
        id: r.get(0)?,
        purpose: r.get(1)?,
        group_id: r.get(2)?,
        artifact_id: r.get(3)?,
        version: r.get(4)?,
        classifier: r.get(5)?,
        maven_path: r.get(6)?,
        url: r.get(7)?,
        hash_algo: r.get(8)?,
        hash_value: r.get(9)?,
        size_bytes: r.get::<_, Option<i64>>(10)?.map(|n| n.max(0) as u64),
        source_name: r.get(11)?,
    })
}

fn row_to_provider_answer(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProviderAnswerRecord> {
    Ok(ProviderAnswerRecord {
        provider: r.get(0)?,
        query_kind: r.get(1)?,
        query_key: r.get(2)?,
        answer_rev: r.get(3)?,
        status: r.get(4)?,
        payload_json: r.get(5)?,
        input_fingerprint: r.get(6)?,
        checked_at: r.get(7)?,
        expires_at: r.get(8)?,
        retry_after_at: r.get(9)?,
        last_error: r.get(10)?,
    })
}

fn row_to_sync_run(r: &rusqlite::Row<'_>) -> rusqlite::Result<SyncRunRecord> {
    Ok(SyncRunRecord {
        run_id: r.get(0)?,
        status: r.get(1)?,
        stage: r.get(2)?,
        trigger: r.get(3)?,
        started_at: r.get(4)?,
        finished_at: r.get(5)?,
        bytes_read: r.get::<_, i64>(6)?.max(0) as u64,
        entries_read: r.get::<_, i64>(7)?.max(0) as u64,
        supplemental_fetched: r.get::<_, i64>(8)?.max(0) as u64,
        prism_not_modified: r.get::<_, i64>(9)? != 0,
        published_generation_id: r.get(10)?,
        error: r.get(11)?,
        summary_json: r.get(12)?,
    })
}
