//! Public v2 contract. Internal URLs and lease ownership never serialize here.
use serde::{Deserialize, Serialize};
use crate::api_mods::additions::types::Plan;

macro_rules! wire_enum {
    ($name:ident { $($variant:ident),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($variant),+ }
    };
}
wire_enum!(Platform { Modrinth, Curseforge });
impl Platform {
    pub fn catalog(self) -> crate::catalog::Provider {
        match self { Self::Modrinth => crate::catalog::Provider::Mr, Self::Curseforge => crate::catalog::Provider::Cf }
    }
    pub fn name(self) -> &'static str { match self { Self::Modrinth => "modrinth", Self::Curseforge => "curseforge" } }
}
wire_enum!(BatchPhase { ResolvingMetadata, SelectionReady, Acquiring, AwaitingFiles, Inspecting,
    FinalReview, Submitted, Completed, Failed, Cancelled, Expired, Stale, Unavailable, RecoveryRequired });
wire_enum!(RequestStatus { Accepted, Succeeded, Failed, Cancelled, Unavailable });
wire_enum!(InstallIntent { WorldSquaremap });
wire_enum!(Role { Root, Required, Optional });
wire_enum!(MetadataState { Resolved, Unresolved, Failed });
wire_enum!(InstalledState { VerifiedCachedMatch, NotMatched, Unknown });
wire_enum!(AcquisitionMethod { OfficialDownload, UploadExact, ModrinthExact });
wire_enum!(FileState { Pending, Acquiring, AwaitingFile, Verified, Invalid });
wire_enum!(AcquiredVia { OfficialDownload, ManualUpload, ModrinthExact });
wire_enum!(Severity { Info, Warning, Blocker });
wire_enum!(Scope { Selection, Acquisition, Commit });
wire_enum!(CheckKind { Minecraft, Java, Loader });
wire_enum!(CheckState { MetadataOnly, Unknown, Compatible, Incompatible });

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateBatchRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_intent: Option<InstallIntent>,
    pub provider: Platform, pub project_id: String, pub version_id: String, pub client_request_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectBatchRequest {
    pub expected_revision: u64, pub optional_ids: Vec<String>, pub client_request_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AcquireBatchRequest {
    Start { expected_revision: u64, selection_token: String, client_request_id: String },
    Retry { expected_revision: u64, file_ids: Vec<String>, client_request_id: String },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileActionRequest {
    pub expected_revision: u64, pub file_ids: Vec<String>, pub client_request_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelBatchRequest { pub client_request_id: String }
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hashes { pub sha1: Option<String>, pub sha512: Option<String> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformIdentity { pub provider: Platform, pub project_id: String, pub version_id: String }
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestView {
    pub client_request_id: String, pub batch_id: String, pub task_id: String,
    pub status: RequestStatus, pub error_code: Option<String>, pub message: Option<String>,
    pub matched_file_ids: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationResponse { pub request: RequestView, pub batch: Option<BatchView> }
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectionItem {
    pub item_id: String, pub identity: Option<PlatformIdentity>, pub project_id: Option<String>,
    pub declared_version_id: Option<String>, pub name: Option<String>, pub role: Role,
    pub selected: bool, pub user_selected: bool, pub locked: bool, pub locked_by: Vec<String>,
    pub metadata_state: MetadataState, pub installed_state: InstalledState,
    pub satisfied_by: Option<String>, pub needs_acquisition: Option<bool>, pub file_id: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcquisitionFile {
    pub file_id: String, pub item_ids: Vec<String>, pub identity: PlatformIdentity,
    pub filename: String, pub expected_size: Option<u64>, pub expected_hashes: Hashes,
    pub state: FileState, pub reason_code: Option<String>, pub message: Option<String>,
    pub allowed_methods: Vec<AcquisitionMethod>, pub official_project_url: Option<String>,
    pub official_file_url: Option<String>, pub observed_hashes: Option<Hashes>,
    pub acquired_via: Option<AcquiredVia>, pub acquired_identity: Option<PlatformIdentity>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueView {
    pub code: String, pub message: String, pub severity: Severity, pub scope: Scope,
    pub item_ids: Vec<String>, pub requires_acknowledgement: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckView { pub kind: CheckKind, pub state: CheckState, pub message: String }
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Progress {
    pub completed: usize,
    pub total: usize,
    pub current_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_file_received_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_file_total_bytes: Option<u64>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Capabilities {
    pub can_select: bool, pub can_acquire: bool, pub can_retry: bool, pub can_upload: bool,
    pub can_sync_modrinth: bool, pub can_commit: bool, pub can_cancel: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_intent: Option<InstallIntent>,
    pub batch_id: String, pub instance_id: String, pub revision: u64, pub phase: BatchPhase,
    pub created_at_ms: u64, pub expires_at_ms: u64, pub current_task_id: Option<String>,
    pub cancel_requested: bool, pub selection_complete: bool, pub selection_token: Option<String>,
    pub items: Vec<SelectionItem>, pub files: Vec<AcquisitionFile>, pub environment_checks: Vec<CheckView>,
    pub issues: Vec<IssueView>, pub progress: Progress, pub capabilities: Capabilities,
    pub plan: Option<Plan>, pub execution_task_id: Option<String>, pub changed_files: Vec<String>,
    pub refresh_error: Option<String>,
}

pub(super) fn valid_request_id(id: &str) -> bool {
    (16..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
