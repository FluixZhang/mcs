//! Per-run local IPC for the Java 17 / NeoForge 1.20.4 bridge.
pub mod artifact;
pub(crate) mod forge_release;
pub mod ipc;
pub mod manual_validation;
#[cfg(test)]
mod offline_player_smoke;
pub mod validation_capabilities;
pub use ipc::*;
