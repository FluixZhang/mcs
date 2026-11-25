//! Data Transfer Objects and Schema Models for Mod Additions.
//!
//! Enforces unified task schemas, plan specifications, and public/internal isolation:
//! public plans NEVER expose internal download URLs or sensitive backend storage paths.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

pub const MAX_SINGLE_FILE_BYTES: u64 = 256 * 1024 * 1024; // 256 MiB
pub const MAX_UPLOAD_BODY_LIMIT: usize = 257 * 1024 * 1024; // 257 MiB (256 MiB file + multipart overhead)
pub const MAX_PLAN_TOTAL_BYTES: u64 = 512 * 1024 * 1024; // 512 MiB
pub const MAX_PLAN_ITEMS: usize = 32;
pub const MAX_GLOBAL_STAGING_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB

#[cfg(test)]
fn default_true() -> bool {
    true
}

/// Generates a cryptographically secure random 64-hex-character token (256 bits).
pub fn secure_random_token() -> String {
    let mut bytes = [0u8; 32];
    let mut read_ok = false;
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        if f.read_exact(&mut bytes).is_ok() {
            read_ok = true;
        }
    }
    if !read_ok {
        unsafe {
            let ret = libc::getrandom(
                bytes.as_mut_ptr() as *mut libc::c_void,
                bytes.len(),
                0,
            );
            if ret != bytes.len() as isize {
                panic!("无法从系统安全随机源获取随机数");
            }
        }
    }
    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{:02x}", b);
    }
    hex
}

/// Exact verified platform association for an installed mod.
// Retired prepare-flow models are retained for regression tests only.
#[cfg(test)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledPlatformIdentity {
    pub provider: String,
    pub project_id: String,
    pub file_id: Option<String>,
    pub version_id: Option<String>,
}

/// Authoritative snapshot of an installed mod file in instance inventory.
#[cfg(test)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledModRecord {
    pub file_name: String,
    pub mod_id: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub sha1: Option<String>,
    pub sha512: Option<String>,
    pub enabled: bool,
    /// Provided virtual mod IDs from loader metadata (e.g. fabric.mod.json provides).
    pub provided_ids: Vec<String>,
    /// Verified exact platform associations (from cached enrichment via `verified_file_facts`).
    pub platforms: Vec<InstalledPlatformIdentity>,
}

// ---------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    CommunityPrepare,
    CommunityBatch,
    UploadInspect,
    Install,
    RecoveryAccept,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl TaskStatus {
    pub fn active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommunityFailureCode {
    DistributionRestricted,
    DownloadUnavailable,
    MetadataUnavailable,
    CandidateRejected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManualDownloadGuidance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_url: Option<String>,
}

/// Acquisition evidence only, never authority to publish or identify an uploaded JAR.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommunityFailure {
    pub code: CommunityFailureCode,
    pub provider: String,
    pub project_id: String,
    pub version_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_download: Option<ManualDownloadGuidance>,
}
/// Unified task representation returned to the caller.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub instance_id: String,
    pub kind: TaskKind,
    pub status: TaskStatus,
    pub phase: String,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
    pub current_file: Option<String>,
    pub total: usize,
    pub completed: usize,
    pub cancel_requested: bool,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub community_failure: Option<CommunityFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    pub log_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<Plan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_files: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_error: Option<String>,
}

/// Compact task view for bounded recent task listing (omits large plan).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSummary {
    pub id: String,
    pub instance_id: String,
    pub kind: TaskKind,
    pub status: TaskStatus,
    pub phase: String,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
    pub current_file: Option<String>,
    pub total: usize,
    pub completed: usize,
    pub cancel_requested: bool,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub community_failure: Option<CommunityFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    pub log_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
    /// Effective confirmation deadline from the authoritative plan/live lease.
    /// Present only on a currently resumable public plan_ready projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_expires_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_files: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_error: Option<String>,
}

impl From<&Task> for TaskSummary {
    fn from(t: &Task) -> Self {
        Self {
            id: t.id.clone(),
            instance_id: t.instance_id.clone(),
            kind: t.kind,
            status: t.status,
            phase: t.phase.clone(),
            started_ms: t.started_ms,
            finished_ms: t.finished_ms,
            current_file: t.current_file.clone(),
            total: t.total,
            completed: t.completed,
            cancel_requested: t.cancel_requested,
            error: t.error.clone(),
            community_failure: t.community_failure.clone(),
            batch_id: t.batch_id.clone(),
            log_id: t.log_id.clone(),
            plan_id: t.plan_id.clone(),
            plan_expires_at_ms: None, // Never trust an embedded historical plan.
            changed_files: t.changed_files.clone(),
            refresh_error: t.refresh_error.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Plan & Dependency Models
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetModView {
    pub provider: Option<String>,
    pub project_id: Option<String>,
    pub version_id: Option<String>,
    pub name: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub sha512: Option<String>,
    pub loader: Option<String>,
    pub game_versions: Vec<String>,
}

/// Public install item view. NEVER contains internal download_url.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallItemView {
    pub file_name: String,
    pub size_bytes: u64,
    pub sha1: Option<String>,
    pub sha512: Option<String>,
    pub is_dependency: bool,
    pub dependency_relation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DependencyView {
    pub id: String,
    pub name: Option<String>,
    pub icon_url: Option<String>,
    pub version_range: Option<String>,
    pub relation: String,
    pub required: bool,
    /// One of: "satisfied", "missing", "disabled", "conflict", "unknown"
    pub state: String,
    pub satisfied_by: Option<String>,
    pub file: Option<String>,
    pub reason: Option<String>,
    pub will_install: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiskView {
    pub code: String,
    pub message: String,
}

/// The public Execution Plan. Safe to serialize directly to clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub squaremap_config: Option<serde_json::Value>,
    pub plan_id: String,
    pub confirmation_token: String,
    pub expires_at_ms: u64,
    pub include_dependencies: bool,
    pub target_mod: TargetModView,
    pub install_items: Vec<InstallItemView>,
    pub dependencies: Vec<DependencyView>,
    pub risks: Vec<RiskView>,
    pub warnings: Vec<String>,
    pub blockers: Vec<String>,
}

// ---------------------------------------------------------------------------
// Backend Internal Plan, Artifacts, and Journal
// ---------------------------------------------------------------------------

/// Backend-only artifact descriptor holding download URLs and staging paths.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalArtifact {
    pub file_name: String,
    pub download_url: Option<String>,
    pub size_bytes: u64,
    pub sha1: Option<String>,
    pub sha512: Option<String>,
    pub is_dependency: bool,
    pub relation: Option<String>,
    pub staged_path: Option<PathBuf>,
}

/// Backend-only execution plan holding sensitive artifacts, incarnation bindings,
/// and physical file checksum snapshots.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalPlan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub squaremap_config_revision: Option<String>,
    pub plan: Plan,
    /// v2 closed selection cannot be changed through the legacy boolean select API.
    #[serde(default)]
    pub source_batch_id: Option<String>,
    /// Exact preparation task for new local uploads; old plans remain ungrouped.
    #[serde(default)]
    pub source_task_id:Option<String>,
    pub artifacts: Vec<InternalArtifact>,
    pub instance_id: String,
    pub instance_dev: u64,
    pub instance_ino: u64,
    pub instance_created_at: String,
    pub actor_sub: Option<String>,
    /// Resolver/source conclusions retained when the selected JAR batch is revalidated.
    #[serde(default)]
    pub preparation_blockers: Vec<String>,
    #[serde(default)]
    pub preparation_risks: Vec<RiskView>,
    /// Binds confirmation to the selected runtime and loader/MC environment.
    #[serde(default)]
    pub environment_fingerprint: String,
    pub physical_hashes: HashMap<String, String>,
    pub created_at_ms: u64,
    pub committed: bool,
    pub execution_task_id: Option<String>,
}

/// Persistent journal recorded during file publication to survive crashes
/// and detect incomplete / orphaned commits at startup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitJournal {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub includes_squaremap_config: bool,
    pub task_id: String,
    pub plan_id: String,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
    pub in_progress: bool,
    pub planned_files: Vec<String>,
    pub changed_files: Vec<String>,
    pub failed_files: Vec<String>,
    pub refresh_error: Option<String>,
}

// ---------------------------------------------------------------------------
// Recovery Models
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhysicalFileStatus {
    pub file_name: String,
    pub sha512: Option<String>,
    pub is_planned: bool,
    pub is_changed_by_journal: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryStatus {
    pub has_pending: bool,
    pub journal: Option<CommitJournal>,
    pub physical_files: Vec<PhysicalFileStatus>,
    pub unknown_files: Vec<String>,
    pub risks: Vec<RiskView>,
    pub can_accept: bool,
    pub can_rollback: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
}

fn recovery_confirmation_key() -> &'static ring::hmac::Key {
    static KEY: std::sync::OnceLock<ring::hmac::Key> = std::sync::OnceLock::new();
    KEY.get_or_init(|| ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secure_random_token().as_bytes()))
}

fn recovery_confirmation_payload(
    journal_bytes: &[u8], dev: u64, ino: u64, created_at: &str,
    inventory_hash: &str, actor_sub: Option<&str>, expires_at_ms: u64,
) -> Vec<u8> {
    // JSON framing distinguishes null actors from the literal string "none" and
    // prevents ambiguous concatenations. Every field has a bounded source.
    serde_json::to_vec(&("mod-recovery-v1", journal_bytes, dev, ino, created_at,
        inventory_hash, actor_sub, expires_at_ms)).expect("serializable recovery tuple")
}

pub fn verify_recovery_confirm_token(
    token: &str, journal_bytes: &[u8], dev: u64, ino: u64, created_at: &str,
    inventory_hash: &str, actor_sub: Option<&str>, expires_at_ms: u64,
) -> bool {
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) { return false; }
    let mut tag = [0u8; 32];
    for (index, byte) in tag.iter_mut().enumerate() {
        let Ok(value) = u8::from_str_radix(&token[index * 2..index * 2 + 2], 16) else { return false; };
        *byte = value;
    }
    let payload = recovery_confirmation_payload(journal_bytes, dev, ino, created_at, inventory_hash, actor_sub, expires_at_ms);
    ring::hmac::verify(recovery_confirmation_key(), &payload, &tag).is_ok()
}

pub fn compute_recovery_confirm_token(
    journal_bytes: &[u8],
    dev: u64,
    ino: u64,
    created_at: &str,
    inventory_hash: &str,
    actor_sub: Option<&str>,
    expires_at_ms: u64,
) -> String {
    let payload = recovery_confirmation_payload(journal_bytes, dev, ino, created_at, inventory_hash, actor_sub, expires_at_ms);
    let tag = ring::hmac::sign(recovery_confirmation_key(), &payload);
    tag.as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Debug, Clone, Deserialize)]
pub struct RecoveryConfirmRequest {
    pub action: String, // "accept" | "rollback"
    #[serde(default)]
    pub confirm_token: String,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecoveryConfirmResponse {
    pub action_taken: String,
    pub cleared_journal: bool,
    pub retained_files: Vec<String>,
    pub removed_files: Vec<String>,
}

// ---------------------------------------------------------------------------
// HTTP Requests & Responses
// ---------------------------------------------------------------------------

#[cfg(test)]
#[derive(Debug, Clone, Deserialize)]
pub struct PrepareRequest {
    pub provider: String,
    pub project_id: String,
    pub version_id: String,
    #[serde(default = "default_true")]
    pub include_dependencies: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SelectPlanRequest {
    pub include_dependencies: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CommitRequest {
    pub plan_id: String,
    pub confirmation_token: String,
    #[serde(default)]
    pub acknowledge_risks: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskListResponse {
    pub tasks: Vec<TaskSummary>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CancelResponse {
    pub id: String,
    pub cancelled: bool,
}

#[cfg(test)]
mod recovery_mac_tests {
    use super::*;

    #[test]
    fn recovery_mac_rejects_forgery_and_every_changed_binding() {
        let token = compute_recovery_confirm_token(b"journal", 1, 2, "generation", "inventory", Some("owner"), 600_001);
        assert!(verify_recovery_confirm_token(&token, b"journal", 1, 2, "generation", "inventory", Some("owner"), 600_001));
        assert!(!verify_recovery_confirm_token(&"0".repeat(64), b"journal", 1, 2, "generation", "inventory", Some("owner"), 600_001));
        assert!(!verify_recovery_confirm_token(&token, b"changed", 1, 2, "generation", "inventory", Some("owner"), 600_001));
        assert!(!verify_recovery_confirm_token(&token, b"journal", 9, 2, "generation", "inventory", Some("owner"), 600_001));
        assert!(!verify_recovery_confirm_token(&token, b"journal", 1, 9, "generation", "inventory", Some("owner"), 600_001));
        assert!(!verify_recovery_confirm_token(&token, b"journal", 1, 2, "recreated", "inventory", Some("owner"), 600_001));
        assert!(!verify_recovery_confirm_token(&token, b"journal", 1, 2, "generation", "changed", Some("owner"), 600_001));
        assert!(!verify_recovery_confirm_token(&token, b"journal", 1, 2, "generation", "inventory", Some("other"), 600_001));
        assert!(!verify_recovery_confirm_token(&token, b"journal", 1, 2, "generation", "inventory", Some("owner"), 600_002));
        let anonymous = compute_recovery_confirm_token(b"journal", 1, 2, "generation", "inventory", None, 600_001);
        assert!(!verify_recovery_confirm_token(&anonymous, b"journal", 1, 2, "generation", "inventory", Some("none"), 600_001));
        assert!(!verify_recovery_confirm_token("invalid", b"journal", 1, 2, "generation", "inventory", Some("owner"), 600_001));
    }
}
