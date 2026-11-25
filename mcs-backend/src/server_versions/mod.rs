//! Application-layer server version classification, query APIs, Java resolution,
//! base-install validation, Fabric installer selection, and Bridge validation raw access.

pub mod api;
pub mod classify;
pub mod service;

#[cfg(test)]
mod tests;

pub use classify::{
    classify_release, compare_version_desc, has_prerelease_marker, is_standard_numeric_version,
    Channel, Classification,
};
pub use service::{
    CatalogError, FabricInstallerCandidate, JavaResolution, LoaderItem, LoadersMeta, LoadersPage,
    MinecraftItem, MinecraftPage, ServerVersionCatalogService, FABRIC_DELAY_SECS,
};
