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
    /// A full/incremental/single-file mod scan finished (or failed). Its
    /// `log_id` is a scan id read back through the mod-scan log endpoint.
    pub const MOD_SCAN: &str = "mod_scan";
    /// A single-mod refresh finished (or failed). Same log linkage as
    /// [`MOD_SCAN`], but the kind distinguishes the trigger for the UI.
    pub const MOD_REFRESH: &str = "mod_refresh";
}

/// Namespaces a durable [`InstanceEvent::log_id`] can point at, so a client
/// never has to guess which endpoint serves the linked log.
///
/// Run logs and scan logs are stored in different trees and validated by
/// different rules; without this an event's `log_id` would be ambiguous.
pub mod log_kind {
    /// `<instance>/.mcs/runs/<log_id>.log` — a supervised MC process run log,
    /// served by `GET /api/instances/:id/logs/:log_id`.
    pub const RUN: &str = "run";
    /// `<instance>/.mcs/operations/<category>/<operation_id>.log` — a durable
    /// operation log (sync, diagnose, add, delete, upgrade, backup, etc.),
    /// served by the `GET /api/instances/:id/mod-scans/:operation_id/log` route.
    pub const SCAN: &str = "scan";
}

/// Internal per-instance metadata directory (shared convention with the mods
/// API) that scopes durable operation files away from the MC process log tree.
pub const SCAN_LOG_DIR: &str = crate::instance::paths::MCS_META_DIR;
/// Unified operations directory under [`SCAN_LOG_DIR`] holding per-operation-type
/// subdirectories (`sync/`, `diagnose/`, `add/`, `delete/`, etc.).
pub const OPERATIONS_SUBDIR: &str = crate::instance::paths::OPERATIONS_DIR;
/// Legacy flat scan-log directory kept only for read/delete compatibility with
/// pre-existing instances.
pub const LEGACY_SCAN_LOG_SUBDIR: &str = "scan-logs";
/// Hard byte ceiling for one operation log; appends stop at the cap, never grow
/// an unbounded file even if a caller keeps appending.
pub const SCAN_LOG_LIMIT: u64 = 4 * 1024 * 1024;
/// Maximum number of operation logs retained per instance (newest by id win).
pub const SCAN_LOG_RETENTION: usize = 50;

/// Map a valid operation log id (`<prefix>-<digits>-<digits>`) to its fixed
/// category subdirectory under `<instance>/.mcs/operations/`.
pub fn operation_log_subdir(id: &str) -> &'static str {
    use crate::instance::paths::operation_dir;
    match id.split('-').next().unwrap_or("") {
        "modsync" => operation_dir::SYNC,
        "moddiagnose" => operation_dir::DIAGNOSE,
        "modadd" | "modupload" | "modselect" | "modinstall" | "modrecover" => operation_dir::ADD,
        "moddel" => operation_dir::DELETE,
        "moddis" | "modbulk" => operation_dir::DISABLE,
        "modenable" => operation_dir::ENABLE,
        "modclear" => operation_dir::CLEAR,
        "modupgrade" => operation_dir::UPGRADE,
        "backup" => operation_dir::BACKUP,
        "patch" => operation_dir::PATCH,
        "bridge" => operation_dir::BRIDGE,
        "install" | "installation" => operation_dir::INSTALL,
        "scan" | "refresh" => operation_dir::SCAN,
        _ => operation_dir::OTHER,
    }
}

/// Whether `id` has the operation log's `<lowercase-prefix>-<digits>-<digits>`
/// shape (for example `scan-…`, `modadd-…`, or `modinstall-…`). This validates
/// path safety, not event routing or operation-kind membership.
pub fn valid_scan_log_id(id: &str) -> bool {
    let mut parts = id.split('-');
    let Some(prefix) = parts.next() else { return false; };
    if prefix.is_empty() || !prefix.bytes().all(|byte| byte.is_ascii_lowercase()) {
        return false;
    }
    let (Some(started), Some(counter), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !started.is_empty()
        && started.bytes().all(|byte| byte.is_ascii_digit())
        && !counter.is_empty()
        && counter.bytes().all(|byte| byte.is_ascii_digit())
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
