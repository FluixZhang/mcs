//! HTTP-independent application services and replaceable persistence boundary.
mod backup_settings;
pub use backup_settings::BackupSettings;
mod restart_settings;
pub use restart_settings::RestartSettings;
pub mod config;
pub mod model;
pub mod registration;
pub mod sqlite;
pub mod operation;
pub use operation::{Operation, OperationStatus, OperationQuery, OperationPage, OperationDetail, ActivitySummary, Cleanup};
pub mod store;
mod recovery;
mod service;

pub use config::ApplicationConfig;
pub use model::{event_kind, InstanceEvent, RunRecord, StoredInstance};
pub use registration::{LaunchEntrypoint, RegisterInstance};
pub use service::{Application, BridgeStatusView};
pub(crate) use service::PatchDecision;
pub use sqlite::SqliteStore;
pub use store::{ApplicationStore, StoreError, MAX_EVENT_LIMIT};
pub use recovery::{LinuxProcessInspector, ProcessInspector};

/// Positive countdown choices, also used as in-game announcement milestones.
/// Zero is an immediate action, not an announcement milestone.
pub const LIFECYCLE_DELAYS: &[u64] = &[10, 30, 60, 300, 600];

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    Invalid(String),
    #[error("Instance not found")]
    NotFound,
    #[error("{0}")]
    Conflict(String),
    #[error("Preflight checks failed")]
    Preflight(crate::instance::preflight::PreflightReport),
    #[error("Application storage or supervision unavailable")]
    Unavailable,
}
impl From<StoreError> for AppError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::NotFound(_) => Self::NotFound,
            StoreError::Conflict(_) => Self::Conflict("Instance ID, directory or run already exists".into()),
            StoreError::Unavailable(error) => { tracing::error!(%error, "Application repository failed"); Self::Unavailable }
        }
    }
}
impl From<crate::instance::InstanceError> for AppError {
    fn from(error: crate::instance::InstanceError) -> Self {
        use crate::instance::InstanceError;
        match error {
            InstanceError::LifecycleBusy => Self::Conflict(error.to_string()),
            InstanceError::NotFound(_) => Self::NotFound,
            InstanceError::NotStopped(_, state) => Self::Conflict(format!("Instance is {state:?}; only stopped instances may start")),
            error => Self::Invalid(error.to_string()),
        }
    }
}
pub(crate) fn now() -> String {
    format!("{:020}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis())
}
