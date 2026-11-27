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

mod assets;
mod cache;
mod enrichment;
mod project_names;
mod providers;
mod release_labels;
mod scanner_adapter;
mod transport;
mod types;

pub use project_names::ProjectName;
pub(crate) use project_names::{publisher_project, MAX_NAMES_PER_FILE};
pub use release_labels::{ReleaseCache, ReleaseLabel};
pub use transport::{
    is_disallowed_ip, sniff_image_mime, validate_asset_url, ApiKeyProvider, AssetPolicy,
    DnsResolver, EnvApiKeyProvider, HttpMethod, HttpResponse, HttpTransport, ReqwestTransport,
    SystemDnsResolver, TransportError, ValidatedUrl,
};
pub use types::{
    resolve_icon, AssetBytes, CachedLinks, DescriptionFormat, EnrichInput, EnrichOptions,
    EnrichStatus, Enrichment, EnrichmentConfig, EnrichmentError, FileHashes, IconResolution,
    IconSource, IconState, IconStatus, ModDescription, PlatformHint, Provider, ProviderLink,
    ProviderMatch, ResolvedIcon,
};
use cache::{atomic_write, set_dir_permissions, CacheEntry, CacheStore, LookupResult};
use scanner_adapter::{
    backoff_ms, build_curseforge_match, build_enrichment, build_modrinth_match, choose_preferred,
    curseforge_file_sha1, curseforge_fingerprint, is_safe_provider_id, is_valid_asset_key,
    json_opt_str, json_str, previous_icon, provider_link, retry_after_ms, set_match_icon,
    Decision,
};
use transport::extension_for_mime;
use types::env_u64;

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

}

#[cfg(test)]
mod tests;
