//! Persisted application models, independent of the storage implementation.
use crate::instance::InstanceMetadata;
use serde::{Deserialize, Serialize};

/// Canonical instance lifecycle event kinds (exact persisted strings).
///
/// `BACKUP` and `ROLLBACK` are reserved for future features and are defined but
/// not emitted yet; only kinds that actually happen today are recorded.
pub mod event_kind {
    pub const START: &str = "start";
    pub const STOP: &str = "stop";
    pub const CRASH: &str = "crash";
    pub const RECOVER: &str = "recover";
    pub const INSTALL: &str = "install";
    pub const BACKUP: &str = "backup";
    pub const ROLLBACK: &str = "rollback";
    pub const BRIDGE_INSTALL: &str = "bridge_install";
    pub const BRIDGE_UNINSTALL: &str = "bridge_uninstall";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredInstance {
    pub metadata: InstanceMetadata,
    pub last_error: Option<String>,
    pub recovery_required: bool,
}

/// One durable instance lifecycle event, ordered by `id` (insertion order).
///
/// `details` is an untyped JSON document persisted as a JSON string in SQLite;
/// `log_id` links a `crash`/`start`/`stop` event to the run's process log when
/// one is available.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstanceEvent {
    pub id: i64,
    pub instance_id: String,
    pub kind: String,
    pub created_at: String,
    pub log_id: Option<String>,
    pub message: String,
    pub details: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    pub id: String,
    pub instance_id: String,
    pub actor_sub: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub pid: Option<u32>,
    pub process_identity: Option<String>,
    pub outcome: String,
    pub error: Option<String>,
    pub exit_code: Option<i32>,
}
