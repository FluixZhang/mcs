use super::*;

// ---------------------------------------------------------------------------
// Core data types
// ---------------------------------------------------------------------------

/// A metadata provider. Order is significant for deterministic defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    #[default]
    Modrinth,
    CurseForge,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Modrinth => "modrinth",
            Provider::CurseForge => "curseforge",
        }
    }
}

/// The subset of file hashes providers index. All values are lower-case hex
/// except `murmur2` (the CurseForge 32-bit fingerprint); `murmur2` is stored as
/// its unsigned decimal value so it round-trips through JSON exactly.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHashes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha512: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub murmur2: Option<u32>,
}

impl FileHashes {
    /// Compute `sha1`, `sha512` and the CurseForge `murmur2` fingerprint from
    /// raw bytes. The scanner core already computes these from the jar; this is
    /// exposed for completeness and for tests.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            sha1: Some(lower_hex(&sha1::Sha1::digest(bytes))),
            sha512: Some(lower_hex(&sha2::Sha512::digest(bytes))),
            murmur2: Some(curseforge_fingerprint(bytes)),
        }
    }

    /// The physical cache identity: `sha512` > `sha1` > `murmur2`, lower-cased.
    pub fn cache_key(&self) -> Option<String> {
        if let Some(sha512) = self.sha512.as_ref().filter(|v| !v.is_empty()) {
            return Some(format!("sha512:{}", sha512.to_ascii_lowercase()));
        }
        if let Some(sha1) = self.sha1.as_ref().filter(|v| !v.is_empty()) {
            return Some(format!("sha1:{}", sha1.to_ascii_lowercase()));
        }
        self.murmur2.map(|m| format!("murmur2:{m}"))
    }
}

/// A platform hint recorded by the installer: the exact provider project/file
/// the file was installed from. It only affects *preference*; hash matching is
/// still authoritative.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformHint {
    pub provider: Provider,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl PlatformHint {
    /// Build a hint from the installer's recorded provider tag and ids, without
    /// depending on the installer module's types. The tag is matched
    /// case-insensitively against `"modrinth"` / `"curseforge"`; anything else
    /// returns `None` (a hint is never guessed). Empty id strings are dropped.
    pub fn from_record(
        provider: &str,
        project_id: Option<&str>,
        version_id: Option<&str>,
        file_id: Option<&str>,
        url: Option<&str>,
    ) -> Option<Self> {
        let provider = match provider.trim().to_ascii_lowercase().as_str() {
            "modrinth" => Provider::Modrinth,
            "curseforge" => Provider::CurseForge,
            _ => return None,
        };
        let id = |value: Option<&str>| {
            value.map(str::to_string).filter(|value| !value.trim().is_empty())
        };
        Some(Self {
            provider,
            project_id: id(project_id),
            version_id: id(version_id),
            file_id: id(file_id),
            url: id(url),
        })
    }
}

/// One file to enrich.
#[derive(Debug, Clone, Default)]
pub struct EnrichInput {
    pub hashes: FileHashes,
    pub platform_hint: Option<PlatformHint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrichStatus {
    /// At least one provider matched.
    Resolved,
    /// The queried, enabled providers authoritatively reported no match.
    NotFound,
    /// A provider could not be reached / returned an error.
    Error,
    /// Enrichment disabled or the input had no usable hash.
    Skipped,
}

impl Default for EnrichStatus {
    fn default() -> Self {
        EnrichStatus::Skipped
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IconStatus {
    /// Present and within TTL; reused without a request.
    Stored,
    /// Revalidated `304 Not Modified`.
    Revalidated,
    /// Newly downloaded.
    Downloaded,
    /// Download/revalidation failed.
    Failed,
    /// No icon URL was available.
    Missing,
}

impl Default for IconStatus {
    fn default() -> Self {
        IconStatus::Missing
    }
}

/// A locally stored icon (content-addressed by `sha256`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IconState {
    /// `sha256` hex of the stored bytes, or `None` when not stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    #[serde(default)]
    pub checked_ms: u64,
    #[serde(default)]
    pub ttl_ms: u64,
    #[serde(default)]
    pub status: IconStatus,
}

impl IconState {
    pub(super) fn is_fresh(&self, now: u64) -> bool {
        self.asset_key.is_some() && now < self.checked_ms.saturating_add(self.ttl_ms)
    }

    pub(super) fn stored(asset_key: String, mime: &str, bytes: u64, source_url: &str, now: u64, ttl_ms: u64) -> Self {
        Self {
            asset_key: Some(asset_key),
            mime: Some(mime.to_string()),
            bytes: Some(bytes),
            source_url: Some(source_url.to_string()),
            etag: None,
            last_modified: None,
            checked_ms: now,
            ttl_ms,
            status: IconStatus::Downloaded,
        }
    }
}


/// A verified provider match for one physical file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderMatch {
    pub provider: Provider,
    pub project_id: String,
    /// File/version facts are authoritative only after digest AND size recheck.
    /// Old cache rows without this field remain representable but unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_file: Option<crate::mod_platform::ExactFileMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependency_graph: Option<crate::platform_dependencies::Graph>,
    /// Direct project display cache only; never graph, compatibility or identity evidence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependency_names: Vec<ProjectName>,
    /// Modrinth display-only cache keyed by canonical release ID.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub release_labels: ReleaseCache,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_side: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_side: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloads: Option<u64>,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconState>,
    /// For CurseForge `murmur2` matches only: whether the provider-reported
    /// `sha1` agreed with the local `sha1` (collision guard). `None` when either
    /// side lacked a `sha1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_sha1: Option<bool>,
}

/// The enrichment outcome for one file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Enrichment {
    /// Content-addressed cache key (`sha512:…` / `sha1:…` / `murmur2:…`).
    pub key: String,
    pub file: FileHashes,
    /// Preferred provider: the recorded platform hint, else Modrinth when both
    /// matched, else whichever matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred: Option<Provider>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modrinth: Option<ProviderMatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curseforge: Option<ProviderMatch>,
    pub status: EnrichStatus,
    pub checked_ms: u64,
    /// Served entirely from cache without a network request.
    pub from_cache: bool,
    /// True when the last attempt failed but previous good data is still shown.
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch_error: Option<String>,
}

impl Enrichment {
    pub fn match_for(&self, provider: Provider) -> Option<&ProviderMatch> {
        match provider {
            Provider::Modrinth => self.modrinth.as_ref(),
            Provider::CurseForge => self.curseforge.as_ref(),
        }
    }

    pub fn has_data(&self) -> bool {
        self.modrinth.is_some() || self.curseforge.is_some()
    }
}

/// Per-call options.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnrichOptions {
    /// Bypass all TTLs and conditional icon requests (full re-download).
    pub force: bool,
}

/// Asset bytes plus the sniffed MIME type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetBytes {
    pub key: String,
    pub bytes: Vec<u8>,
    pub mime: String,
}

/// A validated provider icon plus its origin, handed to the scanner core so it
/// can persist the bytes in its own content-addressed store and serve them from
/// `GET /api/mod-assets/:key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedIcon {
    /// `sha256` of the bytes (the content address).
    pub asset_key: String,
    pub bytes: Vec<u8>,
    pub mime: String,
    pub source_url: Option<String>,
}

/// Icon source resolution, in priority order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IconSource {
    /// A stored icon from the named provider.
    Provider(Provider),
    /// A caller-supplied icon embedded in the local jar.
    Embedded,
    /// No icon available; the caller should render a placeholder.
    Placeholder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconResolution {
    pub source: IconSource,
    pub provider: Option<Provider>,
    pub asset_key: Option<String>,
    pub mime: Option<String>,
}

/// Resolve which icon to display. Priority: preferred provider -> other
/// provider -> caller-supplied embedded jar icon -> placeholder.
pub fn resolve_icon(enrichment: &Enrichment, embedded: Option<&IconState>) -> IconResolution {
    let order: Vec<Provider> = match enrichment.preferred {
        Some(p) => vec![p, if p == Provider::Modrinth { Provider::CurseForge } else { Provider::Modrinth }],
        None => vec![Provider::Modrinth, Provider::CurseForge],
    };
    for provider in order {
        if let Some(icon) = enrichment.match_for(provider).and_then(|m| m.icon.as_ref()) {
            if let Some(key) = icon.asset_key.as_ref() {
                return IconResolution {
                    source: IconSource::Provider(provider),
                    provider: Some(provider),
                    asset_key: Some(key.clone()),
                    mime: icon.mime.clone(),
                };
            }
        }
    }
    if let Some(icon) = embedded {
        if let Some(key) = icon.asset_key.as_ref() {
            return IconResolution {
                source: IconSource::Embedded,
                provider: None,
                asset_key: Some(key.clone()),
                mime: icon.mime.clone(),
            };
        }
    }
    IconResolution { source: IconSource::Placeholder, provider: None, asset_key: None, mime: None }
}

// ---------------------------------------------------------------------------
// Persisted platform associations + on-demand full description
// ---------------------------------------------------------------------------

/// The provider link ids persisted for one physical file. This is the
/// read-only view the scanner core uses to expose `?provider=...` requests
/// without re-deriving anything: both providers are kept independently, plus
/// the preferred one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderLink {
    pub provider: Provider,
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
}

/// The persisted associations for one hash: both providers plus preference.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedLinks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred: Option<Provider>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modrinth: Option<ProviderLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curseforge: Option<ProviderLink>,
}

impl CachedLinks {
    pub fn link_for(&self, provider: Provider) -> Option<&ProviderLink> {
        match provider {
            Provider::Modrinth => self.modrinth.as_ref(),
            Provider::CurseForge => self.curseforge.as_ref(),
        }
    }
}

/// Wire format of a fetched description body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DescriptionFormat {
    /// Modrinth `project.body` (Markdown).
    Markdown,
    /// CurseForge `mods/{id}/description` `data` (HTML).
    Html,
}

impl DescriptionFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            DescriptionFormat::Markdown => "markdown",
            DescriptionFormat::Html => "html",
        }
    }
}

/// A full description fetched live from a verified provider association.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModDescription {
    pub provider: Provider,
    pub project_id: String,
    pub format: DescriptionFormat,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub fetched_at: u64,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum EnrichmentError {
    #[error("enrichment cache error: {0}")]
    Cache(String),
    #[error("invalid asset key")]
    InvalidAssetKey,
    #[error("asset validation failed: {0}")]
    Asset(String),
    #[error("image content is not a supported format (PNG/JPEG/WebP/GIF)")]
    UnsupportedImage,
    #[error("{provider} description HTTP {status}: {message}")]
    DescriptionHttp { provider: &'static str, status: u16, message: String },
    #[error("invalid {provider} description response: {message}")]
    DescriptionSchema { provider: &'static str, message: &'static str },
    #[error("http transport error: {0}")]
    Transport(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// The file has no hash-verified association for the requested provider.
    #[error("no verified {provider} association for this file")]
    NoVerifiedAssociation { provider: &'static str },
    /// A provider project id failed the strict shape check; never used to build
    /// a path from untrusted input.
    #[error("invalid {provider} project id")]
    InvalidProviderId { provider: &'static str },
    /// CurseForge needs an API key; without one the request is not attempted.
    #[error("curseforge api key missing")]
    MissingApiKey,
    #[error("{provider} enrichment disabled by policy")]
    ProviderDisabled { provider: &'static str },
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct EnrichmentConfig {
    /// Master switch. When false, [`EnrichmentService::enrich_batch`] returns
    /// `Skipped` results without any IO.
    pub enabled: bool,
    /// Independent remote lookup switches; both default true for compatibility.
    pub modrinth_enabled: bool,
    pub curseforge_enabled: bool,
    /// Metadata cache directory (default `<data_root>/mod-metadata`).
    pub cache_dir: PathBuf,
    /// Content-addressed asset directory (default `<data_root>/mod-assets`).
    pub assets_dir: PathBuf,
    pub modrinth_base_url: String,
    pub curseforge_base_url: String,
    pub user_agent: String,
    pub ttl_days: u64,
    pub notfound_ttl_hours: u64,
    pub error_backoff_secs: u64,
    pub asset_ttl_days: u64,
    pub asset_max_bytes: u64,
    pub request_timeout: Duration,
    pub max_retries: u32,
    pub concurrency: usize,
    /// Shared HTTP cap; None preserves the legacy twice-file-concurrency default.
    pub http_concurrency: Option<usize>,
    pub max_redirects: usize,
    pub max_batch: usize,
    /// Hard size cap for a fetched full description (bytes).
    pub description_max_bytes: u64,
    pub allowed_asset_hosts: Vec<String>,
}

impl EnrichmentConfig {
    /// Build the default configuration for a service data root. The data root
    /// is the grandparent of the application database file (see
    /// `application::service::application_data_root`).
    pub fn new(data_root: impl Into<PathBuf>) -> Self {
        let data_root = data_root.into();
        Self {
            enabled: true,
            modrinth_enabled: true,
            curseforge_enabled: true,
            cache_dir: data_root.join(MOD_METADATA_DIR),
            assets_dir: data_root.join(MOD_ASSETS_DIR),
            modrinth_base_url: DEFAULT_MODRINTH_BASE_URL.to_string(),
            curseforge_base_url: DEFAULT_CURSEFORGE_BASE_URL.to_string(),
            user_agent: concat!("mcs-platform/", env!("CARGO_PKG_VERSION")).to_string(),
            ttl_days: DEFAULT_TTL_DAYS,
            notfound_ttl_hours: DEFAULT_NOTFOUND_TTL_HOURS,
            error_backoff_secs: DEFAULT_ERROR_BACKOFF_SECS,
            asset_ttl_days: DEFAULT_ASSET_TTL_DAYS,
            asset_max_bytes: DEFAULT_ASSET_MAX_BYTES,
            request_timeout: Duration::from_secs(DEFAULT_REQUEST_TIMEOUT_SECS),
            max_retries: DEFAULT_MAX_RETRIES,
            concurrency: DEFAULT_CONCURRENCY,
            http_concurrency: None,
            max_redirects: DEFAULT_MAX_REDIRECTS,
            max_batch: DEFAULT_MAX_BATCH,
            description_max_bytes: DEFAULT_DESCRIPTION_MAX_BYTES,
            allowed_asset_hosts: DEFAULT_ASSET_HOSTS.iter().map(|h| (*h).to_string()).collect(),
        }
    }

    /// Apply the environment overrides documented in the scanner design:
    /// `MCS_MODS_ENRICH`, `MCS_MODS_ENRICH_TTL_DAYS`, `MCS_MODS_ASSET_MAX_KB`
    /// `MCS_MODS_ENRICH_CONCURRENCY` (2–8), and `MCS_MODS_ASSET_CACHE_DAYS`. Invalid values are ignored (defaults
    /// stand) rather than failing startup.
    pub fn from_env(data_root: impl Into<PathBuf>) -> Self {
        let mut config = Self::new(data_root);
        if let Some(value) = env_bool("MCS_MODS_ENRICH") {
            config.enabled = value;
        }
        if let Some(value) = env_u64("MCS_MODS_ENRICH_TTL_DAYS") {
            config.ttl_days = value;
        }
        if let Some(value) = env_u64("MCS_MODS_ASSET_MAX_KB") {
            config.asset_max_bytes = value.saturating_mul(1024);
        }
        if let Some(value) = env_u64("MCS_MODS_ASSET_CACHE_DAYS") {
            config.asset_ttl_days = value;
        }
        if let Some(value) = env_u64("MCS_MODS_DESCRIPTION_MAX_KB") {
            config.description_max_bytes = value.saturating_mul(1024);
        }
        if let Some(value) = env_u64("MCS_MODS_ENRICH_CONCURRENCY") {
            config.concurrency = value.clamp(2, settings::MAX_FILE_CONCURRENCY as u64) as usize;
        }
        config
    }

    pub fn provider_enabled(&self, provider: Provider) -> bool {
        self.enabled && match provider {
            Provider::Modrinth => self.modrinth_enabled,
            Provider::CurseForge => self.curseforge_enabled,
        }
    }

    // Scope of the attempt, NOT proof that either provider matched or succeeded.
    pub(super) fn policy_stamp(&self) -> u8 {
        u8::from(self.provider_enabled(Provider::Modrinth))
            | (u8::from(self.provider_enabled(Provider::CurseForge)) << 1)
    }
    pub(super) fn cache_ttl_ms(&self) -> u64 {
        days_ms(self.ttl_days)
    }
    pub(super) fn notfound_ttl_ms(&self) -> u64 {
        hours_ms(self.notfound_ttl_hours)
    }
    pub(super) fn error_backoff_ms(&self) -> u64 {
        self.error_backoff_secs.saturating_mul(1000)
    }
    pub(super) fn asset_ttl_ms(&self) -> u64 {
        days_ms(self.asset_ttl_days)
    }
}

pub(super) fn env_bool(name: &str) -> Option<bool> {
    let raw = std::env::var(name).ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

pub(super) fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.trim().parse().ok()
}

// ---------------------------------------------------------------------------
// Transport abstraction
// ---------------------------------------------------------------------------

