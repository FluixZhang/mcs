//! Independent Minecraft server metadata maintenance subsystem (Design 1).
//!
//! Records upstream factual declarations (versions, release timestamps, raw types,
//! explicit requirements, official server/installer assets, and Fabric supplemental
//! answers) in an isolated SQLite catalog without coupling to web routes, task drawers,
//! foundation caches, JVM rules, or instance lifecycle.

pub mod config;
pub mod prism;
pub mod service;
pub mod store;
pub mod types;
pub mod upstream;

#[cfg(test)]
mod tests;

pub use config::{FeatureFlags, NAMESPACE as CONFIG_NAMESPACE};
pub use service::ServerMetadataService;
pub use store::CatalogStore;
pub use types::*;
