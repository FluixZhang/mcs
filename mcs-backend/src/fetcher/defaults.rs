//! Shared schema defaults and runtime fallbacks; kept private to the fetcher module.

pub(super) const MOJANG_MANIFEST_URL: &str =
    "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json";
pub(super) const PAPERMC_API_BASE_URL: &str = "https://fill.papermc.io/v3";
pub(super) const MODRINTH_BASE_URL: &str = "https://api.modrinth.com/v2";
pub(super) const CURSEFORGE_BASE_URL: &str = "https://api.curseforge.com/v1";
pub(super) const CURSEFORGE_API_KEY: &str = "";
pub(super) const USER_AGENT: &str = concat!("mcs-platform/", env!("CARGO_PKG_VERSION"));
pub(super) const REQUEST_TIMEOUT_SECS: i64 = 30;
pub(super) const DOWNLOAD_CONCURRENCY: i64 = 10;
pub(super) const CACHE_ENABLED: bool = true;
pub(super) const CACHE_MAX_SIZE_GB: i64 = 20;
pub(super) const DELIVERY_STRATEGY: &str = "hardlink_with_copy";

// Preserve the existing client-wide timeout. The schema's request_timeout_secs
// is not currently applied to this synchronous client constructor.
pub(super) const HTTP_CLIENT_TIMEOUT_SECS: u64 = 120;
