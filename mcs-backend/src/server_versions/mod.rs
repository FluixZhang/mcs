//! Application-layer server version classification, policy, query APIs, Java resolution,
//! base-install validation, Fabric installer selection, and Bridge validation access.

pub mod api;
pub mod classify;
pub mod policy;
pub mod service;

#[cfg(test)]
mod tests;

pub use classify::{
    classify_release, compare_version_desc, has_prerelease_marker, is_standard_numeric_version,
    Channel, Classification,
};
pub use policy::{
    compare_mc_desc, evaluate_mc_version, is_mc_version_supported, is_validation_mc_supported,
    summary as mc_policy_summary, McPolicySummary, McSupportTier, McVersionPolicy,
    McVersionPolicyEvaluation, MIN_SUPPORTED_MC_VERSION,
};
pub use service::{
    CatalogError, FabricInstallerCandidate, JavaResolution, LoaderItem, LoadersMeta, LoadersPage,
    MinecraftItem, MinecraftPage, ServerVersionCatalogService, FABRIC_DELAY_SECS,
};
