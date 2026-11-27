use super::*;

// ---------------------------------------------------------------------------
// Persistent cache
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct CacheEntry {
    /// Missing on legacy caches: conservatively recheck under the current policy.
    #[serde(default)]
    pub(super) policy_stamp: Option<u8>,
    #[serde(default)]
    pub(super) file: FileHashes,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) modrinth: Option<ProviderMatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) curseforge: Option<ProviderMatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) preferred: Option<Provider>,
    /// When `modrinth`/`curseforge` were last confirmed.
    #[serde(default)]
    pub(super) data_checked_ms: u64,
    /// Absolute expiry of the confirmed data.
    #[serde(default)]
    pub(super) data_expires_ms: u64,
    #[serde(default)]
    pub(super) last_status: EnrichStatus,
    #[serde(default)]
    pub(super) last_attempt_ms: u64,
    /// While `now < notfound_until_ms`, a genuine "no match" is cached.
    #[serde(default)]
    pub(super) notfound_until_ms: u64,
    /// While `now < error_until_ms`, transport errors are not retried.
    #[serde(default)]
    pub(super) error_until_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_error: Option<String>,
}

impl CacheEntry {
    pub(super) fn has_data(&self) -> bool {
        self.modrinth.is_some() || self.curseforge.is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CacheFile {
    #[serde(default = "cache_schema")]
    pub(super) schema: u32,
    #[serde(default)]
    pub(super) entries: BTreeMap<String, CacheEntry>,
}

fn cache_schema() -> u32 {
    CACHE_SCHEMA
}

impl Default for CacheFile {
    fn default() -> Self {
        Self { schema: CACHE_SCHEMA, entries: BTreeMap::new() }
    }
}

/// Atomic, content-addressed JSON cache. The whole map lives in memory behind a
/// tokio mutex and is flushed with a same-directory temp file + `rename`.
pub(super) struct CacheStore {
    path: PathBuf,
    state: Mutex<CacheFile>,
}

impl CacheStore {
    pub(super) fn open(path: PathBuf) -> Result<Self, EnrichmentError> {
        let file = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<CacheFile>(&bytes).unwrap_or_else(|error| {
                tracing::warn!(%error, path = %path.display(), "Ignoring unreadable enrichment cache");
                CacheFile::default()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => CacheFile::default(),
            Err(error) => return Err(EnrichmentError::Cache(error.to_string())),
        };
        Ok(Self { path, state: Mutex::new(file) })
    }

    pub(super) async fn get(&self, key: &str) -> Option<CacheEntry> {
        self.state.lock().await.entries.get(key).cloned()
    }

    /// Insert `entry` unless a newer attempt is already recorded.
    pub(super) async fn put_if_newer(&self, key: String, entry: CacheEntry) {
        let mut state = self.state.lock().await;
        match state.entries.get(&key) {
            Some(existing) if existing.last_attempt_ms > entry.last_attempt_ms => {}
            _ => {
                state.entries.insert(key, entry);
            }
        }
    }

    pub(super) async fn save(&self) -> Result<(), EnrichmentError> {
        // Keep the lock through publication so saves cannot publish an older
        // snapshot after a newer one or race on a shared temporary filename.
        let state = self.state.lock().await;
        let encoded = serde_json::to_vec_pretty(&*state)?;
        atomic_write(&self.path, &encoded)?;
        Ok(())
    }
}

#[cfg(unix)]
pub(super) fn set_dir_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
}

#[cfg(not(unix))]
pub(super) fn set_dir_permissions(_path: &Path) {}

#[cfg(unix)]
pub(super) fn set_file_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644));
}

#[cfg(not(unix))]
pub(super) fn set_file_permissions(_path: &Path) {}

/// Publish a complete file atomically and durably with a unique same-directory
/// temporary file. The old file survives a failed write or rename.
pub(super) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), EnrichmentError> {
    use std::io::Write as _;
    let parent = path.parent().ok_or_else(|| EnrichmentError::Cache("missing parent".into()))?;
    std::fs::create_dir_all(parent)?;
    set_dir_permissions(parent);
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    set_file_permissions(tmp.path());
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|error| EnrichmentError::Io(error.error))?;
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Internal lookup result types
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
pub(super) struct LookupResult {
    pub(super) matched: Option<ProviderMatch>,
    /// The provider was reachable but authoritatively had no match.
    pub(super) not_found: bool,
    /// The provider could not be reached or returned a non-2xx/parse error.
    pub(super) failed: bool,
    pub(super) error: Option<String>,
}

impl LookupResult {
    pub(super) fn failed(error: impl Into<String>) -> Self {
        Self { matched: None, not_found: false, failed: true, error: Some(error.into()) }
    }
    pub(super) fn missing() -> Self {
        Self { matched: None, not_found: true, failed: false, error: None }
    }
}

