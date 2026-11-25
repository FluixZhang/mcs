//! Cross-platform mod enrichment (P5) and content-addressed icon resources (P6).
//!
//! The scanner core owns module registration, storage-root resolution, durable
//! row wiring and the `/api/mod-assets/:key` route; this module owns provider
//! lookups, their persistent cache and validated local icon resources:
//!
//! * exact content-hash matching against Modrinth (`sha512`/`sha1`, batched via
//!   `POST /v2/version_files`) and CurseForge (`murmur2`, batched via
//!   `POST /v1/fingerprints/432`);
//! * a persistent, content-addressed JSON cache with positive TTL, short
//!   negative TTL and an error backoff that never overwrites good metadata;
//! * bounded, SSRF-safe icon downloads into a `sha256` content-addressed store.
//!
//! # Matching rules (non-negotiable)
//! * Only exact content hashes are used for file matching. **No filename/name fuzzy matching.**
//! * Separate catalog-only project navigation can use installer provenance or corroborated primary
//!   descriptor evidence. It is not a `ProviderMatch` and never supplies release or dependency facts.
//! * A recorded installer platform hint (when supplied) selects the *preferred*
//!   provider but never suppresses a verified match from the other platform.
//! * A CurseForge `murmur2` fingerprint is a hash of a *whitespace-stripped*
//!   file, so collisions are possible. When the returned CurseForge file
//!   carries a `sha1` and we have a local `sha1`, the two must agree; a
//!   mismatch is discarded (never surfaced as a match).
//!
//! # Storage layout (all under the configured service data root)
//! * `<data_root>/mod-metadata/enrichment-cache.json` — the metadata cache.
//! * `<data_root>/mod-assets/<first-two>/<sha256>.<ext>` — icon bytes (CR only
//!   in the sense that the scanner core serves them; this module never serves
//!   arbitrary files).
//!
//! Both directories are created `0755` and files written `0644` so the
//! container's `uid 1000` account can read and rewrite them. Writes are atomic
//! (temp file in the same directory + `rename`).
//!
//! # Safe defaults
//! | Setting | Default | Meaning |
//! |---|---|---|
//! | `ttl_days` | 30 | positive metadata TTL |
//! | `notfound_ttl_hours` | 6 | negative (genuine 404/empty) TTL |
//! | `error_backoff_secs` | 120 | avoid hammering after a transport error |
//! | `asset_ttl_days` | 180 | icon revalidation TTL |
//! | `asset_max_bytes` | 512 KiB | hard cap for a single icon |
//! | `request_timeout` | 30 s | per request |
//! | `max_retries` | 2 | retries on 429/503/timeout |
//! | `concurrency` | 4 | files/details/icons bounded (2–8 for sync) |
//! | `http_concurrency` | None | legacy: 2 × files; shared store default: 8 (1–16) |
//! | `max_redirects` | 3 | manual, re-validated redirects only |
//!
//! # Security
//! * API keys are read from the environment through [`ApiKeyProvider`] (core may
//!   adapt `crate::secret::EnvSecretStore`); a key is only ever placed in the
//!   `x-api-key` request header and is never logged or serialized.
//! * Asset URLs must be HTTPS, on the configured CDN allowlist, carry no
//!   userinfo/fragment and use the default port. Every redirect hop is
//!   re-validated and every host is DNS-resolved and rejected when it maps to a
//!   private/loopback/link-local/ULA address (DNS-rebinding guard).
//! * Only PNG/JPEG/WebP/GIF bytes (validated by magic bytes) are ever stored or
//!   served; SVG/HTML is rejected.
//!
//! # Integration with the scanner core (exact API)
//! The core registers the module (`pub mod mod_enrichment;`) and wires it in:
//! ```ignore
//! // `data_root` = grandparent of the application database file.
//! let enrichment = std::sync::Arc::new(
//!     mcs_backend::mod_enrichment::EnrichmentService::from_env(data_root)?,
//! );
//! let scanner = scanner.with_enrichment(enrichment); // Arc<dyn mod_scanner::ModEnrichment>
//! ```
//!
//! [`EnrichmentService`] implements [`crate::mod_scanner::ModEnrichment`]: the core
//! calls `enrich_file(EnrichmentInput)`, this module returns
//! `EnrichmentOutput { enrichment, icon: Option<AssetInput> }`, and the core
//! persists `icon.bytes` through its own content-addressed `store_asset` and sets
//! `enrichment.icon_asset_key`. This module also keeps a mirror copy under
//! `mod-assets` (same sha256 path) so icon ETag/Last-Modified survive for
//! conditional revalidation; both writers are idempotent for identical bytes.
//!
//! The richer entry points (`enrich_one`, `enrich_batch`, `enrich_one_with_icon`)
//! accept [`EnrichInput`] with an optional [`PlatformHint`] (the recorded installer
//! provenance, read from `.mcs/mod-provider-hints.json` via
//! `installer::staging::ModProviderHints::lookup`). The trait adapter reads
//! `EnrichmentInput::platform_hint` (of type `Option<PlatformHint>`) and forwards
//! it, so provider *preference* follows provenance while matching stays
//! hash-authoritative and all enabled platforms are queried. [`PlatformHint::from_record`]
//! builds one from the installer's raw fields (unknown provider tags return `None`).

use async_trait::async_trait;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::Digest as _;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

// ---------------------------------------------------------------------------
// Constants and public defaults
// ---------------------------------------------------------------------------

mod catalog_projects;
pub use catalog_projects::{CatalogEvidence, CatalogProject};
pub(crate) mod settings;
/// Modrinth v2 API base.
pub const DEFAULT_MODRINTH_BASE_URL: &str = crate::fetcher::sources::MR.1;
/// CurseForge v1 API base.
pub const DEFAULT_CURSEFORGE_BASE_URL: &str = crate::fetcher::sources::CF.1;
/// Positive metadata TTL (days).
pub const DEFAULT_TTL_DAYS: u64 = 30;
/// Negative ("definitively not found") TTL (hours).
pub const DEFAULT_NOTFOUND_TTL_HOURS: u64 = 6;
/// Cooldown after a transport/HTTP error (seconds) to respect rate limits.
pub const DEFAULT_ERROR_BACKOFF_SECS: u64 = 120;
/// Icon revalidation TTL (days).
pub const DEFAULT_ASSET_TTL_DAYS: u64 = 180;
/// Hard size cap for one icon (bytes): 512 KiB.
pub const DEFAULT_ASSET_MAX_BYTES: u64 = 512 * 1024;
/// Per-request timeout.
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;
/// Retries for 429/503/timeout.
pub const DEFAULT_MAX_RETRIES: u32 = 2;
/// Bounded fan-out for detail/icon fetches.
pub const DEFAULT_CONCURRENCY: usize = 4;
/// Maximum manual redirect hops for an asset.
pub const DEFAULT_MAX_REDIRECTS: usize = 3;
/// Maximum hashes per batch request (Modrinth tolerates more, CurseForge caps
/// the fingerprint payload; this keeps both well inside their limits).
pub const DEFAULT_MAX_BATCH: usize = 100;
/// Hard size cap for a fetched full description (bytes): 2 MiB.
pub const DEFAULT_DESCRIPTION_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// Cache subdirectory under the service data root.
pub const MOD_METADATA_DIR: &str = "mod-metadata";
/// Content-addressed asset subdirectory under the service data root.
pub const MOD_ASSETS_DIR: &str = "mod-assets";

const CACHE_FILE: &str = "enrichment-cache.json";
const CACHE_SCHEMA: u32 = 5;

/// Accepted image extensions and their MIME types, in a fixed order so asset
/// path lookup is deterministic.
const ASSET_EXTS: &[(&str, &str)] = &[
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("webp", "image/webp"),
    ("gif", "image/gif"),
];

/// Default icon CDN allowlist. Modrinth icons live on `cdn.modrinth.com` (and
/// occasionally `cdn-raw.modrinth.com`); CurseForge logos on
/// `media.forgecdn.net`/`edge.forgecdn.net`.
pub const DEFAULT_ASSET_HOSTS: &[&str] = &[
    "cdn.modrinth.com",
    "cdn-raw.modrinth.com",
    "mediafilez.forgecdn.net",
    "media.forgecdn.net",
    "edge.forgecdn.net",
];

fn hours_ms(h: u64) -> u64 {
    h.saturating_mul(3_600_000)
}
fn days_ms(d: u64) -> u64 {
    d.saturating_mul(86_400_000)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn lower_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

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
    fn is_fresh(&self, now: u64) -> bool {
        self.asset_key.is_some() && now < self.checked_ms.saturating_add(self.ttl_ms)
    }

    fn stored(asset_key: String, mime: &str, bytes: u64, source_url: &str, now: u64, ttl_ms: u64) -> Self {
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

mod release_labels;
pub use release_labels::{ReleaseCache, ReleaseLabel};
mod project_names;
pub use project_names::ProjectName;
pub(crate) use project_names::publisher_project;
pub(crate) use project_names::MAX_NAMES_PER_FILE;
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
    fn policy_stamp(&self) -> u8 {
        u8::from(self.provider_enabled(Provider::Modrinth))
            | (u8::from(self.provider_enabled(Provider::CurseForge)) << 1)
    }
    fn cache_ttl_ms(&self) -> u64 {
        days_ms(self.ttl_days)
    }
    fn notfound_ttl_ms(&self) -> u64 {
        hours_ms(self.notfound_ttl_hours)
    }
    fn error_backoff_ms(&self) -> u64 {
        self.error_backoff_secs.saturating_mul(1000)
    }
    fn asset_ttl_ms(&self) -> u64 {
        days_ms(self.asset_ttl_days)
    }
}

fn env_bool(name: &str) -> Option<bool> {
    let raw = std::env::var(name).ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.trim().parse().ok()
}

// ---------------------------------------------------------------------------
// Transport abstraction
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
}

impl HttpMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            HttpMethod::Get => "GET",
            HttpMethod::Post => "POST",
        }
    }
}

/// A normalized HTTP response. Header names are lower-cased.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("timeout")]
    Timeout,
    #[error("response exceeded the size cap")]
    TooLarge,
    #[error("network error: {0}")]
    Network(String),
}

/// Replaceable HTTP transport. Implementations MUST NOT follow redirects
/// automatically: asset redirects are validated hop-by-hop by this module.
#[async_trait]
pub trait HttpTransport: Send + Sync {
    async fn post_json(
        &self,
        url: &str,
        headers: &[(String, String)],
        body: &Value,
    ) -> Result<HttpResponse, TransportError>;

    /// Bounded POST response. Production overrides with streaming enforcement;
    /// custom/mock transports also get a defensive returned-body check.
    async fn post_json_bounded(&self, url: &str, headers: &[(String,String)], body: &Value, max_bytes: u64) -> Result<HttpResponse, TransportError> {
        let response=self.post_json(url,headers,body).await?;
        if response.body.len() as u64 > max_bytes { return Err(TransportError::TooLarge); }
        Ok(response)
    }
    async fn get(
        &self,
        url: &str,
        headers: &[(String, String)],
        max_bytes: u64,
    ) -> Result<HttpResponse, TransportError>;
}

/// Production transport backed by `reqwest` (rustls, no auto-redirect).
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    pub fn new(timeout: Duration) -> Result<Self, EnrichmentError> {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| EnrichmentError::Transport(error.to_string()))?;
        Ok(Self { client })
    }

    fn collect_headers(headers: &reqwest::header::HeaderMap) -> Vec<(String, String)> {
        headers
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_ascii_lowercase(),
                    value.to_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }
}

fn map_reqwest_error(error: reqwest::Error) -> TransportError {
    if error.is_timeout() {
        TransportError::Timeout
    } else {
        TransportError::Network(error.to_string())
    }
}

#[async_trait]
impl HttpTransport for ReqwestTransport {
    async fn post_json(
        &self,
        url: &str,
        headers: &[(String, String)],
        body: &Value,
    ) -> Result<HttpResponse, TransportError> {
        let mut request = self.client.post(url);
        for (name, value) in headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let response = request.json(body).send().await.map_err(map_reqwest_error)?;
        let status = response.status().as_u16();
        let headers = Self::collect_headers(response.headers());
        let body = response.bytes().await.map_err(map_reqwest_error)?.to_vec();
        Ok(HttpResponse { status, headers, body })
    }

    async fn post_json_bounded(&self, url: &str, headers: &[(String,String)], body: &Value, max_bytes: u64) -> Result<HttpResponse, TransportError> {
        let mut request=self.client.post(url);
        for (name,value) in headers { request=request.header(name.as_str(),value.as_str()); }
        let response=request.json(body).send().await.map_err(map_reqwest_error)?;
        let status=response.status().as_u16();
        let headers=Self::collect_headers(response.headers());
        if response.content_length().is_some_and(|length| length > max_bytes) { return Err(TransportError::TooLarge); }
        let mut stream=response.bytes_stream(); let mut buffer=Vec::new();
        while let Some(chunk)=stream.next().await {
            let chunk=chunk.map_err(map_reqwest_error)?;
            if buffer.len() as u64 + chunk.len() as u64 > max_bytes { return Err(TransportError::TooLarge); }
            buffer.extend_from_slice(&chunk);
        }
        Ok(HttpResponse {status,headers,body:buffer})
    }
    async fn get(
        &self,
        url: &str,
        headers: &[(String, String)],
        max_bytes: u64,
    ) -> Result<HttpResponse, TransportError> {
        let mut request = self.client.get(url);
        for (name, value) in headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let response = request.send().await.map_err(map_reqwest_error)?;
        let status = response.status().as_u16();
        let headers = Self::collect_headers(response.headers());
        if let Some(length) = response.content_length() {
            if length > max_bytes {
                return Err(TransportError::TooLarge);
            }
        }
        let mut stream = response.bytes_stream();
        let mut buffer = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(map_reqwest_error)?;
            if buffer.len() as u64 + chunk.len() as u64 > max_bytes {
                return Err(TransportError::TooLarge);
            }
            buffer.extend_from_slice(&chunk);
        }
        Ok(HttpResponse { status, headers, body: buffer })
    }
}

// ---------------------------------------------------------------------------
// API keys
// ---------------------------------------------------------------------------

/// Provides the CurseForge API key. Core may adapt
/// `crate::secret::EnvSecretStore`; the built-in implementation mirrors the
/// candidate env-var names used by the existing fetchers. A key is never logged
/// or serialized by this module.
pub trait ApiKeyProvider: Send + Sync {
    fn curseforge_api_key(&self) -> Option<String>;
}

/// Reads the CurseForge key from the environment (same candidates as
/// `crate::secret::EnvSecretStore`).
#[derive(Debug, Default, Clone, Copy)]
pub struct EnvApiKeyProvider;

impl ApiKeyProvider for EnvApiKeyProvider {
    fn curseforge_api_key(&self) -> Option<String> {
        for name in ["CURSE_FORGE_API_KEY", "CURSEFORGE_API_KEY"] {
            if let Ok(value) = std::env::var(name) {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
        None
    }
}

// ---------------------------------------------------------------------------
// DNS guard
// ---------------------------------------------------------------------------

/// Resolves a host to socket addresses so the SSRF guard can reject internal
/// targets and DNS-rebinding tricks. Tests inject a deterministic resolver.
#[async_trait]
pub trait DnsResolver: Send + Sync {
    async fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, String>;
}

/// Production resolver using the system resolver via `tokio`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemDnsResolver;

#[async_trait]
impl DnsResolver for SystemDnsResolver {
    async fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, String> {
        let addrs = tokio::net::lookup_host((host, 443u16))
            .await
            .map_err(|error| error.to_string())?
            .map(|addr| addr.ip())
            .collect::<Vec<_>>();
        if addrs.is_empty() {
            return Err("no addresses".to_string());
        }
        Ok(addrs)
    }
}

/// True for addresses that an outbound asset fetch must never reach.
pub fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_documentation()
                // Carrier-grade NAT 100.64.0.0/10
                || (v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]))
                // Benchmarking 198.18.0.0/15
                || (v4.octets()[0] == 198 && (18..20).contains(&v4.octets()[1]))
                // 240.0.0.0/4 reserved
                || v4.octets()[0] >= 240
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_ip(IpAddr::V4(mapped));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // Unique local fc00::/7
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                // Link-local fe80::/10
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

// ---------------------------------------------------------------------------
// Asset URL policy
// ---------------------------------------------------------------------------

/// Host allowlist + transport limits for outbound asset requests.
#[derive(Debug, Clone)]
pub struct AssetPolicy {
    pub allowed_hosts: Vec<String>,
    pub max_redirects: usize,
    pub max_bytes: u64,
}

impl AssetPolicy {
    fn host_allowed(&self, host: &str) -> bool {
        let host = host.to_ascii_lowercase();
        self.allowed_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&host))
    }
}

/// A validated absolute URL plus its lower-cased host.
#[derive(Debug, Clone)]
pub struct ValidatedUrl {
    pub url: reqwest::Url,
    pub host: String,
}

impl ValidatedUrl {
    pub fn as_str(&self) -> &str {
        self.url.as_str()
    }
}

/// Validate an asset URL against the policy. Rejects: non-HTTPS, userinfo,
/// non-default ports, fragments and hosts outside the allowlist.
pub fn validate_asset_url(raw: &str, policy: &AssetPolicy) -> Result<ValidatedUrl, EnrichmentError> {
    // Parse with a base so relative-ish inputs fail cleanly rather than panic.
    let url = reqwest::Url::parse(raw).map_err(|_| EnrichmentError::Asset("unparseable URL".into()))?;
    if url.scheme() != "https" {
        return Err(EnrichmentError::Asset("asset URL must use HTTPS".into()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(EnrichmentError::Asset("asset URL must not carry credentials".into()));
    }
    if url.fragment().is_some() {
        return Err(EnrichmentError::Asset("asset URL must not carry a fragment".into()));
    }
    let port_ok = matches!(url.port(), None | Some(443));
    if !port_ok {
        return Err(EnrichmentError::Asset("asset URL must use the default HTTPS port".into()));
    }
    let host = url
        .host_str()
        .ok_or_else(|| EnrichmentError::Asset("asset URL has no host".into()))?
        .to_ascii_lowercase();
    if !policy.host_allowed(&host) {
        return Err(EnrichmentError::Asset(format!("host '{host}' is not on the asset CDN allowlist")));
    }
    Ok(ValidatedUrl { url, host })
}

// ---------------------------------------------------------------------------
// Image validation
// ---------------------------------------------------------------------------

/// Sniff an image MIME type from magic bytes. Returns `None` for anything that
/// is not PNG/JPEG/WebP/GIF (SVG, HTML, JSON, …).
pub fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    None
}

fn extension_for_mime(mime: &str) -> Option<&'static str> {
    ASSET_EXTS.iter().find(|(_, m)| *m == mime).map(|(ext, _)| *ext)
}

// ---------------------------------------------------------------------------
// Persistent cache
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CacheEntry {
    /// Missing on legacy caches: conservatively recheck under the current policy.
    #[serde(default)]
    policy_stamp: Option<u8>,
    #[serde(default)]
    file: FileHashes,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    modrinth: Option<ProviderMatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    curseforge: Option<ProviderMatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preferred: Option<Provider>,
    /// When `modrinth`/`curseforge` were last confirmed.
    #[serde(default)]
    data_checked_ms: u64,
    /// Absolute expiry of the confirmed data.
    #[serde(default)]
    data_expires_ms: u64,
    #[serde(default)]
    last_status: EnrichStatus,
    #[serde(default)]
    last_attempt_ms: u64,
    /// While `now < notfound_until_ms`, a genuine "no match" is cached.
    #[serde(default)]
    notfound_until_ms: u64,
    /// While `now < error_until_ms`, transport errors are not retried.
    #[serde(default)]
    error_until_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_error: Option<String>,
}

impl CacheEntry {
    fn has_data(&self) -> bool {
        self.modrinth.is_some() || self.curseforge.is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheFile {
    #[serde(default = "cache_schema")]
    schema: u32,
    #[serde(default)]
    entries: BTreeMap<String, CacheEntry>,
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
struct CacheStore {
    path: PathBuf,
    state: Mutex<CacheFile>,
}

impl CacheStore {
    fn open(path: PathBuf) -> Result<Self, EnrichmentError> {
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

    async fn get(&self, key: &str) -> Option<CacheEntry> {
        self.state.lock().await.entries.get(key).cloned()
    }

    /// Insert `entry` unless a newer attempt is already recorded.
    async fn put_if_newer(&self, key: String, entry: CacheEntry) {
        let mut state = self.state.lock().await;
        match state.entries.get(&key) {
            Some(existing) if existing.last_attempt_ms > entry.last_attempt_ms => {}
            _ => {
                state.entries.insert(key, entry);
            }
        }
    }

    async fn save(&self) -> Result<(), EnrichmentError> {
        // Keep the lock through publication so saves cannot publish an older
        // snapshot after a newer one or race on a shared temporary filename.
        let state = self.state.lock().await;
        let encoded = serde_json::to_vec_pretty(&*state)?;
        atomic_write(&self.path, &encoded)?;
        Ok(())
    }
}

#[cfg(unix)]
fn set_dir_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
}

#[cfg(not(unix))]
fn set_dir_permissions(_path: &Path) {}

#[cfg(unix)]
fn set_file_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644));
}

#[cfg(not(unix))]
fn set_file_permissions(_path: &Path) {}

/// Publish a complete file atomically and durably with a unique same-directory
/// temporary file. The old file survives a failed write or rename.
fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), EnrichmentError> {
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
struct LookupResult {
    matched: Option<ProviderMatch>,
    /// The provider was reachable but authoritatively had no match.
    not_found: bool,
    /// The provider could not be reached or returned a non-2xx/parse error.
    failed: bool,
    error: Option<String>,
}

impl LookupResult {
    fn failed(error: impl Into<String>) -> Self {
        Self { matched: None, not_found: false, failed: true, error: Some(error.into()) }
    }
    fn missing() -> Self {
        Self { matched: None, not_found: true, failed: false, error: None }
    }
}

// ---------------------------------------------------------------------------
// The service
// ---------------------------------------------------------------------------

/// Cross-platform enrichment service. Cheap to clone the `Arc` around it; all
/// state is inside `Arc`/`Mutex`.
pub struct EnrichmentService {
    config: EnrichmentConfig,
    cache: CacheStore,
    transport: Arc<dyn HttpTransport>,
    dns: Arc<dyn DnsResolver>,
    keys: Arc<dyn ApiKeyProvider>,
    // Serialize only overlapping content keys, not unrelated files. Weak entries
    // keep the registry bounded; the registry lock is never held during IO.
    enrichment_locks: Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>,
    api_cooldowns: Mutex<HashMap<String, tokio::time::Instant>>,
    // Shared across batches, scanner instances, provider details and icons:
    // file fan-out must not multiply into unbounded transport fan-out.
    request_slots: tokio::sync::Semaphore,
}

impl EnrichmentService {
    /// Build a service with the production transport, system DNS and
    /// environment API-key provider.
    pub fn new(config: EnrichmentConfig) -> Result<Self, EnrichmentError> {
        let cache = CacheStore::open(config.cache_dir.join(CACHE_FILE))?;
        let transport = Arc::new(ReqwestTransport::new(config.request_timeout)?);
        let request_slots = tokio::sync::Semaphore::new(config.http_concurrency
            .unwrap_or(2 * config.concurrency.clamp(2, settings::MAX_FILE_CONCURRENCY))
            .clamp(1, settings::MAX_HTTP_CONCURRENCY));
        Ok(Self {
            config,
            cache,
            transport,
            dns: Arc::new(SystemDnsResolver),
            keys: Arc::new(EnvApiKeyProvider),
            enrichment_locks: Mutex::new(HashMap::new()),
            api_cooldowns: Mutex::new(HashMap::new()),
            request_slots,
        })
    }

    /// Replace the transport (tests, or a caller-supplied client).
    pub fn with_transport(mut self, transport: Arc<dyn HttpTransport>) -> Self {
        self.transport = transport;
        self
    }

    /// Replace the DNS resolver (tests).
    pub fn with_dns(mut self, dns: Arc<dyn DnsResolver>) -> Self {
        self.dns = dns;
        self
    }

    fn curseforge_headers(&self) -> Option<Vec<(String, String)>> {
        if !crate::fetcher::sources::official_cf(&self.config.curseforge_base_url) { return Some(Vec::new()); }
        self.keys.curseforge_api_key().map(|key| vec![("x-api-key".into(), key)])
    }

    /// Replace the API-key provider (core may adapt the fetcher's secret store).
    pub fn with_api_keys(mut self, keys: Arc<dyn ApiKeyProvider>) -> Self {
        self.keys = keys;
        self
    }

    pub fn config(&self) -> &EnrichmentConfig {
        &self.config
    }

    // -- cache key helpers ---------------------------------------------------

    fn key_for(hashes: &FileHashes) -> Option<String> {
        hashes.cache_key()
    }

    // -- public enrichment API ----------------------------------------------

    pub async fn enrich_one(
        &self,
        input: EnrichInput,
        options: EnrichOptions,
    ) -> Result<Enrichment, EnrichmentError> {
        let mut results = self.enrich_batch(std::slice::from_ref(&input), options).await?;
        results
            .pop()
            .ok_or_else(|| EnrichmentError::Cache("empty batch result".into()))
    }

    /// Enrich one file and additionally return the resolved provider icon's
    /// bytes. The scanner core uses this so *it* owns the asset store and the
    /// `/api/mod-assets/:key` route; this module only guarantees the bytes are
    /// a validated PNG/JPEG/WebP/GIF image.
    pub async fn enrich_one_with_icon(
        &self,
        input: EnrichInput,
        options: EnrichOptions,
    ) -> Result<(Enrichment, Option<ResolvedIcon>), EnrichmentError> {
        let enrichment = self.enrich_one(input, options).await?;
        let icon = self.resolve_icon_bytes(&enrichment).await?;
        Ok((enrichment, icon))
    }

    /// Download image bytes with the same CDN/DNS/redirect/size policy as mod
    /// icons, without exposing the source URL or writing a shared asset cache.
    pub async fn download_icon_bytes(&self, url: &str) -> Result<AssetBytes, EnrichmentError> {
        let policy = AssetPolicy { allowed_hosts: self.config.allowed_asset_hosts.clone(), max_redirects: self.config.max_redirects, max_bytes: self.config.asset_max_bytes };
        let response = self.fetch_bounded(url, &[("user-agent".into(), self.config.user_agent.clone())], &policy).await?;
        if !(200..300).contains(&response.status) { return Err(EnrichmentError::Asset("icon unavailable".into())) }
        let mime = sniff_image_mime(&response.body).ok_or(EnrichmentError::UnsupportedImage)?;
        Ok(AssetBytes { key: lower_hex(&sha2::Sha256::digest(&response.body)), bytes: response.body, mime: mime.into() })
    }

    async fn resolve_icon_bytes(
        &self,
        enrichment: &Enrichment,
    ) -> Result<Option<ResolvedIcon>, EnrichmentError> {
        let resolution = resolve_icon(enrichment, None);
        let asset_key = match resolution.asset_key {
            Some(key) => key,
            None => return Ok(None),
        };
        let Some(asset) = self.read_asset(&asset_key).await? else {
            return Ok(None);
        };
        let source_url = match resolution.source {
            IconSource::Provider(provider) => enrichment
                .match_for(provider)
                .and_then(|matched| matched.icon.as_ref())
                .and_then(|icon| icon.source_url.clone()),
            _ => None,
        };
        Ok(Some(ResolvedIcon {
            asset_key,
            bytes: asset.bytes,
            mime: asset.mime,
            source_url,
        }))
    }

    /// Enrich a batch of files. The returned vector is index-aligned with
    /// `inputs`. Network failures are captured per input; the only `Err` values
    /// are storage failures.
    pub async fn enrich_batch(
        &self,
        inputs: &[EnrichInput],
        options: EnrichOptions,
    ) -> Result<Vec<Enrichment>, EnrichmentError> {
        // Sorted acquisition also makes overlapping multi-file batches safe.
        let mut keys: Vec<_> = inputs.iter().filter_map(|i| Self::key_for(&i.hashes)).collect();
        keys.sort();
        keys.dedup();
        let locks: Vec<_> = {
            let mut registry = self.enrichment_locks.lock().await;
            registry.retain(|_, lock| lock.strong_count() > 0);
            keys.into_iter().map(|key| {
                let lock = registry.get(&key).and_then(std::sync::Weak::upgrade)
                    .unwrap_or_else(|| Arc::new(Mutex::new(())));
                registry.insert(key, Arc::downgrade(&lock));
                lock
            }).collect()
        };
        let mut _guards = Vec::with_capacity(locks.len());
        for lock in &locks { _guards.push(lock.lock().await); }
        let now = now_ms();
        let mut cache_changed = false;
        let mut results: Vec<Enrichment> = vec![Enrichment::default(); inputs.len()];
        let mut pending: Vec<usize> = Vec::new();

        for (idx, input) in inputs.iter().enumerate() {
            let Some(key) = Self::key_for(&input.hashes) else {
                results[idx] = Enrichment {
                    key: String::new(),
                    file: input.hashes.clone(),
                    status: EnrichStatus::Skipped,
                    checked_ms: now,
                    ..Default::default()
                };
                continue;
            };
            if (!self.config.provider_enabled(Provider::Modrinth)
                || ![input.hashes.sha512.as_deref(), input.hashes.sha1.as_deref()].into_iter().flatten().any(|h| !h.is_empty()))
                && (!self.config.provider_enabled(Provider::CurseForge) || input.hashes.murmur2.is_none()) {
                results[idx] = Enrichment {
                    key,
                    file: input.hashes.clone(),
                    status: EnrichStatus::Skipped,
                    checked_ms: now,
                    ..Default::default()
                };
                continue;
            }
            let entry = self.cache.get(&key).await;
            match self.decide(entry.as_ref(), options.force, now) {
                Decision::Serve => {
                    let mut entry = entry.expect("served entry exists");
                    // Preference follows instance provenance even on a cache hit.
                    if input.platform_hint.is_some() {
                        entry.preferred = choose_preferred(input.platform_hint.as_ref(), entry.modrinth.as_ref(), entry.curseforge.as_ref());
                    }
                    let mut enrichment = self.build_for_policy(key.clone(), input.hashes.clone(), &entry, true);
                    // Icon TTL and missing/corrupt local files are independent of
                    // metadata TTL; no provider metadata refresh is necessary.
                    self.ensure_icons(&mut enrichment, false, Some(&entry)).await;
                    self.update_visible_icons(&mut entry, &enrichment);
                    self.cache.put_if_newer(key, entry).await;
                    cache_changed = true;
                    results[idx] = enrichment;
                }
                Decision::Fetch => pending.push(idx),
            }
        }

        if pending.is_empty() {
            if cache_changed { self.cache.save().await?; }
            return Ok(results);
        }

        // Group pending hashes for batch lookups.
        let mut sha512_group: Vec<(usize, String)> = Vec::new();
        let mut sha1_group: Vec<(usize, String)> = Vec::new();
        let mut murmur_group: Vec<(usize, u32)> = Vec::new();
        for &idx in &pending {
            let hashes = &inputs[idx].hashes;
            match hashes.sha512.as_deref().filter(|v| !v.is_empty()) {
                Some(value) => sha512_group.push((idx, value.to_ascii_lowercase())),
                None => {
                    if let Some(value) = hashes.sha1.as_deref().filter(|v| !v.is_empty()) {
                        sha1_group.push((idx, value.to_ascii_lowercase()));
                    }
                }
            }
            if let Some(fp) = hashes.murmur2 {
                murmur_group.push((idx, fp));
            }
        }

        // Both exact-file providers are independent. Never wait for one before
        // starting the other, and never follow dependency URLs from either result.
        let (modrinth, curseforge) = tokio::join!(
            self.modrinth_lookup(&sha512_group, &sha1_group, &inputs),
            self.curseforge_lookup(&murmur_group, &inputs),
        );
        let mut icon_jobs = Vec::with_capacity(pending.len());
        for &idx in &pending {
            let input = &inputs[idx];
            let key = Self::key_for(&input.hashes).expect("pending inputs have a key");
            let previous = self.cache.get(&key).await;
            let mr = modrinth.get(&idx).cloned().unwrap_or_default();
            let cf = curseforge.get(&idx).cloned().unwrap_or_default();

            let any_match = mr.matched.is_some() || cf.matched.is_some();
            let any_failed = mr.failed || cf.failed;
            let any_not_found = mr.not_found || cf.not_found;

            let mut entry = previous.clone().unwrap_or_default();
            entry.file = input.hashes.clone();
            entry.last_attempt_ms = now;
            entry.policy_stamp = Some(self.config.policy_stamp());

            let status;
            if any_match {
                // One provider's success must not erase the other's durable
                // association during an outage or when it was not queried.
                if mr.matched.is_some() || mr.not_found { entry.modrinth = mr.matched.clone(); }
                if cf.matched.is_some() || cf.not_found { entry.curseforge = cf.matched.clone(); }
                entry.preferred = choose_preferred(
                    input.platform_hint.as_ref(),
                    entry.modrinth.as_ref(),
                    entry.curseforge.as_ref(),
                );
                entry.data_checked_ms = now;
                entry.data_expires_ms = now.saturating_add(self.config.cache_ttl_ms());
                entry.notfound_until_ms = 0;
                entry.error_until_ms = if any_failed { now.saturating_add(self.config.error_backoff_ms()) } else { 0 };
                entry.last_error = [mr.error.clone().map(|e| format!("Modrinth: {e}")), cf.error.clone().map(|e| format!("CurseForge: {e}"))]
                    .into_iter().flatten().reduce(|a, b| format!("{a}; {b}"));
                status = EnrichStatus::Resolved;
            } else if any_not_found && !any_failed {
                // Authoritative "no match": reset to a short negative cache.
                if mr.not_found { entry.modrinth = None; }
                if cf.not_found { entry.curseforge = None; }
                entry.preferred = choose_preferred(input.platform_hint.as_ref(), entry.modrinth.as_ref(), entry.curseforge.as_ref());
                entry.data_checked_ms = now;
                entry.data_expires_ms = 0;
                entry.notfound_until_ms = now.saturating_add(self.config.notfound_ttl_ms());
                entry.error_until_ms = 0;
                entry.last_error = None;
                status = EnrichStatus::NotFound;
            } else {
                // Timeout/error is NOT "not found": never overwrite good data.
                entry.error_until_ms = now.saturating_add(self.config.error_backoff_ms());
                let error = mr.error.or(cf.error).unwrap_or_else(|| "upstream error".to_string());
                entry.last_error = Some(error.clone());
                status = EnrichStatus::Error;
            }
            entry.last_status = status;

            let enrichment = self.build_for_policy(key.clone(), input.hashes.clone(), &entry, false);
            icon_jobs.push((idx, key, entry, enrichment, previous));
        }

        let force = options.force;
        let mut resolved_icons = futures_util::stream::iter(icon_jobs.into_iter().map(
            |(idx, key, mut entry, mut enrichment, previous)| async move {
                self.ensure_icons(&mut enrichment, force, previous.as_ref()).await;
                self.update_visible_icons(&mut entry, &enrichment);
                entry.preferred = enrichment.preferred;
                (idx, key, entry, enrichment)
            },
        ))
        .buffer_unordered(self.config.concurrency.clamp(1, settings::MAX_FILE_CONCURRENCY));

        while let Some((idx, key, entry, enrichment)) = resolved_icons.next().await {
            self.cache.put_if_newer(key, entry).await;
            self.cache.save().await?;
            results[idx] = enrichment;
        }

        Ok(results)
    }

    // -- cache decision ------------------------------------------------------

    // Keep historical associations in the cache, but never expose a disabled
    // provider as part of this attempt or refresh its icon over HTTP.
    fn build_for_policy(&self, key: String, file: FileHashes, entry: &CacheEntry, from_cache: bool) -> Enrichment {
        let mut visible = entry.clone();
        if !self.config.provider_enabled(Provider::Modrinth) { visible.modrinth = None; }
        if !self.config.provider_enabled(Provider::CurseForge) { visible.curseforge = None; }
        if visible.preferred.is_some_and(|p| !self.config.provider_enabled(p)) {
            visible.preferred = choose_preferred(None, visible.modrinth.as_ref(), visible.curseforge.as_ref());
        }
        build_enrichment(key, file, &visible, from_cache)
    }

    fn update_visible_icons(&self, entry: &mut CacheEntry, enrichment: &Enrichment) {
        if self.config.provider_enabled(Provider::Modrinth) { entry.modrinth = enrichment.modrinth.clone(); }
        if self.config.provider_enabled(Provider::CurseForge) { entry.curseforge = enrichment.curseforge.clone(); }
    }
    fn decide(&self, entry: Option<&CacheEntry>, force: bool, now: u64) -> Decision {
        if force {
            return Decision::Fetch;
        }
        let Some(entry) = entry else {
            return Decision::Fetch;
        };
        if entry.policy_stamp != Some(self.config.policy_stamp()) {
            return Decision::Fetch;
        }
        if entry.last_error.is_some() {
            return if now < entry.error_until_ms { Decision::Serve } else { Decision::Fetch };
        }
        let incomplete_graph = [entry.modrinth.as_ref().filter(|_| self.config.modrinth_enabled), entry.curseforge.as_ref().filter(|_| self.config.curseforge_enabled)].into_iter().flatten().any(|m| m.dependency_graph.as_ref().is_some_and(|g| !g.complete));
        if incomplete_graph && now.saturating_sub(entry.last_attempt_ms) >= self.config.error_backoff_ms().max(120_000) && now >= entry.error_until_ms { return Decision::Fetch }
        let has_data = (self.config.modrinth_enabled && entry.modrinth.is_some())
            || (self.config.curseforge_enabled && entry.curseforge.is_some());
        if has_data && now < entry.data_expires_ms {
            return Decision::Serve;
        }
        if !has_data && entry.last_status == EnrichStatus::NotFound && now < entry.notfound_until_ms {
            return Decision::Serve;
        }
        if !has_data && now < entry.error_until_ms {
            return Decision::Serve;
        }
        if has_data && now < entry.error_until_ms {
            // Serve the good data while backing off; a re-check is allowed only
            // after the backoff window.
            return Decision::Serve;
        }
        Decision::Fetch
    }

    // -- Modrinth ------------------------------------------------------------

    async fn modrinth_lookup(
        &self,
        sha512_group: &[(usize, String)],
        sha1_group: &[(usize, String)],
        inputs: &[EnrichInput],
    ) -> HashMap<usize, LookupResult> {
        let mut out: HashMap<usize, LookupResult> = HashMap::new();
        if !self.config.provider_enabled(Provider::Modrinth) { return out; }
        if !sha512_group.is_empty() {
            self.modrinth_batch(sha512_group, "sha512", inputs, &mut out).await;
        }
        if !sha1_group.is_empty() {
            self.modrinth_batch(sha1_group, "sha1", inputs, &mut out).await;
        }
        out
    }

    async fn modrinth_batch(
        &self,
        group: &[(usize, String)],
        algorithm: &str,
        inputs: &[EnrichInput],
        out: &mut HashMap<usize, LookupResult>,
    ) {
        for chunk in group.chunks(self.config.max_batch.max(1)) {
            let hashes: Vec<String> = chunk.iter().map(|(_, hash)| hash.clone()).collect();
            let url = format!("{}/version_files", self.config.modrinth_base_url.trim_end_matches('/'));
            let body = json!({ "hashes": hashes, "algorithm": algorithm });
            let response = match self.api_post(&url, &[], &body).await {
                Ok(response) => response,
                Err(error) => {
                    let message = error.to_string();
                    for (idx, _) in chunk {
                        out.insert(*idx, LookupResult::failed(message.clone()));
                    }
                    continue;
                }
            };
            if response.status == 404 {
                for (idx, _) in chunk {
                    out.insert(*idx, LookupResult::missing());
                }
                continue;
            }
            if !(200..300).contains(&response.status) {
                let message = format!("modrinth HTTP {}", response.status);
                for (idx, _) in chunk {
                    out.insert(*idx, LookupResult::failed(message.clone()));
                }
                continue;
            }
            let parsed: Value = match serde_json::from_slice(&response.body) {
                Ok(value) => value,
                Err(error) => {
                    let message = format!("modrinth parse: {error}");
                    for (idx, _) in chunk {
                        out.insert(*idx, LookupResult::failed(message.clone()));
                    }
                    continue;
                }
            };
            let Some(map) = parsed.as_object() else {
                for (idx, _) in chunk {
                    out.insert(*idx, LookupResult::missing());
                }
                continue;
            };

            // Collect the project ids we still need details for.
            let mut wanted_projects: Vec<(usize, String, String, Value)> = Vec::new(); // idx, hash, project_id, version
            for (idx, hash) in chunk {
                let Some(version) = map.get(hash) else {
                    out.insert(*idx, LookupResult::missing());
                    continue;
                };
                let project_id = version
                    .get("project_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                if project_id.is_empty() {
                    out.insert(*idx, LookupResult::missing());
                    continue;
                }
                wanted_projects.push((*idx, hash.clone(), project_id, version.clone()));
            }

            let projects = self.modrinth_projects(&wanted_projects).await;
            for (idx, hash, project_id, version) in wanted_projects {
                let detail = projects.get(&project_id).cloned();
                let mut matched = build_modrinth_match(&project_id, &version, detail.as_ref(), inputs[idx].platform_hint.as_ref());
                matched.exact_file = crate::mod_platform::modrinth_file_facts(&version, algorithm, &hash);
                out.insert(idx, LookupResult { matched: Some(matched), not_found: false, failed: false, error: None });
            }
        }
    }

    /// Fetch (and de-duplicate) Modrinth project + team details with bounded
    /// concurrency. Missing details are not fatal: the hash match still stands.
    async fn modrinth_projects(
        &self,
        wanted: &[(usize, String, String, Value)],
    ) -> HashMap<String, Value> {
        let unique: Vec<String> = {
            let mut set: HashSet<String> = HashSet::new();
            let mut ordered = Vec::new();
            for (_, _, project_id, _) in wanted {
                if set.insert(project_id.clone()) {
                    ordered.push(project_id.clone());
                }
            }
            ordered
        };
        let base = self.config.modrinth_base_url.trim_end_matches('/').to_string();
        let mut map = HashMap::new();
        if unique.len() > 1 {
            let pct = |raw: &str| -> String {
                let mut out = String::with_capacity(raw.len() * 2);
                for b in raw.bytes() {
                    if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                        out.push(b as char);
                    } else {
                        out.push_str(&format!("%{b:02X}"));
                    }
                }
                out
            };
            let mut teams = Vec::new();
            let mut team_seen = HashSet::new();
            for chunk in unique.chunks(self.config.max_batch.max(1)) {
                let ids_json = serde_json::to_string(chunk).unwrap_or_else(|_| "[]".into());
                let batch_url = format!("{base}/projects?ids={}", pct(&ids_json));
                if let Ok(resp) = self.api_get(&batch_url, &[], 4 * 1024 * 1024).await {
                    if (200..300).contains(&resp.status) {
                        if let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(&resp.body) {
                            for item in items {
                                if let Some(pid) = item.get("id").and_then(|v| v.as_str()).map(str::to_string) {
                                    if let Some(t) = item.get("team").and_then(|v| v.as_str()).map(str::to_string) {
                                        if team_seen.insert(t.clone()) {
                                            teams.push(t);
                                        }
                                    }
                                    map.insert(pid, item);
                                }
                            }
                        }
                    }
                }
            }
            if !teams.is_empty() {
                let mut team_authors: HashMap<String, String> = HashMap::new();
                for chunk in teams.chunks(self.config.max_batch.max(1)) {
                    let t_json = serde_json::to_string(chunk).unwrap_or_else(|_| "[]".into());
                    let t_url = format!("{base}/teams?ids={}", pct(&t_json));
                    if let Ok(t_resp) = self.api_get(&t_url, &[], 4 * 1024 * 1024).await {
                        if (200..300).contains(&t_resp.status) {
                            if let Ok(Value::Array(groups)) = serde_json::from_slice::<Value>(&t_resp.body) {
                                for group in groups {
                                    let Some(members) = group.as_array() else { continue };
                                    let Some(tid) = members.first().and_then(|m| m.get("team_id")).and_then(|v| v.as_str()) else { continue };
                                    let pick = members
                                        .iter()
                                        .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("Owner"))
                                        .or_else(|| members.first());
                                    if let Some(author) = pick
                                        .and_then(|m| m.get("user"))
                                        .and_then(|u| u.get("name").or_else(|| u.get("username")))
                                        .and_then(|v| v.as_str())
                                        .filter(|s| !s.is_empty())
                                    {
                                        team_authors.insert(tid.to_string(), author.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
                for val in map.values_mut() {
                    if let Some(tid) = val.get("team").and_then(|v| v.as_str()).map(str::to_string) {
                        if let Some(author) = team_authors.get(&tid) {
                            if let Some(obj) = val.as_object_mut() {
                                obj.insert("mcs_author".to_string(), Value::String(author.clone()));
                            }
                        }
                    }
                }
            }
            if !map.is_empty() {
                return map;
            }
        }

        let results = futures_util::stream::iter(unique.into_iter().map(|project_id| {
            let url = format!("{base}/project/{project_id}");
            async move {
                let response = self.api_get(&url, &[], 1024 * 1024).await?;
                if !(200..300).contains(&response.status) {
                    return Err::<(String, Value), EnrichmentError>(EnrichmentError::Transport(format!("modrinth project HTTP {}", response.status)));
                }
                let value: Value = serde_json::from_slice(&response.body)?;
                Ok::<(String, Value), EnrichmentError>((project_id, value))
            }
        }))
        .buffer_unordered(self.config.concurrency.clamp(1, settings::MAX_FILE_CONCURRENCY))
        .collect::<Vec<_>>()
        .await;

        for result in results {
            match result {
                Ok((project_id, mut value)) => {
                    // Best-effort team lookup for an author name.
                    if let Some(team) = value.get("team").and_then(|v| v.as_str()).map(str::to_string) {
                        if let Ok(author) = self.modrinth_team_author(&team).await {
                            if let Some(object) = value.as_object_mut() {
                                object.insert("mcs_author".to_string(), Value::String(author));
                            }
                        }
                    }
                    map.insert(project_id, value);
                }
                Err(error) => {
                    tracing::debug!(%error, "Modrinth project detail fetch failed");
                }
            }
        }
        map
    }

    async fn modrinth_team_author(&self, team_id: &str) -> Result<String, EnrichmentError> {
        let url = format!(
            "{}/team/{}/members",
            self.config.modrinth_base_url.trim_end_matches('/'),
            team_id
        );
        let response = self.api_get(&url, &[], 512 * 1024).await?;
        if !(200..300).contains(&response.status) {
            return Err(EnrichmentError::Transport(format!("modrinth team HTTP {}", response.status)));
        }
        let value: Value = serde_json::from_slice(&response.body)?;
        let members = value.as_array().cloned().unwrap_or_default();
        let pick = members
            .iter()
            .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("Owner"))
            .or_else(|| members.first());
        Ok(pick
            .and_then(|m| m.get("user"))
            .and_then(|u| u.get("name").or_else(|| u.get("username")))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string())
    }

    // -- CurseForge ----------------------------------------------------------

    async fn curseforge_lookup(
        &self,
        murmur_group: &[(usize, u32)],
        inputs: &[EnrichInput],
    ) -> HashMap<usize, LookupResult> {
        let mut out: HashMap<usize, LookupResult> = HashMap::new();
        if !self.config.provider_enabled(Provider::CurseForge) || murmur_group.is_empty() {
            return out;
        }
        let Some(auth) = self.curseforge_headers() else {
            for (idx, _) in murmur_group {
                out.insert(*idx, LookupResult::failed("curseforge api key missing"));
            }
            return out;
        };

        for chunk in murmur_group.chunks(self.config.max_batch.max(1)) {
            let fingerprints: Vec<u32> = chunk.iter().map(|(_, fp)| *fp).collect();
            let url = format!("{}/fingerprints/432", self.config.curseforge_base_url.trim_end_matches('/'));
            let body = json!({ "fingerprints": fingerprints });
            let response = match self.api_post(&url, &auth, &body).await {
                Ok(response) => response,
                Err(error) => {
                    let message = error.to_string();
                    for (idx, _) in chunk {
                        out.insert(*idx, LookupResult::failed(message.clone()));
                    }
                    continue;
                }
            };
            if !(200..300).contains(&response.status) {
                let message = format!("curseforge HTTP {}", response.status);
                for (idx, _) in chunk {
                    out.insert(*idx, LookupResult::failed(message.clone()));
                }
                continue;
            }
            let parsed: Value = match serde_json::from_slice(&response.body) {
                Ok(value) => value,
                Err(error) => {
                    let message = format!("curseforge parse: {error}");
                    for (idx, _) in chunk {
                        out.insert(*idx, LookupResult::failed(message.clone()));
                    }
                    continue;
                }
            };
            let exact = parsed
                .get("data")
                .and_then(|d| d.get("exactMatches"))
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            // Map fingerprint -> file object.
            let mut by_fp: HashMap<u32, Value> = HashMap::new();
            for match_entry in exact {
                let Some(file) = match_entry.get("file") else { continue };
                let Some(fp) = file
                    .get("fileFingerprint")
                    .and_then(|v| v.as_u64())
                    .or_else(|| match_entry.get("id").and_then(|v| v.as_u64()))
                else {
                    continue;
                };
                by_fp.insert(fp as u32, file.clone());
            }

            // Collect mod detail requests for entries that pass the collision guard.
            let mut wanted_mods: Vec<(usize, u64, Value)> = Vec::new();
            for (idx, fp) in chunk {
                let Some(file) = by_fp.get(fp) else {
                    out.insert(*idx, LookupResult::missing());
                    continue;
                };
                // Murmur collision guard: verify the returned file sha1.
                let local_sha1 = inputs[*idx].hashes.sha1.as_deref().map(str::to_ascii_lowercase);
                let returned_sha1 = curseforge_file_sha1(file);
                if let (Some(local), Some(returned)) = (local_sha1.as_deref(), returned_sha1.as_deref()) {
                    if local != returned {
                        tracing::warn!(fingerprint = *fp, "CurseForge murmur2 collision; sha1 mismatch discarded");
                        out.insert(*idx, LookupResult::missing());
                        continue;
                    }
                }
                let Some(mod_id) = file.get("modId").and_then(|v| v.as_u64()) else {
                    out.insert(*idx, LookupResult::missing());
                    continue;
                };
                wanted_mods.push((*idx, mod_id, file.clone()));
            }

            // Keep project details for both platforms; Modrinth preference is a
            // presentation decision, not a reason to omit CurseForge information.
            let mod_details = self.curseforge_mods(&wanted_mods, &auth).await;
            for (idx, mod_id, file) in wanted_mods {
                let detail = mod_details.get(&mod_id).cloned();
                let matched = build_curseforge_match(mod_id, &file, detail.as_ref(), inputs[idx].platform_hint.as_ref());
                let verified = match (
                    inputs[idx].hashes.sha1.as_deref().map(str::to_ascii_lowercase),
                    curseforge_file_sha1(&file),
                ) {
                    (Some(local), Some(returned)) => Some(local == returned),
                    _ => None,
                };
                let mut matched = matched;
                matched.verified_sha1 = verified;
                out.insert(idx, LookupResult { matched: Some(matched), not_found: false, failed: false, error: None });
            }
        }
        out
    }

    async fn curseforge_mods(
        &self,
        wanted: &[(usize, u64, Value)],
        auth: &[(String, String)],
    ) -> HashMap<u64, Value> {
        let unique: Vec<u64> = {
            let mut set: HashSet<u64> = HashSet::new();
            let mut ordered = Vec::new();
            for (_, mod_id, _) in wanted {
                if set.insert(*mod_id) {
                    ordered.push(*mod_id);
                }
            }
            ordered
        };
        let base = self.config.curseforge_base_url.trim_end_matches('/').to_string();
        let mut map = HashMap::new();
        if unique.len() > 1 {
            let batch_url = format!("{base}/mods");
            let body = json!({ "modIds": unique });
            if let Ok(resp) = self.api_post(&batch_url, auth, &body).await {
                if (200..300).contains(&resp.status) {
                    if let Ok(parsed) = serde_json::from_slice::<Value>(&resp.body) {
                        if let Some(items) = parsed.get("data").and_then(|v| v.as_array()) {
                            for item in items {
                                if let Some(mid) = item.get("id").and_then(|v| v.as_u64()) {
                                    map.insert(mid, item.clone());
                                }
                            }
                            if !map.is_empty() {
                                return map;
                            }
                        }
                    }
                }
            }
        }
        let results = futures_util::stream::iter(unique.into_iter().map(|mod_id| {
            let url = format!("{base}/mods/{mod_id}");
            async move {
                let response = self.api_get(&url, auth, 1024 * 1024).await?;
                if !(200..300).contains(&response.status) {
                    return Err::<(u64, Value), EnrichmentError>(EnrichmentError::Transport(format!("curseforge mod HTTP {}", response.status)));
                }
                let value: Value = serde_json::from_slice(&response.body)?;
                Ok::<(u64, Value), EnrichmentError>((mod_id, value.get("data").cloned().unwrap_or(Value::Null)))
            }
        }))
        .buffer_unordered(self.config.concurrency.clamp(1, settings::MAX_FILE_CONCURRENCY))
        .collect::<Vec<_>>()
        .await;

        for result in results {
            match result {
                Ok((mod_id, data)) => {
                    map.insert(mod_id, data);
                }
                Err(error) => tracing::debug!(%error, "CurseForge mod detail fetch failed"),
            }
        }
        map
    }

    // -- API request helpers -------------------------------------------------

    async fn api_post(
        &self,
        url: &str,
        extra_headers: &[(String, String)],
        body: &Value,
    ) -> Result<HttpResponse, EnrichmentError> {
        let headers = self.api_headers(extra_headers);
        self.request_with_retry(url, || {
            let headers = headers.clone();
            let body = body.clone();
            async move { self.transport.post_json(url, &headers, &body).await }
        })
        .await
    }

    async fn api_get(
        &self,
        url: &str,
        extra_headers: &[(String, String)],
        max_bytes: u64,
    ) -> Result<HttpResponse, EnrichmentError> {
        let headers = self.api_headers(extra_headers);
        self.request_with_retry(url, || {
            let headers = headers.clone();
            async move { self.transport.get(url, &headers, max_bytes).await }
        })
        .await
    }

    fn api_headers(&self, extra: &[(String, String)]) -> Vec<(String, String)> {
        let mut headers = vec![("user-agent".to_string(), self.config.user_agent.clone())];
        headers.extend(extra.iter().cloned());
        headers
    }

    /// Execute a request, retrying 429/503/timeout with `Retry-After` support.
    async fn request_with_retry<F, Fut>(&self, url: &str, mut call: F) -> Result<HttpResponse, EnrichmentError>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<HttpResponse, TransportError>>,
    {
        let origin = reqwest::Url::parse(url).map(|u| u.origin().ascii_serialization()).unwrap_or_default();
        let mut attempt = 0u32;
        loop {
            // A rate-limited peer delays new attempts for this API origin too.
            // Never retain the cooldown mutex over sleep or transport IO.
            loop {
                let until = self.api_cooldowns.lock().await.get(&origin).copied();
                match until {
                    Some(until) if until > tokio::time::Instant::now() => tokio::time::sleep_until(until).await,
                    _ => break,
                }
            }
            let permit = self.request_slots.acquire().await.expect("request semaphore is open");
            // A queued request may have waited behind a peer that just got 429.
            if self.api_cooldowns.lock().await.get(&origin).is_some_and(|until| *until > tokio::time::Instant::now()) {
                drop(permit);
                continue;
            }
            let response = tokio::time::timeout(self.config.request_timeout, call())
                .await.unwrap_or(Err(TransportError::Timeout));
            drop(permit); // Backoff must not occupy a transport slot.
            match response {
                Ok(response) if response.status == 429 || response.status == 503 => {
                    let wait = retry_after_ms(&response).unwrap_or_else(|| backoff_ms(attempt));
                    let until = tokio::time::Instant::now() + Duration::from_millis(wait.min(60_000));
                    {
                        let mut cooldowns = self.api_cooldowns.lock().await;
                        let deadline = cooldowns.entry(origin.clone()).or_insert(until);
                        *deadline = (*deadline).max(until);
                    }
                    if attempt >= self.config.max_retries {
                        return Ok(response);
                    }
                    attempt += 1;
                }
                Ok(response) => return Ok(response),
                Err(TransportError::Timeout) if attempt < self.config.max_retries => {
                    tokio::time::sleep(Duration::from_millis(backoff_ms(attempt))).await;
                    attempt += 1;
                }
                // Custom transports may include credentials in error messages.
                // Public/persisted errors expose only a safe category.
                Err(error) => return Err(EnrichmentError::Transport(match error {
                    TransportError::Timeout => "timeout",
                    TransportError::TooLarge => "response exceeded the size cap",
                    TransportError::Network(_) => "network request failed",
                }.into())),
            }
        }
    }

    // -- Icons ---------------------------------------------------------------

    /// Ensure the preferred (then fallback) provider icon is stored locally.
    ///
    /// `previous` is the prior cache entry: on a metadata refresh the freshly
    /// built match carries no icon state, so the previous icon (with its ETag /
    /// Last-Modified) is carried over when the icon URL is unchanged. That keeps
    /// expiry revalidation *conditional* instead of re-downloading blindly.
    async fn ensure_icons(
        &self,
        enrichment: &mut Enrichment,
        force: bool,
        previous: Option<&CacheEntry>,
    ) {
        let now = now_ms();
        let order: Vec<Provider> = match enrichment.preferred {
            Some(p) => vec![p, if p == Provider::Modrinth { Provider::CurseForge } else { Provider::Modrinth }],
            None => vec![Provider::Modrinth, Provider::CurseForge],
        };

        // Try to (re)fetch an icon for each candidate; stop at the first that
        // yields a stored asset.
        for provider in order {
            if !self.config.provider_enabled(provider) { continue; }
            let Some(icon_url) = enrichment
                .match_for(provider)
                .and_then(|m| m.icon_url.clone())
            else {
                continue;
            };
            let mut existing = enrichment
                .match_for(provider)
                .and_then(|m| m.icon.clone())
                .or_else(|| previous_icon(previous, provider, &icon_url));

            // Conditional requests require actual valid bytes, not just JSON.
            if let Some(icon) = existing.as_ref() {
                let valid = match icon.asset_key.as_deref() {
                    Some(key) => matches!(self.read_asset(key).await, Ok(Some(_))),
                    None => false,
                };
                if !valid { existing = None; }
            }
            if !force {
                if let Some(icon) = existing.as_ref() {
                    if icon.is_fresh(now) {
                        // Still fresh: keep the reference instead of dropping it.
                        set_match_icon(enrichment, provider, icon.clone());
                        break;
                    }
                }
            }
            match self
                .fetch_icon(&icon_url, existing.as_ref(), force, now)
                .await
            {
                Ok(icon) => {
                    set_match_icon(enrichment, provider, icon);
                    break;
                }
                Err(error) => {
                    tracing::debug!(%error, provider = provider.as_str(), "icon fetch failed");
                    // Force bypasses freshness, not failure retention.
                    if let Some(icon) = existing.as_ref() {
                        set_match_icon(enrichment, provider, icon.clone());
                        continue;
                    }
                    let mut icon = enrichment
                        .match_for(provider)
                        .and_then(|m| m.icon.clone())
                        .unwrap_or_default();
                    icon.status = IconStatus::Failed;
                    if icon.source_url.is_none() {
                        icon.source_url = Some(icon_url);
                    }
                    set_match_icon(enrichment, provider, icon);
                    // Fall through to the other provider / placeholder.
                }
            }
        }
    }

    /// Download (or revalidate) one icon and store it content-addressed.
    async fn fetch_icon(
        &self,
        icon_url: &str,
        existing: Option<&IconState>,
        force: bool,
        now: u64,
    ) -> Result<IconState, EnrichmentError> {
        let policy = AssetPolicy {
            allowed_hosts: self.config.allowed_asset_hosts.clone(),
            max_redirects: self.config.max_redirects,
            max_bytes: self.config.asset_max_bytes,
        };
        let mut headers: Vec<(String, String)> =
            vec![("user-agent".to_string(), self.config.user_agent.clone())];
        if !force {
            if let Some(existing) = existing {
                if existing.asset_key.is_some() {
                    if let Some(etag) = existing.etag.as_ref() {
                        headers.push(("if-none-match".to_string(), etag.clone()));
                    }
                    if let Some(last_modified) = existing.last_modified.as_ref() {
                        headers.push(("if-modified-since".to_string(), last_modified.clone()));
                    }
                }
            }
        }

        let response = self.fetch_bounded(icon_url, &headers, &policy).await?;
        if response.status == 304 {
            let mut icon = existing.cloned().ok_or_else(|| EnrichmentError::Asset("304 without a valid local icon".into()))?;
            icon.status = IconStatus::Revalidated;
            icon.checked_ms = now;
            icon.ttl_ms = self.config.asset_ttl_ms();
            if icon.source_url.is_none() {
                icon.source_url = Some(icon_url.to_string());
            }
            return Ok(icon);
        }
        if !(200..300).contains(&response.status) {
            return Err(EnrichmentError::Asset(format!("icon HTTP {}", response.status)));
        }
        let mime = sniff_image_mime(&response.body).ok_or(EnrichmentError::UnsupportedImage)?;
        let extension = extension_for_mime(mime).ok_or(EnrichmentError::UnsupportedImage)?;
        let key = {
            let digest = sha2::Sha256::digest(&response.body);
            lower_hex(&digest)
        };
        self.store_asset(&key, extension, &response.body).await?;
        let mut icon = IconState::stored(
            key,
            mime,
            response.body.len() as u64,
            icon_url,
            now,
            self.config.asset_ttl_ms(),
        );
        icon.etag = response.header("etag").map(str::to_string);
        icon.last_modified = response.header("last-modified").map(str::to_string);
        Ok(icon)
    }

    /// Store caller-supplied embedded jar icon bytes (the "local jar" fallback).
    pub async fn store_embedded_icon(&self, bytes: &[u8]) -> Result<IconState, EnrichmentError> {
        if bytes.len() as u64 > self.config.asset_max_bytes {
            return Err(EnrichmentError::Asset("embedded icon exceeds size cap".into()));
        }
        let mime = sniff_image_mime(bytes).ok_or(EnrichmentError::UnsupportedImage)?;
        let extension = extension_for_mime(mime).ok_or(EnrichmentError::UnsupportedImage)?;
        let key = lower_hex(&sha2::Sha256::digest(bytes));
        self.store_asset(&key, extension, bytes).await?;
        Ok(IconState {
            asset_key: Some(key),
            mime: Some(mime.to_string()),
            bytes: Some(bytes.len() as u64),
            source_url: None,
            etag: None,
            last_modified: None,
            checked_ms: now_ms(),
            ttl_ms: self.config.asset_ttl_ms(),
            status: IconStatus::Downloaded,
        })
    }

    /// Fetch a URL with hop-by-hop redirect validation and a DNS SSRF guard.
    async fn fetch_bounded(
        &self,
        url: &str,
        headers: &[(String, String)],
        policy: &AssetPolicy,
    ) -> Result<HttpResponse, EnrichmentError> {
        let mut current = validate_asset_url(url, policy)?;
        for hop in 0..=policy.max_redirects {
            // Reject hosts that resolve to internal addresses (DNS rebinding).
            let addresses = self
                .dns
                .resolve(&current.host)
                .await
                .map_err(|error| EnrichmentError::Asset(format!("dns resolution failed: {error}")))?;
            if addresses.iter().any(|ip| is_disallowed_ip(*ip)) {
                return Err(EnrichmentError::Asset(format!(
                    "host '{}' resolves to a disallowed address",
                    current.host
                )));
            }

            let permit = self.request_slots.acquire().await.expect("request semaphore is open");
            let response = tokio::time::timeout(self.config.request_timeout,
                self.transport.get(current.as_str(), headers, policy.max_bytes))
                .await.unwrap_or(Err(TransportError::Timeout))
                .map_err(|error| EnrichmentError::Transport(error.to_string()))?;
            drop(permit);

            // Only real redirects are followed; `304 Not Modified` must reach
            // the caller so conditional revalidation works.
            if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
                if hop == policy.max_redirects {
                    return Err(EnrichmentError::Asset("too many redirects".into()));
                }
                let location = response
                    .header("location")
                    .ok_or_else(|| EnrichmentError::Asset("redirect without Location".into()))?;
                let next = current
                    .url
                    .join(location)
                    .map_err(|_| EnrichmentError::Asset("invalid redirect target".into()))?;
                current = validate_asset_url(next.as_str(), policy)?;
                continue;
            }
            return Ok(response);
        }
        Err(EnrichmentError::Asset("too many redirects".into()))
    }

    // -- Asset storage -------------------------------------------------------

    /// Write icon bytes to the content-addressed store (atomic, idempotent).
    async fn store_asset(&self, key: &str, extension: &str, bytes: &[u8]) -> Result<(), EnrichmentError> {
        if !is_valid_asset_key(key) {
            return Err(EnrichmentError::InvalidAssetKey);
        }
        let path = self.asset_path_for(key, extension);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            set_dir_permissions(parent);
        }
        // Repair poisoned existing paths instead of assuming existence is valid.
        if std::fs::read(&path).ok().as_deref() == Some(bytes) { return Ok(()); }
        atomic_write(&path, bytes)?;
        Ok(())
    }

    fn asset_path_for(&self, key: &str, extension: &str) -> PathBuf {
        self.config
            .assets_dir
            .join(&key[0..2])
            .join(format!("{key}.{extension}"))
    }

    /// Resolve an asset key to an existing on-disk path, trying each supported
    /// extension. Returns `None` for invalid keys or missing files.
    pub fn asset_path(&self, key: &str) -> Option<PathBuf> {
        if !is_valid_asset_key(key) {
            return None;
        }
        let bucket = self.config.assets_dir.join(&key[0..2]);
        for (extension, _) in ASSET_EXTS {
            let candidate = bucket.join(format!("{key}.{extension}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    /// Read an asset by key for the `/api/mod-assets/:key` route. The key must
    /// be exactly 64 lowercase hex characters; any other value is rejected so a
    /// path can never traverse outside the asset directory.
    pub async fn read_asset(&self, key: &str) -> Result<Option<AssetBytes>, EnrichmentError> {
        if !is_valid_asset_key(key) {
            return Err(EnrichmentError::InvalidAssetKey);
        }
        let Some(path) = self.asset_path(key) else {
            return Ok(None);
        };
        let metadata = std::fs::symlink_metadata(&path)?;
        if !metadata.file_type().is_file() || metadata.len() > self.config.asset_max_bytes {
            return Ok(None);
        }
        use std::io::Read as _;
        let mut bytes = Vec::new();
        std::fs::File::open(&path)?.take(self.config.asset_max_bytes.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > self.config.asset_max_bytes || lower_hex(&sha2::Sha256::digest(&bytes)) != key {
            return Ok(None);
        }
        let mime = sniff_image_mime(&bytes)
            .ok_or(EnrichmentError::UnsupportedImage)?
            .to_string();
        Ok(Some(AssetBytes { key: key.to_string(), bytes, mime }))
    }

    // -- platform associations + full description ----------------------------

    /// Read the persisted associations for a content hash **without any network
    /// access**. Returns `None` when the hash was never enriched. This is the
    /// read-only accessor the scanner core uses to answer `?provider=...`
    /// requests from durable state.
    pub async fn cached_links(&self, hashes: &FileHashes) -> Option<CachedLinks> {
        let key = Self::key_for(hashes)?;
        let entry = self.cache.get(&key).await?;
        Some(CachedLinks {
            preferred: entry.preferred.or_else(|| {
                choose_preferred(None, entry.modrinth.as_ref(), entry.curseforge.as_ref())
            }),
            modrinth: entry.modrinth.as_ref().map(provider_link),
            curseforge: entry.curseforge.as_ref().map(provider_link),
        })
    }

    /// Fetch the full description for `provider`, but only when this exact
    /// content hash already has a **verified** association with that provider in
    /// the cache. No URL is accepted; the request always targets the configured
    /// official API base with the verified project id.
    pub async fn describe(
        &self,
        hashes: &FileHashes,
        provider: Provider,
    ) -> Result<ModDescription, EnrichmentError> {
        let key = Self::key_for(hashes).ok_or(EnrichmentError::NoVerifiedAssociation {
            provider: provider.as_str(),
        })?;
        let entry = self
            .cache
            .get(&key)
            .await
            .ok_or(EnrichmentError::NoVerifiedAssociation { provider: provider.as_str() })?;
        let matched = match provider {
            Provider::Modrinth => entry.modrinth.as_ref(),
            Provider::CurseForge => entry.curseforge.as_ref(),
        }
        .ok_or(EnrichmentError::NoVerifiedAssociation { provider: provider.as_str() })?;
        let cached_title = matched.title.clone();
        let project_id = matched.project_id.clone();
        let mut description = self.fetch_description(provider, &project_id).await?;
        if description.title.is_none() {
            description.title = cached_title;
        }
        Ok(description)
    }

    /// Fetch a description from an association the caller already verified by an
    /// exact-hash match (e.g. the scanner core's own durable row). The id is
    /// still shape-checked, so it can never escape the fixed official path.
    pub async fn describe_verified(
        &self,
        provider: Provider,
        project_id: &str,
    ) -> Result<ModDescription, EnrichmentError> {
        if !is_safe_provider_id(provider, project_id) {
            return Err(EnrichmentError::InvalidProviderId { provider: provider.as_str() });
        }
        self.fetch_description(provider, project_id).await
    }

    /// Fetch a full introduction live for a provider/project association already
    /// verified by the caller. HTTP handlers must select the id from durable
    /// hash associations, never accept an arbitrary URL/id from the request.
    /// Not used by enrichment/scans. Rich text is untrusted: the UI must sanitize
    /// HTML (including Markdown-rendered HTML) before rendering.
    pub async fn fetch_description(
        &self,
        provider: Provider,
        project_id: &str,
    ) -> Result<ModDescription, EnrichmentError> {
        if !self.config.provider_enabled(provider) {
            return Err(EnrichmentError::ProviderDisabled { provider: provider.as_str() });
        }
        if !is_safe_provider_id(provider, project_id) {
            return Err(EnrichmentError::InvalidProviderId { provider: provider.as_str() });
        }
        let fetched_at = now_ms();
        match provider {
            Provider::Modrinth => {
                // `GET /v2/project/{id}` returns `body` (Markdown) and `title`.
                let url = format!(
                    "{}/project/{}",
                    self.config.modrinth_base_url.trim_end_matches('/'),
                    project_id
                );
                let response = self
                    .api_get(&url, &[], self.config.description_max_bytes)
                    .await?;
                if !(200..300).contains(&response.status) {
                    return Err(EnrichmentError::Transport(format!(
                        "modrinth project HTTP {}",
                        response.status
                    )));
                }
                let value: Value = serde_json::from_slice(&response.body)?;
                Ok(ModDescription {
                    provider,
                    project_id: project_id.to_string(),
                    format: DescriptionFormat::Markdown,
                    body: json_str(&value, "body"),
                    title: json_opt_str(&value, "title"),
                    fetched_at,
                })
            }
            Provider::CurseForge => {
                // `GET /v1/mods/{modId}/description` returns `{ "data": "<html>" }`.
                let mod_id = project_id.parse::<u64>().map_err(|_| {
                    EnrichmentError::InvalidProviderId { provider: provider.as_str() }
                })?;
                let auth = self.curseforge_headers()
                    .ok_or(EnrichmentError::MissingApiKey)?;
                let url = format!(
                    "{}/mods/{}/description",
                    self.config.curseforge_base_url.trim_end_matches('/'),
                    mod_id
                );
                let response = self
                    .api_get(&url, &auth, self.config.description_max_bytes)
                    .await?;
                if !(200..300).contains(&response.status) {
                    return Err(EnrichmentError::Transport(format!(
                        "curseforge description HTTP {}",
                        response.status
                    )));
                }
                let value: Value = serde_json::from_slice(&response.body)?;
                Ok(ModDescription {
                    provider,
                    project_id: project_id.to_string(),
                    format: DescriptionFormat::Html,
                    body: json_str(&value, "data"),
                    title: None,
                    fetched_at,
                })
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Scanner-core integration
// ---------------------------------------------------------------------------

/// Map this module's richer result onto the scanner core's single-provider row.
/// Both matches stay available inside [`Enrichment`]; the core row carries the
/// preferred one (recorded platform hint, else Modrinth, else CurseForge).
fn to_scanner_enrichment(enrichment: &Enrichment) -> crate::mod_scanner::Enrichment {
    let matched = enrichment
        .preferred
        .and_then(|provider| enrichment.match_for(provider))
        .or(enrichment.modrinth.as_ref())
        .or(enrichment.curseforge.as_ref());
    let mut platforms = Vec::new();
    for m in [enrichment.modrinth.as_ref(), enrichment.curseforge.as_ref()]
        .into_iter()
        .flatten()
    {
        platforms.push(crate::mod_scanner::PlatformAssociation {
            provider: m.provider.as_str().to_string(),
            project_id: m.project_id.clone(),
            file_id: m.file_id.clone(),
            version_id: m.version_id.clone(),
            url: m.project_url.clone(),
        });
    }
    let preferred_provider = enrichment
        .preferred
        .map(|p| p.as_str().to_string())
        .or_else(|| matched.map(|m| m.provider.as_str().to_string()));
    crate::mod_scanner::Enrichment {
        catalog_projects: Vec::new(),
        catalog_retry: false,
        provider_policy: None, // The scanner stamps the adapter's effective policy.
        platforms,
        file_metadata: [enrichment.modrinth.clone(), enrichment.curseforge.clone()].into_iter().flatten().collect(),
        preferred_provider,
        provider: matched.map(|m| m.provider.as_str().to_string()),
        provider_mod_id: matched.map(|m| m.project_id.clone()),
        provider_file_id: matched.and_then(|m| m.file_id.clone()),
        provider_url: matched.and_then(|m| m.project_url.clone()),
        title: matched.and_then(|m| m.title.clone()),
        author: matched.and_then(|m| m.author.clone()),
        summary: matched.and_then(|m| m.summary.clone()),
        downloads: matched.and_then(|m| m.downloads),
        categories: matched.map(|m| m.categories.clone()).unwrap_or_default(),
        updated_ms: matched.and_then(|m| m.updated_ms),
        checked_ms: Some(enrichment.checked_ms),
        // The core fills this after it persists the returned icon bytes.
        icon_asset_key: None,
        fetch_error: enrichment.fetch_error.clone(),
    }
}

#[async_trait]
impl crate::mod_scanner::ModEnrichment for EnrichmentService {
    fn file_concurrency(&self) -> usize { self.config.concurrency.clamp(2, settings::MAX_FILE_CONCURRENCY) }
    fn provider_policy(&self) -> Option<u8> { Some(self.config.policy_stamp()) }
    async fn enrich_release_labels(&self, cache: ReleaseCache) -> ReleaseCache {
        self.refresh_release_labels(cache).await
    }
    async fn enrich_dependency_names(&self, projects: Vec<ProjectName>) -> Result<Vec<ProjectName>, String> {
        Ok(self.direct_project_names(projects).await)
    }
    async fn enrich_file(
        &self,
        input: crate::mod_scanner::EnrichmentInput,
    ) -> Result<crate::mod_scanner::EnrichmentOutput, String> {
        let hashes = FileHashes {
            sha1: non_empty(input.sha1),
            sha512: non_empty(input.sha512),
            murmur2: (input.murmur2 != 0).then_some(input.murmur2),
        };
        // Preference follows the installer's recorded provenance hint (exact
        // hash only); matching itself remains hash-authoritative and enabled
        // platforms are still queried.
        let request = EnrichInput { hashes, platform_hint: input.platform_hint };
        let (enrichment, icon) = self
            .enrich_one_with_icon(request, EnrichOptions { force: input.force })
            .await
            .map_err(|error| error.to_string())?;
        let icon = icon.map(|icon| crate::mod_scanner::AssetInput {
            bytes: icon.bytes,
            mime: icon.mime,
            source_url: icon.source_url,
        });
        let mut enrichment = to_scanner_enrichment(&enrichment);
        self.attach_catalog_project(&mut enrichment, &input.catalog_evidence).await;
        Ok(crate::mod_scanner::EnrichmentOutput {
            enrichment,
            icon,
        })
    }

    async fn enrich_files(
        &self,
        inputs: Vec<crate::mod_scanner::EnrichmentInput>,
    ) -> Vec<Result<crate::mod_scanner::EnrichmentOutput, String>> {
        if inputs.is_empty() {
            return Vec::new();
        }
        let count = inputs.len();
        let force = inputs.iter().any(|i| i.force);
        let evidence: Vec<_> = inputs.iter().map(|i| i.catalog_evidence.clone()).collect();
        let requests: Vec<EnrichInput> = inputs
            .into_iter()
            .map(|input| EnrichInput {
                hashes: FileHashes {
                    sha1: non_empty(input.sha1),
                    sha512: non_empty(input.sha512),
                    murmur2: (input.murmur2 != 0).then_some(input.murmur2),
                },
                platform_hint: input.platform_hint,
            })
            .collect();
        match self.enrich_batch(&requests, EnrichOptions { force }).await {
            Ok(batch) => {
                let mut out = Vec::with_capacity(batch.len());
                for (enrichment, evidence) in batch.into_iter().zip(evidence) {
                    let icon = self
                        .resolve_icon_bytes(&enrichment)
                        .await
                        .ok()
                        .flatten()
                        .map(|icon| crate::mod_scanner::AssetInput {
                            bytes: icon.bytes,
                            mime: icon.mime,
                            source_url: icon.source_url,
                        });
                    let mut enrichment = to_scanner_enrichment(&enrichment);
                    self.attach_catalog_project(&mut enrichment, &evidence).await;
                    out.push(Ok(crate::mod_scanner::EnrichmentOutput {
                        enrichment,
                        icon,
                    }));
                }
                out
            }
            Err(error) => {
                let msg = error.to_string();
                vec![Err(msg); count]
            }
        }
    }
}

fn non_empty(value: String) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(value)
}

/// The previous icon for `provider`, but only when it came from the same icon
/// URL (an ETag is meaningless against a different resource).
fn previous_icon(
    previous: Option<&CacheEntry>,
    provider: Provider,
    icon_url: &str,
) -> Option<IconState> {
    previous
        .and_then(|entry| match provider {
            Provider::Modrinth => entry.modrinth.as_ref(),
            Provider::CurseForge => entry.curseforge.as_ref(),
        })
        .and_then(|matched| matched.icon.clone())
        .filter(|icon| icon.source_url.as_deref() == Some(icon_url))
}

fn set_match_icon(enrichment: &mut Enrichment, provider: Provider, icon: IconState) {
    if let Some(matched) = match provider {
        Provider::Modrinth => enrichment.modrinth.as_mut(),
        Provider::CurseForge => enrichment.curseforge.as_mut(),
    } {
        matched.icon = Some(icon);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    Serve,
    Fetch,
}

/// Exactly 64 lowercase hex characters.
fn is_valid_asset_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Strict shape check for a provider project id before it is interpolated into
/// a fixed official API path. Rejects empty strings, path separators, `..`,
/// queries, fragments and whitespace, so an untrusted id can never widen the
/// request URL.
fn is_safe_provider_id(provider: Provider, project_id: &str) -> bool {
    if project_id.is_empty() || project_id.len() > 64 {
        return false;
    }
    match provider {
        // Modrinth ids/slugs are base62-ish plus `-`/`_`.
        Provider::Modrinth => project_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        // CurseForge mod ids are plain unsigned integers.
        Provider::CurseForge => project_id.bytes().all(|b| b.is_ascii_digit()),
    }
}

fn provider_link(matched: &ProviderMatch) -> ProviderLink {
    ProviderLink {
        provider: matched.provider,
        project_id: matched.project_id.clone(),
        version_id: matched.version_id.clone(),
        file_id: matched.file_id.clone(),
        project_url: matched.project_url.clone(),
        title: matched.title.clone(),
        icon_url: matched.icon_url.clone(),
    }
}

fn json_str(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

fn json_opt_str(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn build_enrichment(
    key: String,
    file: FileHashes,
    entry: &CacheEntry,
    from_cache: bool,
) -> Enrichment {
    let has_data = entry.has_data();
    // A transport/HTTP error must never masquerade as fresh data: when the last
    // attempt failed we keep serving the previous good metadata but mark the
    // row stale and surface the error, so callers do not present it as current.
    let stale = has_data && entry.last_status == EnrichStatus::Error;
    let status = if stale {
        EnrichStatus::Error
    } else if has_data {
        EnrichStatus::Resolved
    } else {
        entry.last_status
    };
    // A match from one provider must not hide the other provider's failure.
    let fetch_error = entry.last_error.clone();
    Enrichment {
        key,
        file,
        preferred: entry.preferred.or_else(|| {
            choose_preferred(None, entry.modrinth.as_ref(), entry.curseforge.as_ref())
        }),
        modrinth: entry.modrinth.clone(),
        curseforge: entry.curseforge.clone(),
        status,
        checked_ms: entry.data_checked_ms.max(entry.last_attempt_ms),
        from_cache,
        stale,
        fetch_error,
    }
}

/// Prefer Modrinth metadata; download provenance is retained separately.
fn choose_preferred(
    _hint: Option<&PlatformHint>,
    modrinth: Option<&ProviderMatch>,
    curseforge: Option<&ProviderMatch>,
) -> Option<Provider> {
    if modrinth.is_some() {
        Some(Provider::Modrinth)
    } else if curseforge.is_some() {
        Some(Provider::CurseForge)
    } else {
        None
    }
}

fn build_modrinth_match(
    project_id: &str,
    version: &Value,
    detail: Option<&Value>,
    hint: Option<&PlatformHint>,
) -> ProviderMatch {
    let version_id = version.get("id").and_then(|v| v.as_str()).map(str::to_string);
    let version_name = version.get("version_number").and_then(|v| v.as_str()).map(str::to_string);
    let files = version.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let primary = files
        .iter()
        .find(|f| f.get("primary").and_then(|p| p.as_bool()).unwrap_or(false))
        .or_else(|| files.first());
    let file_url = primary.and_then(|f| f.get("url")).and_then(|v| v.as_str()).map(str::to_string);
    let slug = detail
        .and_then(|d| d.get("slug"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let project_url = slug
        .as_ref()
        .map(|slug| format!("https://modrinth.com/mod/{slug}"))
        .or_else(|| hint.and_then(|h| h.url.clone()));
    let updated_ms = detail
        .and_then(|d| d.get("updated"))
        .and_then(|v| v.as_str())
        .and_then(parse_rfc3339_ms);
    ProviderMatch {
        provider: Provider::Modrinth,
        project_id: project_id.to_string(),
        exact_file: None, // Bound to the requested content hash by the batch caller.
        dependency_graph: None,
        dependency_names: Vec::new(),
        release_labels: Default::default(),
        environment: version.get("environment").and_then(Value::as_str).map(str::to_string),
        client_side: detail.and_then(|d| d.get("client_side")).and_then(Value::as_str).map(str::to_string),
        server_side: detail.and_then(|d| d.get("server_side")).and_then(Value::as_str).map(str::to_string),
        project_url,
        version_id,
        version_name,
        file_id: None,
        file_url,
        title: detail.and_then(|d| d.get("title")).and_then(|v| v.as_str()).map(str::to_string),
        author: detail.and_then(|d| d.get("mcs_author")).and_then(|v| v.as_str()).map(str::to_string),
        summary: detail.and_then(|d| d.get("description")).and_then(|v| v.as_str()).map(str::to_string),
        downloads: detail.and_then(|d| d.get("downloads")).and_then(|v| v.as_u64()),
        categories: detail
            .and_then(|d| d.get("categories"))
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        updated_ms,
        icon_url: detail.and_then(|d| d.get("icon_url")).and_then(|v| v.as_str()).map(str::to_string),
        icon: None,
        verified_sha1: None,
    }
}

fn build_curseforge_match(
    mod_id: u64,
    file: &Value,
    detail: Option<&Value>,
    hint: Option<&PlatformHint>,
) -> ProviderMatch {
    let file_id = file.get("id").and_then(|v| v.as_u64()).map(|v| v.to_string());
    let file_url = file.get("downloadUrl").and_then(|v| v.as_str()).map(str::to_string);
    let slug = detail
        .and_then(|d| d.get("slug"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let project_url = slug
        .as_ref()
        .map(|slug| format!("https://www.curseforge.com/minecraft/mc-mods/{slug}"))
        .or_else(|| hint.and_then(|h| h.url.clone()));
    let categories = detail
        .and_then(|d| d.get("categories"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|c| c.get("name").and_then(|v| v.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let author = detail
        .and_then(|d| d.get("authors"))
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .and_then(|a| a.get("name"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let updated_ms = detail
        .and_then(|d| d.get("dateModified"))
        .and_then(|v| v.as_str())
        .and_then(parse_rfc3339_ms);
    ProviderMatch {
        provider: Provider::CurseForge,
        project_id: mod_id.to_string(),
        exact_file: Some(crate::mod_platform::curseforge_file_facts(file)),
        dependency_graph: None,
        dependency_names: Vec::new(),
        release_labels: Default::default(),
        environment: None, client_side: None, server_side: None,
        project_url,
        version_id: None,
        version_name: file.get("displayName").and_then(|v| v.as_str()).map(str::to_string),
        file_id,
        file_url,
        title: detail.and_then(|d| d.get("name")).and_then(|v| v.as_str()).map(str::to_string),
        author,
        summary: detail.and_then(|d| d.get("summary")).and_then(|v| v.as_str()).map(str::to_string),
        downloads: detail.and_then(|d| d.get("downloadCount")).and_then(|v| v.as_u64()),
        categories,
        updated_ms,
        icon_url: detail
            .and_then(|d| d.get("logo"))
            .and_then(|l| l.get("url"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        icon: None,
        verified_sha1: None,
    }
}

/// Extract the `sha1` (algo 1) value from a CurseForge file object.
fn curseforge_file_sha1(file: &Value) -> Option<String> {
    file.get("hashes")?
        .as_array()?
        .iter()
        .find(|h| h.get("algo").and_then(|a| a.as_u64()) == Some(1))
        .and_then(|h| h.get("value"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_ascii_lowercase())
}

fn parse_rfc3339_ms(raw: &str) -> Option<u64> {
    // Minimal RFC3339 (UTC) parser: `YYYY-MM-DDTHH:MM:SS[.fff][Z|±HH:MM]`.
    // Providers only ever emit this shape; anything else yields `None`.
    let bytes = raw.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        std::str::from_utf8(bytes.get(range)?).ok()?.parse::<i64>().ok()
    };
    let year = number(0..4)?;
    let month = number(5..7)?;
    let day = number(8..10)?;
    let hour = number(11..13)?;
    let minute = number(14..16)?;
    let second = number(17..19)?;
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3_600 + minute * 60 + second;
    (secs >= 0).then_some(secs as u64 * 1000)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * month + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn backoff_ms(attempt: u32) -> u64 {
    500u64.saturating_mul(1u64 << attempt.min(6))
}

/// Parse `Retry-After` (delta-seconds; HTTP-date is treated as absent).
fn retry_after_ms(response: &HttpResponse) -> Option<u64> {
    let value = response.header("retry-after")?.trim();
    value.parse::<u64>().ok().map(|secs| secs.saturating_mul(1000))
}

// ---------------------------------------------------------------------------
// CurseForge fingerprint (MurmurHash2, 32-bit, seed 1) — mirrors api_mods.
// ---------------------------------------------------------------------------

fn curseforge_fingerprint(bytes: &[u8]) -> u32 {
    let start = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) { 3 } else { 0 };
    let filtered: Vec<u8> = bytes[start..]
        .iter()
        .copied()
        .filter(|byte| !matches!(byte, 0x09 | 0x0A | 0x0D | 0x20))
        .collect();
    murmur2_32(&filtered)
}

fn murmur2_32(data: &[u8]) -> u32 {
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
// Tests (all HTTP is mocked; no production network is touched)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::net::Ipv4Addr;
    use std::sync::Mutex as StdMutex;

    // -- mock transport ------------------------------------------------------

    #[derive(Clone)]
    struct MockRule {
        method: HttpMethod,
        url_contains: String,
        response: HttpResponse,
    }

    #[derive(Default)]
    struct MockTransport {
        rules: StdMutex<Vec<MockRule>>,
        calls: StdMutex<Vec<MockCall>>,
        queue: StdMutex<VecDeque<HttpResponse>>,
    }

    struct MockCall {
        url: String,
        headers: Vec<(String, String)>,
    }

    impl MockTransport {
        fn new() -> Self {
            Self::default()
        }

        fn rule(&self, method: HttpMethod, url_contains: &str, response: HttpResponse) {
            self.rules.lock().unwrap().push(MockRule {
                method,
                url_contains: url_contains.to_string(),
                response,
            });
        }

        fn clear(&self) {
            self.rules.lock().unwrap().clear();
            self.calls.lock().unwrap().clear();
            self.queue.lock().unwrap().clear();
        }

        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }

        fn last_url(&self) -> Option<String> {
            self.calls.lock().unwrap().last().map(|call| call.url.clone())
        }

        fn last_headers(&self) -> Vec<(String, String)> {
            self.calls
                .lock()
                .unwrap()
                .last()
                .map(|call| call.headers.clone())
                .unwrap_or_default()
        }

        fn sent_header(&self, name: &str) -> bool {
            self.last_headers()
                .iter()
                .any(|(key, _)| key.eq_ignore_ascii_case(name))
        }
    }

    #[async_trait]
    impl HttpTransport for MockTransport {
        async fn post_json(
            &self,
            url: &str,
            headers: &[(String, String)],
            _body: &Value,
        ) -> Result<HttpResponse, TransportError> {
            self.calls.lock().unwrap().push(MockCall {
                url: url.to_string(),
                headers: headers.to_vec(),
            });
            if let Some(queued) = self.queue.lock().unwrap().pop_front() {
                return Ok(queued);
            }
            let rules = self.rules.lock().unwrap();
            for rule in rules.iter() {
                if rule.method == HttpMethod::Post && url.contains(&rule.url_contains) {
                    return Ok(rule.response.clone());
                }
            }
            Ok(status_response(404))
        }

        async fn get(
            &self,
            url: &str,
            headers: &[(String, String)],
            _max_bytes: u64,
        ) -> Result<HttpResponse, TransportError> {
            self.calls.lock().unwrap().push(MockCall {
                url: url.to_string(),
                headers: headers.to_vec(),
            });
            if let Some(queued) = self.queue.lock().unwrap().pop_front() {
                return Ok(queued);
            }
            let rules = self.rules.lock().unwrap();
            for rule in rules.iter() {
                if rule.method == HttpMethod::Get && url.contains(&rule.url_contains) {
                    return Ok(rule.response.clone());
                }
            }
            Ok(status_response(404))
        }
    }

    fn status_response(status: u16) -> HttpResponse {
        HttpResponse { status, headers: Vec::new(), body: Vec::new() }
    }

    fn json_response(status: u16, value: Value) -> HttpResponse {
        HttpResponse {
            status,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: serde_json::to_vec(&value).unwrap(),
        }
    }

    fn image_response(mime: &str, bytes: &[u8]) -> HttpResponse {
        HttpResponse {
            status: 200,
            headers: vec![
                ("content-type".to_string(), mime.to_string()),
                ("etag".to_string(), "\"abc\"".to_string()),
                ("last-modified".to_string(), "Wed, 21 Oct 2015 07:28:00 GMT".to_string()),
            ],
            body: bytes.to_vec(),
        }
    }

    fn png() -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.extend_from_slice(b"fake-png-body");
        bytes
    }

    #[derive(Clone)]
    struct StaticApiKey(Option<String>);
    impl ApiKeyProvider for StaticApiKey {
        fn curseforge_api_key(&self) -> Option<String> {
            self.0.clone()
        }
    }

    struct StaticDns(Vec<IpAddr>);
    #[async_trait]
    impl DnsResolver for StaticDns {
        async fn resolve(&self, _host: &str) -> Result<Vec<IpAddr>, String> {
            Ok(self.0.clone())
        }
    }

    fn public_dns() -> Arc<dyn DnsResolver> {
        Arc::new(StaticDns(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))]))
    }

    // -- fixtures ------------------------------------------------------------

    fn input(bytes: &[u8]) -> EnrichInput {
        let hashes = FileHashes::from_bytes(bytes);
        EnrichInput { hashes, platform_hint: None }
    }

    fn modrinth_hash_response(hash: &str, project: &str, file_sha1: &str) -> HttpResponse {
        json_response(200, json!({
            hash: {
                "id": "ver-1",
                "project_id": project,
                "version_number": "1.2.3",
                "date_published": "2024-01-02T03:04:05Z",
                "files": [{
                    "hashes": { "sha1": file_sha1, "sha512": hash },
                    "url": "https://cdn.modrinth.com/data/x/ver-1/file.jar",
                    "filename": "file.jar",
                    "primary": true
                }]
            }
        }))
    }

    fn modrinth_project_response(project: &str, icon: &str) -> HttpResponse {
        json_response(200, json!({
            "id": project,
            "slug": "my-mod",
            "title": "My Mod",
            "description": "A test mod",
            "downloads": 1234,
            "categories": ["technology"],
            "updated": "2024-05-06T07:08:09Z",
            "icon_url": icon,
            "team": "team-1"
        }))
    }

    fn curseforge_fp_response(fp: u32, mod_id: u64, file_id: u64, file_sha1: &str) -> HttpResponse {
        json_response(200, json!({
            "data": {
                "exactMatches": [{
                    "id": fp,
                    "file": {
                        "id": file_id,
                        "modId": mod_id,
                        "displayName": "CF Mod 1.0",
                        "fileName": "cf.jar",
                        "downloadUrl": "https://media.forgecdn.net/files/1/cf.jar",
                        "fileLength": 100,
                        "hashes": [{ "value": file_sha1, "algo": 1 }]
                    }
                }]
            }
        }))
    }

    fn curseforge_mod_response(mod_id: u64, icon: &str) -> HttpResponse {
        json_response(200, json!({
            "data": {
                "id": mod_id,
                "name": "CF Mod",
                "slug": "cf-mod",
                "summary": "curseforge test mod",
                "downloadCount": 42,
                "categories": [{ "id": 1, "name": "Technology" }],
                "logo": { "url": icon },
                "authors": [{ "name": "CF Author" }],
                "dateModified": "2024-06-07T08:09:10Z"
            }
        }))
    }

    fn config(tmp: &Path) -> EnrichmentConfig {
        let mut config = EnrichmentConfig::new(tmp);
        // Keep tests fast and deterministic.
        config.error_backoff_secs = 0;
        config.max_retries = 0;
        config
    }

    fn service(config: EnrichmentConfig, transport: Arc<MockTransport>) -> EnrichmentService {
        EnrichmentService::new(config)
            .unwrap()
            .with_transport(transport)
            .with_dns(public_dns())
            .with_api_keys(Arc::new(StaticApiKey(Some("test-key".to_string()))))
    }

    // -- tests ---------------------------------------------------------------
    struct ForbiddenKeys;
    impl ApiKeyProvider for ForbiddenKeys {
        fn curseforge_api_key(&self) -> Option<String> { panic!("disabled CF must not read credentials") }
    }

    #[tokio::test]
    async fn provider_policy_skips_disabled_http_credentials_and_descriptions() {
        let tmp = tempfile::tempdir().unwrap();
        let transport = Arc::new(MockTransport::new());
        transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({})));
        let mut cfg = config(tmp.path());
        cfg.curseforge_enabled = false;
        let svc = service(cfg.clone(), transport.clone()).with_api_keys(Arc::new(ForbiddenKeys));
        let result = svc.enrich_one(input(b"custom jar"), EnrichOptions::default()).await.unwrap();
        assert_eq!(result.status, EnrichStatus::NotFound);
        assert!(result.fetch_error.is_none() && !result.has_data());
        assert_eq!(transport.call_count(), 1);
        assert!(transport.last_url().unwrap().contains("/version_files"));
        assert!(matches!(svc.fetch_description(Provider::CurseForge, "123").await,
            Err(EnrichmentError::ProviderDisabled { .. })));
        assert_eq!(transport.call_count(), 1);

        cfg.modrinth_enabled = false;
        let svc = service(cfg.clone(), transport.clone()).with_api_keys(Arc::new(ForbiddenKeys));
        let result = svc.enrich_one(input(b"custom jar"), EnrichOptions { force: true }).await.unwrap();
        assert_eq!(result.status, EnrichStatus::Skipped);
        assert!(result.fetch_error.is_none() && !result.has_data());
        assert!(matches!(svc.fetch_description(Provider::Modrinth, "project").await,
            Err(EnrichmentError::ProviderDisabled { .. })));
        assert_eq!(transport.call_count(), 1);

        cfg.curseforge_enabled = true;
        transport.clear();
        transport.rule(HttpMethod::Post, "/fingerprints/432", json_response(200, json!({"data":{"exactMatches":[]}})));
        let svc = service(cfg.clone(), transport.clone());
        let result = svc.enrich_one(input(b"cf only"), EnrichOptions::default()).await.unwrap();
        assert_eq!(result.status, EnrichStatus::NotFound);
        assert_eq!(transport.call_count(), 1);
        assert!(transport.last_url().unwrap().contains("/fingerprints/432"));
        cfg.enabled = false;
        let svc = service(cfg, transport.clone()).with_api_keys(Arc::new(ForbiddenKeys));
        assert_eq!(svc.enrich_one(input(b"master off"), EnrichOptions::default()).await.unwrap().status, EnrichStatus::Skipped);
        assert_eq!(transport.call_count(), 1);
    }

    #[tokio::test]
    async fn policy_change_rechecks_negative_partial_and_legacy_cache_without_force() {
        for matched in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let transport = Arc::new(MockTransport::new());
            let request = input(b"policy cache");
            let response = if matched {
                modrinth_hash_response(request.hashes.sha512.as_ref().unwrap(), "project", request.hashes.sha1.as_ref().unwrap())
            } else { json_response(200, json!({})) };
            transport.rule(HttpMethod::Post, "/version_files", response);
            transport.rule(HttpMethod::Get, "/project/", json_response(200, json!({"id":"project","title":"test"})));
            transport.rule(HttpMethod::Post, "/fingerprints/432", json_response(200, json!({"data":{"exactMatches":[]}})));
            let mut cfg = config(tmp.path());
            cfg.curseforge_enabled = false;
            let svc = service(cfg.clone(), transport.clone()).with_api_keys(Arc::new(ForbiddenKeys));
            let first = svc.enrich_one(request.clone(), EnrichOptions::default()).await.unwrap();
            assert_eq!(first.modrinth.is_some(), matched);
            assert!(first.curseforge.is_none() && first.fetch_error.is_none());
            assert!(svc.enrich_one(request.clone(), EnrichOptions::default()).await.unwrap().from_cache);
            drop(svc);

            cfg.curseforge_enabled = true;
            let svc = service(cfg.clone(), transport.clone());
            let refreshed = svc.enrich_one(request.clone(), EnrichOptions::default()).await.unwrap();
            assert!(!refreshed.from_cache, "enabling CF must invalidate even a positive MR cache");
            assert!(refreshed.fetch_error.is_none());
            assert!(transport.calls.lock().unwrap().iter().any(|call| call.url.contains("/fingerprints/432")));
            let key = request.hashes.cache_key().unwrap();
            let mut legacy = svc.cache.get(&key).await.unwrap();
            legacy.policy_stamp = None;
            svc.cache.put_if_newer(key, legacy).await;
            assert!(!svc.enrich_one(request, EnrichOptions::default()).await.unwrap().from_cache);
        }
    }

    #[tokio::test]
    async fn enabled_provider_errors_remain_failures_and_policy_removes_old_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let transport = Arc::new(MockTransport::new());
        let request = input(b"strict failure");
        transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(request.hashes.sha512.as_ref().unwrap(), "project", request.hashes.sha1.as_ref().unwrap()));
        transport.rule(HttpMethod::Get, "/project/", json_response(200, json!({"id":"project"})));
        let cfg = config(tmp.path());
        let svc = service(cfg.clone(), transport.clone()).with_api_keys(Arc::new(StaticApiKey(None)));
        let failed = svc.enrich_one(request.clone(), EnrichOptions::default()).await.unwrap();
        assert!(failed.modrinth.is_some());
        assert!(failed.fetch_error.as_deref().unwrap().contains("api key missing"));
        assert!(!svc.enrich_one(request.clone(), EnrichOptions::default()).await.unwrap().from_cache,
            "a partial positive must retry errors after backoff, not wait for positive TTL");
        drop(svc);
        let mut cfg = cfg;
        cfg.curseforge_enabled = false;
        let svc = service(cfg, transport.clone()).with_api_keys(Arc::new(ForbiddenKeys));
        let recovered = svc.enrich_one(request, EnrichOptions::default()).await.unwrap();
        assert!(!recovered.from_cache && recovered.fetch_error.is_none());
        assert!(recovered.modrinth.is_some() && recovered.curseforge.is_none());
        transport.clear();
        transport.rule(HttpMethod::Post, "/version_files", status_response(503));
        let failed = svc.enrich_one(input(b"mr failure"), EnrichOptions::default()).await.unwrap();
        assert_eq!(failed.status, EnrichStatus::Error);
        assert!(failed.fetch_error.is_some());
    }

    #[tokio::test]
    async fn disabled_cached_provider_is_hidden_without_refreshing_its_icon() {
        let tmp = tempfile::tempdir().unwrap();
        let transport = Arc::new(MockTransport::new());
        let request = input(b"historical CF association");
        transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({})));
        transport.rule(HttpMethod::Post, "/fingerprints/432", curseforge_fp_response(request.hashes.murmur2.unwrap(), 123, 456, request.hashes.sha1.as_ref().unwrap()));
        transport.rule(HttpMethod::Get, "/mods/123", curseforge_mod_response(123, "https://media.forgecdn.net/cf.png"));
        transport.rule(HttpMethod::Get, "/cf.png", image_response("image/png", &png()));
        let mut cfg = config(tmp.path());
        let svc = service(cfg.clone(), transport.clone());
        assert!(svc.enrich_one(request.clone(), EnrichOptions::default()).await.unwrap().curseforge.is_some());
        drop(svc);
        transport.clear();
        transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({})));
        cfg.curseforge_enabled = false;
        let svc = service(cfg, transport.clone()).with_api_keys(Arc::new(ForbiddenKeys));
        let result = svc.enrich_one(request.clone(), EnrichOptions::default()).await.unwrap();
        assert_eq!(result.status, EnrichStatus::NotFound);
        assert!(result.curseforge.is_none() && result.preferred.is_none() && result.fetch_error.is_none());
        assert_eq!(transport.call_count(), 1, "neither CF metadata nor cached CF icon may refresh");
        assert!(svc.cache.get(&request.hashes.cache_key().unwrap()).await.unwrap().curseforge.is_some(),
            "historical association is retained internally, not represented as current verification");
        assert!(svc.enrich_one(request, EnrichOptions::default()).await.unwrap().from_cache);
        assert_eq!(transport.call_count(), 1, "hidden history must not invalidate the MR negative TTL");
    }

    #[tokio::test]
    async fn local_jar_scan_with_all_providers_disabled_rehashes_and_rechecks_policy() {
        use crate::mod_scanner::{ModScanner, ScanMode, ScanRequest, ScanTrigger, ScannerConfig};
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();
        let instance = tmp.path().join("instance");
        let mods = instance.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        let jar = std::fs::File::create(mods.join("custom.jar")).unwrap();
        let mut zip = zip::ZipWriter::new(jar);
        zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(br#"{"schemaVersion":1,"id":"custom","version":"1.0","name":"Local Custom"}"#).unwrap();
        zip.finish().unwrap();
        let transport = Arc::new(MockTransport::new());
        let mut cfg = config(tmp.path());
        cfg.modrinth_enabled = false;
        cfg.curseforge_enabled = false;
        let svc = Arc::new(service(cfg.clone(), transport.clone()).with_api_keys(Arc::new(ForbiddenKeys)));
        let scanner = ModScanner::open(ScannerConfig {
            db_path: tmp.path().join("scanner.sqlite3"), asset_root: tmp.path().join("assets"),
            parse_concurrency: 2, global_concurrency: 1, enrich_enabled: true, asset_max_bytes: 512 * 1024,
        }).with_enrichment(svc);
        let request = || ScanRequest { loader: None, instance_id: "local".into(), mods_dir: mods.clone(),
            instance_dir: instance.clone(), mode: ScanMode::Sync, trigger: ScanTrigger::Manual };
        assert_eq!(scanner.scan_now(request()).await.unwrap().counts.hashed, 1);
        let rows = scanner.list_files("local").await.unwrap();
        assert_eq!(rows[0].metadata.mod_id.as_deref(), Some("custom"));
        let bytes = std::fs::read(mods.join("custom.jar")).unwrap();
        assert_eq!(rows[0].hashes.sha512, FileHashes::from_bytes(&bytes).sha512.unwrap());
        assert!(rows[0].enrichment.checked_ms.is_some());
        assert!(rows[0].enrichment.fetch_error.is_none());
        assert!(rows[0].enrichment.platforms.is_empty());
        assert_eq!(rows[0].enrichment.provider_policy, Some(0));
        assert_eq!(transport.call_count(), 0);
        let reused = scanner.scan_now(request()).await.unwrap();
        assert_eq!(reused.counts.hashed, 1);
        assert_eq!(reused.counts.enriched, 0);
        cfg.modrinth_enabled = true;
        transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({})));
        let scanner = scanner.with_enrichment(Arc::new(service(cfg, transport.clone()).with_api_keys(Arc::new(ForbiddenKeys))));
        let refreshed = scanner.scan_now(request()).await.unwrap();
        assert_eq!(refreshed.counts.hashed, 1);
        assert_eq!(refreshed.counts.enriched, 1, "unchanged local-only snapshot must be reconsidered");
        assert_eq!(transport.call_count(), 1);
        assert_eq!(scanner.list_files("local").await.unwrap()[0].enrichment.provider_policy, Some(1));
    }
    #[tokio::test]
    async fn metadata_sync_keeps_direct_dependencies_without_fetching_remote_trees() {
        let tmp = tempfile::tempdir().unwrap();
        let transport = Arc::new(MockTransport::new());
        let input = input(b"local mod");
        let sha512 = input.hashes.sha512.as_ref().unwrap();
        let sha1 = input.hashes.sha1.as_ref().unwrap();
        transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({sha512: {
            "id":"root-version", "project_id":"root-project", "environment":"client_and_server",
            "dependencies":[{"version_id":"never-fetch-this-dependency", "dependency_type":"required"}],
            "files":[{"hashes":{"sha1":sha1,"sha512":sha512},"size":9}]
        }})));
        transport.rule(HttpMethod::Get, "/project/root-project", json_response(200, json!({"id":"root-project","title":"Root"})));
        transport.rule(HttpMethod::Post, "/fingerprints/432", json_response(200, json!({"data":{"exactMatches":[]}})));
        let svc = service(config(tmp.path()), transport.clone());
        let result = svc.enrich_batch(&[input], EnrichOptions::default()).await.unwrap();
        let matched = result[0].modrinth.as_ref().unwrap();
        assert_eq!(matched.exact_file.as_ref().unwrap().dependencies.as_ref().unwrap()[0].version_id.as_deref(), Some("never-fetch-this-dependency"));
        assert!(matched.dependency_graph.is_none());
        assert!(!transport.calls.lock().unwrap().iter().any(|call| call.url.contains("never-fetch-this-dependency")));
    }

    #[tokio::test]
    async fn metadata_providers_start_concurrently() {
        struct ConcurrentTransport(tokio::sync::Barrier);
        #[async_trait]
        impl HttpTransport for ConcurrentTransport {
            async fn post_json(&self, url: &str, _headers: &[(String, String)], _body: &Value) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/version_files") || url.ends_with("/fingerprints/432") {
                    self.0.wait().await;
                }
                Ok(json_response(200, if url.ends_with("/version_files") { json!({}) } else { json!({"data":{"exactMatches":[]}}) }))
            }
            async fn get(&self, _url: &str, _headers: &[(String, String)], _max_bytes: u64) -> Result<HttpResponse, TransportError> {
                Ok(status_response(404))
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let svc = EnrichmentService::new(config(tmp.path())).unwrap()
            .with_transport(Arc::new(ConcurrentTransport(tokio::sync::Barrier::new(2))))
            .with_dns(public_dns())
            .with_api_keys(Arc::new(StaticApiKey(Some("test-key".into()))));
        let result = tokio::time::timeout(Duration::from_secs(2), svc.enrich_batch(&[input(b"mod")], EnrichOptions::default())).await;
        assert!(result.is_ok(), "both providers must start before either completes");
        assert_eq!(result.unwrap().unwrap()[0].status, EnrichStatus::NotFound);
    }
    #[tokio::test]
    async fn independent_files_overlap_and_transport_fanout_is_globally_bounded() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct GatedTransport {
            active: AtomicUsize,
            peak: AtomicUsize,
            calls: AtomicUsize,
            gate: tokio::sync::Semaphore,
            started: tokio::sync::Notify,
        }
        struct Active<'a>(&'a AtomicUsize);
        impl Drop for Active<'_> {
            fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); }
        }
        impl GatedTransport {
            async fn request(&self, url: &str) -> Result<HttpResponse, TransportError> {
                let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                let _active = Active(&self.active);
                self.peak.fetch_max(active, Ordering::SeqCst);
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.started.notify_one();
                self.gate.acquire().await.unwrap().forget();
                Ok(json_response(200, if url.ends_with("/version_files") { json!({}) } else { json!({"data":{"exactMatches":[]}}) }))
            }
        }
        #[async_trait]
        impl HttpTransport for GatedTransport {
            async fn post_json(&self, url: &str, _: &[(String, String)], _: &Value) -> Result<HttpResponse, TransportError> {
                self.request(url).await
            }
            async fn get(&self, url: &str, _: &[(String, String)], _: u64) -> Result<HttpResponse, TransportError> {
                self.request(url).await
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let transport = Arc::new(GatedTransport { active: AtomicUsize::new(0), peak: AtomicUsize::new(0), calls: AtomicUsize::new(0), gate: tokio::sync::Semaphore::new(0), started: tokio::sync::Notify::new() });
        let svc = Arc::new(EnrichmentService::new(config(tmp.path())).unwrap()
            .with_transport(transport.clone()).with_dns(public_dns())
            .with_api_keys(Arc::new(StaticApiKey(Some("test-key".into())))));
        let started = std::time::Instant::now();
        let requests: Vec<_> = (0..4).map(|i| input(format!("mod-{i}").as_bytes())).collect();
        let task = {
            let svc = svc.clone(); let requests = requests.clone();
            tokio::spawn(async move {
                futures_util::future::join_all(requests.into_iter().map(|input| {
                    let svc = svc.clone(); async move { svc.enrich_one(input, EnrichOptions::default()).await }
                })).await
            })
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            while transport.calls.load(Ordering::SeqCst) < 8 { transport.started.notified().await; }
        }).await.expect("all four files and both providers must overlap before any response");
        assert_eq!(transport.active.load(Ordering::SeqCst), 8);
        println!("four files / two providers: 8 blocked requests overlap after {:?}", started.elapsed());
        transport.gate.add_permits(8);
        assert!(task.await.unwrap().iter().all(|r| r.as_ref().unwrap().status == EnrichStatus::NotFound));
        for input in requests { assert!(svc.enrich_one(input, EnrichOptions::default()).await.unwrap().from_cache); }
        assert_eq!(transport.calls.load(Ordering::SeqCst), 8, "cache hits never repeat queries");

        // Mix metadata and icon transports across many callers. The service-
        // wide bound applies even when multiple batches are in flight.
        let mut tasks = Vec::new();
        for i in 0..24 {
            let svc = svc.clone();
            tasks.push(tokio::spawn(async move {
                if i % 2 == 0 {
                    svc.api_get("https://api.modrinth.com/v2/project/test", &[], 1024).await
                } else {
                    let policy = AssetPolicy { allowed_hosts: DEFAULT_ASSET_HOSTS.iter().map(|h| h.to_string()).collect(), max_redirects: 0, max_bytes: 1024 };
                    svc.fetch_bounded("https://cdn.modrinth.com/icon.png", &[], &policy).await
                }
            }));
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while transport.active.load(Ordering::SeqCst) < 8 { transport.started.notified().await; }
        }).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(transport.calls.load(Ordering::SeqCst), 16, "only eight more transports may start");
        assert_eq!(transport.peak.load(Ordering::SeqCst), 8);
        for task in &tasks { task.abort(); }
        for task in tasks { assert!(task.await.unwrap_err().is_cancelled()); }
        assert_eq!(transport.active.load(Ordering::SeqCst), 0, "cancellation drops every active IO future");
        assert_eq!(svc.request_slots.available_permits(), 8);
    }

    #[tokio::test]
    async fn overlapping_same_content_reuses_the_first_completed_lookup() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct SlowTransport(AtomicUsize);
        #[async_trait]
        impl HttpTransport for SlowTransport {
            async fn post_json(&self, url: &str, _: &[(String, String)], _: &Value) -> Result<HttpResponse, TransportError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(30)).await;
                Ok(json_response(200, if url.ends_with("/version_files") { json!({}) } else { json!({"data":{"exactMatches":[]}}) }))
            }
            async fn get(&self, _: &str, _: &[(String, String)], _: u64) -> Result<HttpResponse, TransportError> { Ok(status_response(404)) }
        }
        let tmp = tempfile::tempdir().unwrap();
        let transport = Arc::new(SlowTransport(AtomicUsize::new(0)));
        let svc = EnrichmentService::new(config(tmp.path())).unwrap().with_transport(transport.clone())
            .with_api_keys(Arc::new(StaticApiKey(Some("test-key".into()))));
        let (a, b) = tokio::join!(svc.enrich_one(input(b"same"), EnrichOptions::default()), svc.enrich_one(input(b"same"), EnrichOptions::default()));
        assert_ne!(a.unwrap().from_cache, b.unwrap().from_cache);
        assert_eq!(transport.0.load(Ordering::SeqCst), 2, "one request per provider despite concurrent callers");
        assert!(svc.enrichment_locks.lock().await.values().all(|lock| lock.strong_count() == 0));
    }

    #[test]
    fn enrichment_configuration_cannot_escape_file_or_transport_caps() {
        use crate::mod_scanner::ModEnrichment;
        let tmp = tempfile::tempdir().unwrap();
        for (value, expected) in [(0, 2), (4, 4), (usize::MAX, 8)] {
            let mut cfg = config(tmp.path()); cfg.concurrency = value;
            let svc = EnrichmentService::new(cfg).unwrap();
            assert_eq!(svc.file_concurrency(), expected);
            assert_eq!(svc.request_slots.available_permits(), 2 * expected);
        }
        for (value, expected) in [(0, 1), (5, 5), (usize::MAX, 16)] {
            let mut cfg = config(tmp.path());
            cfg.http_concurrency = Some(value);
            let svc = EnrichmentService::new(cfg).unwrap();
            assert_eq!(svc.request_slots.available_permits(), expected);
        }
    }

    #[tokio::test]
    async fn rate_limit_cooldown_is_shared_and_cancellable_without_blocking_other_provider() {
        let tmp = tempfile::tempdir().unwrap();
        let transport = Arc::new(MockTransport::new());
        transport.rule(HttpMethod::Post, "/version_files", HttpResponse { status: 429, headers: vec![("retry-after".into(), "1".into())], body: Vec::new() });
        let svc = service(config(tmp.path()), transport.clone());
        assert_eq!(svc.api_post("https://api.modrinth.com/v2/version_files", &[], &json!({})).await.unwrap().status, 429);
        let waiting = svc.api_get("https://api.modrinth.com/v2/project/test", &[], 1024);
        assert!(tokio::time::timeout(Duration::from_millis(30), waiting).await.is_err());
        assert_eq!(transport.call_count(), 1, "peer obeys Retry-After before sending");
        svc.api_get("https://api.curseforge.com/v1/mods/42", &[], 1024).await.unwrap();
        assert_eq!(transport.call_count(), 2, "the other provider is independent");
        assert_eq!(svc.request_slots.available_permits(), 8, "cancelled backoff holds no transport permit");
    }

    #[test]
    fn modrinth_exact_version_side_is_retained_even_when_jar_says_both() {
        let version = json!({"id":"Y2YtN7G7", "environment":"client_only", "files":[]});
        let project = json!({"id":"KPsw5jDu", "client_side":"required", "server_side":"unsupported"});
        let matched = build_modrinth_match("KPsw5jDu", &version, Some(&project), None);
        assert_eq!(matched.environment.as_deref(), Some("client_only"));
        assert_eq!(matched.server_side.as_deref(), Some("unsupported"));
        let saved = serde_json::to_vec(&matched).unwrap();
        let restored: ProviderMatch = serde_json::from_slice(&saved).unwrap();
        assert_eq!(restored, matched);
    }


    #[test]
    fn image_magic_validation_accepts_only_supported_formats() {
        assert_eq!(sniff_image_mime(&png()), Some("image/png"));
        assert_eq!(sniff_image_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        let mut webp = b"RIFF".to_vec();
        webp.extend_from_slice(&[0, 0, 0, 0]);
        webp.extend_from_slice(b"WEBP");
        assert_eq!(sniff_image_mime(&webp), Some("image/webp"));
        assert_eq!(sniff_image_mime(b"GIF89a..."), Some("image/gif"));

        assert_eq!(sniff_image_mime(b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"), None);
        assert_eq!(sniff_image_mime(b"<!doctype html><html></html>"), None);
        assert_eq!(sniff_image_mime(b"{\"json\":true}"), None);
        assert_eq!(sniff_image_mime(b""), None);
    }

    #[test]
    fn asset_key_must_be_exact_sha256() {
        assert!(is_valid_asset_key(&"a".repeat(64)));
        assert!(!is_valid_asset_key(""));
        assert!(!is_valid_asset_key(&"A".repeat(64)));
        assert!(!is_valid_asset_key(&"a".repeat(63)));
        assert!(!is_valid_asset_key(&"a".repeat(65)));
        assert!(!is_valid_asset_key("../etc/passwd"));
        assert!(!is_valid_asset_key("deadbeef/../../etc/passwd"));
    }

    #[tokio::test]
    async fn path_traversal_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = service(config(tmp.path()), Arc::new(MockTransport::new()));
        for key in ["../etc/passwd", "..%2f..", "a/b", "", &"a".repeat(64).to_uppercase()] {
            assert!(svc.read_asset(key).await.is_err(), "key {key:?} must be rejected");
            assert!(svc.asset_path(key).is_none(), "key {key:?} must not resolve");
        }
    }

    #[tokio::test]
    async fn embedded_icon_is_validated_and_content_addressed() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = service(config(tmp.path()), Arc::new(MockTransport::new()));
        let icon = svc.store_embedded_icon(&png()).await.unwrap();
        let key = icon.asset_key.clone().unwrap();
        assert_eq!(key, lower_hex(&sha2::Sha256::digest(&png())));
        // Idempotent: storing the same bytes twice is fine.
        let again = svc.store_embedded_icon(&png()).await.unwrap();
        assert_eq!(again.asset_key, Some(key.clone()));

        let read = svc.read_asset(&key).await.unwrap().unwrap();
        assert_eq!(read.mime, "image/png");
        assert_eq!(read.bytes, png());

        // SVG is rejected outright.
        assert!(svc.store_embedded_icon(b"<svg/>").await.is_err());
    }

    #[test]
    fn asset_url_policy_blocks_ssrf_shapes() {
        let policy = AssetPolicy {
            allowed_hosts: DEFAULT_ASSET_HOSTS.iter().map(|h| h.to_string()).collect(),
            max_redirects: 3,
            max_bytes: 1024,
        };
        assert!(validate_asset_url("https://cdn.modrinth.com/data/x/icon.png", &policy).is_ok());
        assert!(validate_asset_url("http://cdn.modrinth.com/x.png", &policy).is_err());
        assert!(validate_asset_url("https://evil.example.com/x.png", &policy).is_err());
        assert!(validate_asset_url("https://user:pass@cdn.modrinth.com/x.png", &policy).is_err());
        assert!(validate_asset_url("https://cdn.modrinth.com:8443/x.png", &policy).is_err());
        assert!(validate_asset_url("https://cdn.modrinth.com/x.png#frag", &policy).is_err());
        assert!(validate_asset_url("https://127.0.0.1/x.png", &policy).is_err());
    }

    #[test]
    fn disallowed_ip_ranges() {
        for ip in ["127.0.0.1", "10.0.0.1", "172.16.5.5", "192.168.1.1", "169.254.1.1", "0.0.0.0", "100.64.0.1", "::1", "fc00::1", "fe80::1"] {
            assert!(is_disallowed_ip(ip.parse().unwrap()), "{ip} must be blocked");
        }
        for ip in ["1.1.1.1", "93.184.216.34", "2606:4700:4700::1111"] {
            assert!(!is_disallowed_ip(ip.parse().unwrap()), "{ip} must be allowed");
        }
    }

    #[tokio::test]
    async fn redirect_to_private_host_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let transport = Arc::new(MockTransport::new());
        transport.rule(
            HttpMethod::Get,
            "cdn.modrinth.com",
            HttpResponse {
                status: 302,
                headers: vec![("location".to_string(), "https://media.forgecdn.net/grab.png".to_string())],
                body: Vec::new(),
            },
        );
        let dns = Arc::new(StaticDns(vec![IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))]));
        let svc = EnrichmentService::new(config(tmp.path()))
            .unwrap()
            .with_transport(transport)
            .with_dns(dns);
        let policy = AssetPolicy { allowed_hosts: DEFAULT_ASSET_HOSTS.iter().map(|h| h.to_string()).collect(), max_redirects: 3, max_bytes: 1024 };
        let error = svc
            .fetch_bounded("https://cdn.modrinth.com/x.png", &[], &policy)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("disallowed"));
    }

    #[tokio::test]
    async fn exact_hash_enrichment_resolves_and_caches() {
        let tmp = tempfile::tempdir().unwrap();
        let bytes = b"a-jar";
        let input = input(bytes);
        let sha512 = input.hashes.sha512.clone().unwrap();
        let sha1 = input.hashes.sha1.clone().unwrap();

        let transport = Arc::new(MockTransport::new());
        transport.rule(
            HttpMethod::Post,
            "/version_files",
            modrinth_hash_response(&sha512, "proj-1", &sha1),
        );
        transport.rule(
            HttpMethod::Get,
            "/project/proj-1",
            modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"),
        );
        transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
        transport.rule(
            HttpMethod::Post,
            "/fingerprints/432",
            curseforge_fp_response(input.hashes.murmur2.unwrap(), 42, 99, &sha1),
        );
        transport.rule(HttpMethod::Get, "/mods/42", curseforge_mod_response(42, "https://media.forgecdn.net/avatars/42.png"));
        transport.rule(HttpMethod::Get, "/icon.png", image_response("image/png", &png()));

        let svc = service(config(tmp.path()), transport.clone());
        let first = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
        assert_eq!(first.status, EnrichStatus::Resolved);
        assert!(!first.from_cache);
        assert_eq!(first.modrinth.as_ref().unwrap().title.as_deref(), Some("My Mod"));
        assert!(first.curseforge.as_ref().unwrap().title.is_some(), "both providers must retain their project details");
        assert!(transport.calls.lock().unwrap().iter().any(|call| call.url.ends_with("/mods/42")));
        assert_eq!(first.preferred, Some(Provider::Modrinth));
        assert!(first.modrinth.as_ref().unwrap().icon.as_ref().unwrap().asset_key.is_some());

        let calls_after_first = transport.call_count();

        // Same file, no force: served entirely from cache, no new requests.
        let second = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
        assert!(second.from_cache);
        assert_eq!(second.status, EnrichStatus::Resolved);
        assert_eq!(transport.call_count(), calls_after_first, "cached enrich must not fetch");
    }

    #[tokio::test]
    async fn force_bypasses_ttl_and_conditional_icon_request() {
        let tmp = tempfile::tempdir().unwrap();
        let bytes = b"force-jar";
        let input = input(bytes);
        let sha512 = input.hashes.sha512.clone().unwrap();
        let sha1 = input.hashes.sha1.clone().unwrap();

        let transport = Arc::new(MockTransport::new());
        transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(&sha512, "proj-1", &sha1));
        transport.rule(HttpMethod::Get, "/project/proj-1", modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"));
        transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
        transport.rule(HttpMethod::Post, "/fingerprints/432", status_response(200)); // empty match
        transport.rule(HttpMethod::Get, "/icon.png", image_response("image/png", &png()));

        let svc = service(config(tmp.path()), transport.clone());
        let _ = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
        let calls_after_first = transport.call_count();

        let forced = svc.enrich_one(input.clone(), EnrichOptions { force: true }).await.unwrap();
        assert!(!forced.from_cache);
        assert!(transport.call_count() > calls_after_first, "force must re-query upstream");
    }

    #[tokio::test]
    async fn negative_notfound_uses_short_ttl_without_refetch() {
        let tmp = tempfile::tempdir().unwrap();
        let bytes = b"unknown-jar";
        let input = input(bytes);

        let transport = Arc::new(MockTransport::new());
        transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({})));
        transport.rule(HttpMethod::Post, "/fingerprints/432", json_response(200, json!({ "data": { "exactMatches": [] } })));

        let svc = service(config(tmp.path()), transport.clone());
        let first = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
        assert_eq!(first.status, EnrichStatus::NotFound);
        let calls = transport.call_count();

        let second = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
        assert_eq!(second.status, EnrichStatus::NotFound);
        assert!(second.from_cache);
        assert_eq!(transport.call_count(), calls, "negative cache must not refetch within TTL");
    }

    #[tokio::test]
    async fn failed_refetch_preserves_previous_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let bytes = b"preserve-jar";
        let input = input(bytes);
        let sha512 = input.hashes.sha512.clone().unwrap();
        let sha1 = input.hashes.sha1.clone().unwrap();

        let transport = Arc::new(MockTransport::new());
        transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(&sha512, "proj-1", &sha1));
        transport.rule(HttpMethod::Get, "/project/proj-1", modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"));
        transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
        transport.rule(HttpMethod::Post, "/fingerprints/432", status_response(200));
        transport.rule(HttpMethod::Get, "/icon.png", image_response("image/png", &png()));

        let svc = service(config(tmp.path()), transport.clone());
        let first = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
        assert!(first.modrinth.is_some());

        // Now every upstream call fails.
        transport.clear();
        transport.rule(HttpMethod::Post, "/version_files", status_response(500));
        transport.rule(HttpMethod::Post, "/fingerprints/432", status_response(500));
        transport.rule(HttpMethod::Get, "/icon.png", status_response(500));

        let forced = svc.enrich_one(input.clone(), EnrichOptions { force: true }).await.unwrap();
        assert_eq!(forced.status, EnrichStatus::Error);
        assert!(forced.stale);
        assert_eq!(forced.modrinth.as_ref().unwrap().title.as_deref(), Some("My Mod"), "old metadata preserved");
        assert!(forced.fetch_error.is_some());
    }

    #[tokio::test]
    async fn curseforge_murmur_collision_is_discarded() {
        let tmp = tempfile::tempdir().unwrap();
        let bytes = b"collision-jar";
        let input = input(bytes);
        let local_sha1 = input.hashes.sha1.clone().unwrap();

        let transport = Arc::new(MockTransport::new());
        transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({})));
        // CF returns a fingerprint match whose sha1 does NOT match the local file.
        transport.rule(
            HttpMethod::Post,
            "/fingerprints/432",
            curseforge_fp_response(input.hashes.murmur2.unwrap(), 42, 99, &"f".repeat(40)),
        );

        let svc = service(config(tmp.path()), transport.clone());
        let result = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
        assert!(result.curseforge.is_none(), "collision must not surface as a match");
        assert_eq!(result.status, EnrichStatus::NotFound);
        assert_ne!(local_sha1, "f".repeat(40));
    }

    #[tokio::test]
    async fn platform_hint_selects_preferred_provider_and_icon() {
        let tmp = tempfile::tempdir().unwrap();
        let bytes = b"hinted-jar";
        let mut input = input(bytes);
        let sha512 = input.hashes.sha512.clone().unwrap();
        let sha1 = input.hashes.sha1.clone().unwrap();
        let fp = input.hashes.murmur2.unwrap();
        input.platform_hint = Some(PlatformHint {
            provider: Provider::CurseForge,
            project_id: Some("42".to_string()),
            version_id: None,
            file_id: Some("99".to_string()),
            url: None,
        });

        let transport = Arc::new(MockTransport::new());
        transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(&sha512, "proj-1", &sha1));
        transport.rule(HttpMethod::Get, "/project/proj-1", modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"));
        transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
        transport.rule(HttpMethod::Post, "/fingerprints/432", curseforge_fp_response(fp, 42, 99, &sha1));
        transport.rule(HttpMethod::Get, "/mods/42", curseforge_mod_response(42, "https://media.forgecdn.net/avatars/42.png"));
        transport.rule(HttpMethod::Get, "media.forgecdn.net", image_response("image/png", &png()));
        transport.rule(HttpMethod::Get, "cdn.modrinth.com", image_response("image/png", &png()));

        let svc = service(config(tmp.path()), transport.clone());
        let result = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
        assert_eq!(result.preferred, Some(Provider::Modrinth));
        // Both matches are preserved.
        assert!(result.modrinth.is_some());
        assert!(result.curseforge.is_some());

        let resolution = resolve_icon(&result, None);
        assert_eq!(resolution.source, IconSource::Provider(Provider::Modrinth));
    }

    #[tokio::test]
    async fn embedded_icon_used_when_no_provider_icon() {
        let tmp = tempfile::tempdir().unwrap();
        let mut enrichment = Enrichment::default();
        enrichment.modrinth = Some(ProviderMatch { provider: Provider::Modrinth, project_id: "p".into(), ..Default::default() });
        enrichment.preferred = Some(Provider::Modrinth);
        let placeholder = resolve_icon(&enrichment, None);
        assert_eq!(placeholder.source, IconSource::Placeholder);

        let svc = service(config(tmp.path()), Arc::new(MockTransport::new()));
        let embedded = svc.store_embedded_icon(&png()).await.unwrap();
        let resolution = resolve_icon(&enrichment, Some(&embedded));
        assert_eq!(resolution.source, IconSource::Embedded);
        assert!(resolution.asset_key.is_some());
    }

    #[tokio::test]
    async fn expired_icon_is_revalidated_with_304() {
        let tmp = tempfile::tempdir().unwrap();
        let bytes = b"revalidate-jar";
        let input = input(bytes);
        let sha512 = input.hashes.sha512.clone().unwrap();
        let sha1 = input.hashes.sha1.clone().unwrap();

        let transport = Arc::new(MockTransport::new());
        transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(&sha512, "proj-1", &sha1));
        transport.rule(HttpMethod::Get, "/project/proj-1", modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"));
        transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
        transport.rule(HttpMethod::Post, "/fingerprints/432", status_response(200));
        transport.rule(HttpMethod::Get, "/icon.png", image_response("image/png", &png()));

        let mut cfg = config(tmp.path());
        // Both metadata and icon TTLs are zero, so the second pass refetches the
        // metadata and issues a *conditional* icon request (not a blind 304 for
        // a request that was never made).
        cfg.ttl_days = 0;
        cfg.asset_ttl_days = 0;
        let svc = service(cfg, transport.clone());
        let first = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
        assert_eq!(first.modrinth.as_ref().unwrap().icon.as_ref().unwrap().status, IconStatus::Downloaded);

        transport.clear();
        transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(&sha512, "proj-1", &sha1));
        transport.rule(HttpMethod::Get, "/project/proj-1", modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"));
        transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
        transport.rule(HttpMethod::Post, "/fingerprints/432", status_response(200));
        transport.rule(HttpMethod::Get, "/icon.png", status_response(304));

        let second = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
        assert!(transport.sent_header("if-none-match"), "expired icon revalidation must be conditional");
        assert!(transport.last_url().unwrap().contains("/icon.png"));
        let icon = second.modrinth.as_ref().unwrap().icon.as_ref().unwrap();
        assert_eq!(icon.status, IconStatus::Revalidated);
        assert_eq!(second.status, EnrichStatus::Resolved);
        assert!(icon.asset_key.is_some());
        assert!(svc.read_asset(icon.asset_key.as_deref().unwrap()).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn disabled_service_skips_without_io() {
        let tmp = tempfile::tempdir().unwrap();
        let transport = Arc::new(MockTransport::new());
        let mut cfg = config(tmp.path());
        cfg.enabled = false;
        let svc = service(cfg, transport.clone());
        let result = svc.enrich_one(input(b"x"), EnrichOptions::default()).await.unwrap();
        assert_eq!(result.status, EnrichStatus::Skipped);
        assert_eq!(transport.call_count(), 0);
    }

    // -- scanner-core adapter ------------------------------------------------

    #[tokio::test]
    async fn scanner_adapter_maps_provider_and_returns_validated_icon_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let bytes = b"adapter-jar";
        let hashes = FileHashes::from_bytes(bytes);
        let sha512 = hashes.sha512.clone().unwrap();
        let sha1 = hashes.sha1.clone().unwrap();

        let transport = Arc::new(MockTransport::new());
        transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(&sha512, "proj-1", &sha1));
        transport.rule(HttpMethod::Get, "/project/proj-1", modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"));
        transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
        transport.rule(HttpMethod::Post, "/fingerprints/432", status_response(200));
        transport.rule(HttpMethod::Get, "/icon.png", image_response("image/png", &png()));

        let svc = service(config(tmp.path()), transport.clone());
        let input = crate::mod_scanner::EnrichmentInput {
            file: "adapter.jar".into(),
            sha1,
            sha512,
            murmur2: hashes.murmur2.unwrap(),
            preferred_name: Some("Adapter Mod".into()),
            catalog_evidence: Default::default(),
            mod_id_hint: Some("adapter".into()),
            version_hint: Some("1.0".into()),
            force: false,
            platform_hint: None,
        };
        let output =
            crate::mod_scanner::ModEnrichment::enrich_file(&svc, input).await.unwrap();
        assert_eq!(output.enrichment.provider.as_deref(), Some("modrinth"));
        assert_eq!(output.enrichment.provider_mod_id.as_deref(), Some("proj-1"));
        assert_eq!(output.enrichment.title.as_deref(), Some("My Mod"));
        assert_eq!(output.enrichment.downloads, Some(1234));
        assert!(output.enrichment.icon_asset_key.is_none(), "core owns the asset key");
        let physical = output.enrichment.file_metadata.iter().find(|m| m.provider == Provider::Modrinth).unwrap();
        assert!(physical.exact_file.is_some(), "scanner must retain exact-file facts, not just the preferred title");
        assert!(physical.exact_file.as_ref().unwrap().dependencies.is_none(), "missing is not an empty dependency list");
        let persisted: crate::mod_scanner::Enrichment = serde_json::from_slice(&serde_json::to_vec(&output.enrichment).unwrap()).unwrap();
        assert_eq!(persisted.file_metadata, output.enrichment.file_metadata);

        let icon = output.icon.expect("validated icon bytes are returned to the core");
        assert_eq!(icon.mime, "image/png");
        assert_eq!(icon.bytes, png());
        assert_eq!(sniff_image_mime(&icon.bytes), Some("image/png"));
        assert!(icon.source_url.is_some());
    }

    #[tokio::test]
    async fn scanner_adapter_reports_notfound_without_an_icon() {
        let tmp = tempfile::tempdir().unwrap();
        let hashes = FileHashes::from_bytes(b"unknown-adapter-jar");
        let transport = Arc::new(MockTransport::new());
        transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({})));
        transport.rule(
            HttpMethod::Post,
            "/fingerprints/432",
            json_response(200, json!({ "data": { "exactMatches": [] } })),
        );
        let svc = service(config(tmp.path()), transport.clone());
        let input = crate::mod_scanner::EnrichmentInput {
            file: "unknown.jar".into(),
            sha1: hashes.sha1.clone().unwrap(),
            sha512: hashes.sha512.clone().unwrap(),
            murmur2: hashes.murmur2.unwrap(),
            preferred_name: None,
            catalog_evidence: Default::default(),
            mod_id_hint: None,
            version_hint: None,
            force: false,
            platform_hint: None,
        };
        let output =
            crate::mod_scanner::ModEnrichment::enrich_file(&svc, input).await.unwrap();
        assert!(output.enrichment.provider.is_none());
        assert!(output.icon.is_none());
        assert!(output.enrichment.fetch_error.is_none(), "honest miss is not an error");
    }

    #[tokio::test]
    async fn scanner_adapter_prefers_modrinth_without_losing_download_provenance() {
        let tmp = tempfile::tempdir().unwrap();
        let bytes = b"hinted-adapter-jar";
        let hashes = FileHashes::from_bytes(bytes);
        let sha512 = hashes.sha512.clone().unwrap();
        let sha1 = hashes.sha1.clone().unwrap();
        let fp = hashes.murmur2.unwrap();

        let transport = Arc::new(MockTransport::new());
        transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(&sha512, "proj-1", &sha1));
        transport.rule(HttpMethod::Get, "/project/proj-1", modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"));
        transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
        transport.rule(HttpMethod::Post, "/fingerprints/432", curseforge_fp_response(fp, 42, 99, &sha1));
        transport.rule(HttpMethod::Get, "/mods/42", curseforge_mod_response(42, "https://media.forgecdn.net/avatars/42.png"));
        transport.rule(HttpMethod::Get, "media.forgecdn.net", image_response("image/png", &png()));
        transport.rule(HttpMethod::Get, "cdn.modrinth.com", image_response("image/png", &png()));

        let svc = service(config(tmp.path()), transport.clone());
        let input = crate::mod_scanner::EnrichmentInput {
            file: "hinted.jar".into(),
            sha1,
            sha512,
            murmur2: fp,
            preferred_name: None,
            catalog_evidence: Default::default(),
            mod_id_hint: None,
            version_hint: None,
            force: false,
            platform_hint: Some(PlatformHint {
                provider: Provider::CurseForge,
                project_id: Some("42".into()),
                version_id: None,
                file_id: Some("99".into()),
                url: None,
            }),
        };
        let output =
            crate::mod_scanner::ModEnrichment::enrich_file(&svc, input).await.unwrap();
        assert_eq!(output.enrichment.provider.as_deref(), Some("modrinth"));
        assert_eq!(output.enrichment.provider_mod_id.as_deref(), Some("proj-1"));
        let icon = output.icon.expect("Modrinth icon returned");
        assert_eq!(icon.mime, "image/png");
        assert!(icon.source_url.as_deref().unwrap_or_default().contains("modrinth"));
    }

    #[test]
    fn platform_hint_from_record_maps_only_known_providers() {
        let hint = PlatformHint::from_record("CurseForge", Some("42"), None, Some("99"), None).unwrap();
        assert_eq!(hint.provider, Provider::CurseForge);
        assert_eq!(hint.project_id.as_deref(), Some("42"));
        assert_eq!(hint.file_id.as_deref(), Some("99"));
        assert_eq!(hint.version_id, None);
        assert!(PlatformHint::from_record("github", Some("1"), None, None, None).is_none());
        assert!(PlatformHint::from_record("", None, None, None, None).is_none());
        // Empty ids are dropped rather than stored as empty strings.
        let hint = PlatformHint::from_record("modrinth", Some("  "), None, None, None).unwrap();
        assert_eq!(hint.project_id, None);
    }

    #[test]
    fn cache_key_prefers_sha512_then_sha1_then_murmur() {
        let h = FileHashes { sha1: Some("aa".into()), sha512: Some("BB".into()), murmur2: Some(7) };
        assert_eq!(h.cache_key().unwrap(), "sha512:bb");
        let h = FileHashes { sha1: Some("AA".into()), sha512: None, murmur2: Some(7) };
        assert_eq!(h.cache_key().unwrap(), "sha1:aa");
        let h = FileHashes { sha1: None, sha512: None, murmur2: Some(7) };
        assert_eq!(h.cache_key().unwrap(), "murmur2:7");
    }

    #[test]
    fn hashes_from_bytes_matches_known_values() {
        // sha1("abc") = a9993e364706816aba3e25717850c26c9cd0d89d
        let h = FileHashes::from_bytes(b"abc");
        assert_eq!(h.sha1.as_deref(), Some("a9993e364706816aba3e25717850c26c9cd0d89d"));
    }
}
