use super::*;

pub(super) fn dir_state_str(state: FileState) -> &'static str {
    match state {
        FileState::Enabled => "enabled",
        FileState::DisabledUser => "disabled_user",
        FileState::DisabledPlatform => "disabled_platform",
    }
}

pub(super) fn file_state_from_db(value: &str) -> (bool, bool) {
    match value {
        "enabled" => (true, false),
        "disabled_platform" => (false, true),
        _ => (false, false),
    }
}

pub(super) fn mime_extension(mime: &str) -> &'static str {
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

pub(super) fn read_cached_file(row: &rusqlite::Row<'_>) -> rusqlite::Result<CachedFile> {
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

pub(super) fn read_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<ScanRunView> {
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

pub(super) struct ScannerDb;

impl ScannerDb {
    pub(super) fn open(path: &Path) -> Result<Arc<Mutex<Connection>>, ScanError> {
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|error| ScanError::Db(error.to_string()))?;
        }
        let mut conn = Connection::open(path).map_err(ScanError::from)?;
        configure(&conn)?;
        migrate(&mut conn)?;
        Ok(Arc::new(Mutex::new(conn)))
    }

    pub(super) fn open_in_memory() -> Result<Arc<Mutex<Connection>>, ScanError> {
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

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

pub(super) fn new_id(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{}-{counter}", now_ms())
}

