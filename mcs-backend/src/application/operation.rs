//! Unified, persisted user operations. Executors remain the only mutation authority.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationStatus { Running, Blocked, Finished }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Issue { pub code: String, pub payload: Value }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationResult {
    pub code: String,
    pub payload: Value,
    pub item_results: Vec<Value>,
    pub issues: Vec<Issue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress { pub completed: u64, pub total: Option<u64>, pub unit: String }

/// Log IDs are references, never arbitrary filesystem paths. Ownership is explicit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationLog { pub kind: String, pub id: String, pub owned: bool }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationAction {
    pub method: String, pub url: String, pub body_schema: Value, pub identity: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub delete: bool,
    /// None unless a live executor supports the action. No new cancellation engine.
    pub cancel_url: Option<String>,
    pub resolve_url: Option<String>,
    #[serde(default)]
    pub cancel_action: Option<OperationAction>,
    #[serde(default)]
    pub resolve_action: Option<OperationAction>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cleanup { #[default] Retained, Pending, Failed }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Operation {
    pub id: String,
    /// Stable insertion cursor, assigned by storage; not a timestamp.
    pub sequence: i64,
    pub instance_id: String,
    pub kind: String,
    pub source_id: String,
    /// Internal visibility binding, persisted separately; never accepted from HTTP.
    #[serde(skip)]
    pub owner_sub: Option<String>,
    #[serde(default)]
    pub context: Value,
    pub status: OperationStatus,
    pub phase: String,
    pub started_at: String,
    pub updated_at: String,
    pub finished_at: Option<String>,
    pub progress: Option<Progress>,
    pub result: Option<OperationResult>,
    pub blockers: Vec<Issue>,
    pub capabilities: Capabilities,
    pub logs: Vec<OperationLog>,
    pub cleanup: Cleanup,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct OperationQuery {
    pub instance_id: Option<String>,
    pub status: Option<OperationStatus>,
    pub before: Option<i64>,
    pub limit: Option<u32>,
    #[serde(skip)]
    pub actor_sub: Option<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct ClearHistoryResult {
    pub cleared_operations: usize,
    pub cleared_events: usize,
    pub skipped_operations: usize,
}

fn exclude_run_default() -> bool { true }
#[derive(Debug, Clone, Deserialize)]
pub struct ActivityQuery {
    pub instance_id: Option<String>,
    #[serde(default="exclude_run_default")]
    pub exclude_run: bool,
    #[serde(skip)]
    pub actor_sub: Option<String>,
}
impl Default for ActivityQuery {
    fn default() -> Self { Self { instance_id:None, exclude_run:true, actor_sub:None } }
}

#[derive(Debug, Clone, Serialize)]
pub struct OperationPage { pub items: Vec<Operation>, pub next_before: Option<i64> }

#[derive(Debug, Clone, Default, Serialize)]
pub struct ActivitySummary { pub running: u64, pub blocked: u64, pub cleanup_pending: u64 }

#[derive(Debug, Clone, Serialize)]
pub struct OperationDetail {
    pub operation: Operation,
    pub events: Vec<super::InstanceEvent>,
    pub events_truncated: bool,
}

impl Operation {
    /// Only a reliable executor identity may be used. Never infer a batch by time/name.
    pub fn new(instance: &str, namespace: &str, source_id: &str, kind: &str, started: &str) -> Self {
        let bytes = serde_json::to_vec(&(instance, namespace, source_id)).expect("string tuple");
        let id = format!("op-{:x}", Sha256::digest(bytes));
        Self { id, sequence: 0, instance_id: instance.into(), kind: kind.into(), source_id: source_id.into(),
            owner_sub:None, context:json!({}),
            status: OperationStatus::Running, phase: "queued".into(), started_at: started.into(), updated_at: started.into(),
            finished_at: None, progress: None, result: None, blockers: Vec::new(), capabilities: Capabilities::default(),
            logs: Vec::new(), cleanup: Cleanup::Retained }
    }

    pub fn finish(&mut self, code: &str, payload: Value, ended: &str) {
        self.status = OperationStatus::Finished;
        self.phase = "finished".into();
        self.updated_at = ended.into();
        self.finished_at = Some(ended.into());
        self.result = Some(OperationResult { code: code.into(), payload, item_results: Vec::new(), issues: Vec::new() });
        self.blockers.clear();
        self.capabilities = Capabilities { delete: true, ..Default::default() };
    }

    pub(crate) fn from_run(run: &super::RunRecord) -> Self {
        let mut op = Self::new(&run.instance_id, "run", &run.id, "run", &run.started_at);
        op.phase = run.outcome.clone();
        // The manager's process-log ID is NOT the RunRecord ID. It is attached
        // only by an explicitly linked event, never guessed from timestamps.
        if let Some(ended) = &run.ended_at {
            op.finish(&run.outcome, json!({"exit_code":run.exit_code}), ended);
        }
        op
    }

    pub(crate) fn validate(&self) -> Result<(), super::StoreError> {
        let invalid = self.id.len() != 67 || !self.id.starts_with("op-")
            || !self.id[3..].bytes().all(|b| b.is_ascii_hexdigit())
            || self.instance_id.is_empty() || self.kind.is_empty() || self.kind.starts_with("delete_instance")
            || self.phase.is_empty() || self.source_id.is_empty()
            || (self.status == OperationStatus::Finished) != (self.finished_at.is_some() && self.result.is_some())
            || (self.status != OperationStatus::Finished && (self.finished_at.is_some() || self.result.is_some()))
            || (self.status == OperationStatus::Blocked && self.blockers.is_empty())
            || (self.status != OperationStatus::Finished && self.capabilities.delete)
            || self.progress.as_ref().is_some_and(|p| p.total.is_some_and(|t| p.completed > t));
        if invalid { return Err(super::StoreError::Conflict("invalid operation contract".into())); }
        if serde_json::to_vec(self).map_err(|_| super::StoreError::Unavailable("operation serialization".into()))?.len() > 256 * 1024 {
            return Err(super::StoreError::Conflict("operation exceeds size limit".into()));
        }
        Ok(())
    }
}
