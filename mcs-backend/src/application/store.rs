//! Repository boundary. Implementations must not block an async executor.
use super::model::{InstanceEvent, RunRecord, StoredInstance};
use async_trait::async_trait;

/// Hard ceiling on a requested event page so one read cannot be unbounded.
pub const MAX_EVENT_LIMIT: u32 = 500;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("not found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("storage unavailable: {0}")]
    Unavailable(String),
}

/// Durable portion of the workspace view, read in one transaction.
pub struct WorkspaceRows {
    pub instances: Vec<StoredInstance>,
    pub selected_instance_id: Option<String>,
    pub global_activity: super::ActivitySummary,
    pub instance_activity: super::ActivitySummary,
    pub recent_operations: Vec<super::Operation>,
    pub lifecycle_operation: Option<super::Operation>,
}

#[async_trait]
pub trait ApplicationStore: Send + Sync {
    async fn mod_status_instance(&self, id: &str, _actor: &str) -> Result<(StoredInstance, u64), StoreError> {
        Ok((self.get_instance(id).await?, self.workspace_revision()))
    }
    fn workspace_revision(&self) -> u64 { 0 }
    async fn workspace_rows(&self, _actor: String, _requested: Option<String>) -> Result<WorkspaceRows, StoreError> {
        Err(StoreError::Unavailable("workspace reads unsupported".into()))
    }
    async fn backup_settings(&self, _id: &str) -> Result<super::BackupSettings, StoreError> {
        Err(StoreError::Unavailable("backup settings unsupported".into()))
    }
    async fn set_backup_settings(&self, _id: &str, _settings: super::BackupSettings, _now: i64) -> Result<(), StoreError> {
        Err(StoreError::Unavailable("backup settings unsupported".into()))
    }
    /// Atomically advance the oldest overdue deadline, never more than one per tick.
    async fn claim_backups(&self, _now: i64) -> Result<Vec<String>, StoreError> {
        Err(StoreError::Unavailable("backup scheduler unsupported".into()))
    }
    /// Short retry for a failed admission; ignored if the user edited the schedule meanwhile.
    async fn retry_backup_claim(&self, _id: &str, _claim: i64) -> Result<(), StoreError> {
        Err(StoreError::Unavailable("backup scheduler unsupported".into()))
    }
    async fn restart_settings(&self, _id: &str) -> Result<super::RestartSettings, StoreError> {
        Err(StoreError::Unavailable("restart settings unsupported".into()))
    }
    async fn set_restart_settings(&self, _id: &str, _settings: super::RestartSettings, _minute: i64) -> Result<(), StoreError> {
        Err(StoreError::Unavailable("restart settings unsupported".into()))
    }
    /// Atomically consume this minute's attempts before dispatch (at most once).
    async fn claim_restarts(&self, _minute: i64) -> Result<Vec<(String, u64)>, StoreError> {
        Err(StoreError::Unavailable("restart settings unsupported".into()))
    }
    async fn save_operation(&self, _operation: super::Operation) -> Result<(), StoreError> {
        Err(StoreError::Unavailable("operation storage unsupported".into()))
    }
    async fn operation_detail(&self, _instance: &str, _id: &str) -> Result<super::OperationDetail, StoreError> {
        Err(StoreError::Unavailable("operation storage unsupported".into()))
    }
    async fn list_operations(&self, _query: super::OperationQuery) -> Result<super::OperationPage, StoreError> {
        Err(StoreError::Unavailable("operation storage unsupported".into()))
    }
    async fn activity_summary(&self) -> Result<super::ActivitySummary, StoreError> {
        Err(StoreError::Unavailable("operation storage unsupported".into()))
    }
    async fn scoped_activity_summary(&self, _query: super::operation::ActivityQuery) -> Result<super::ActivitySummary, StoreError> {
        Err(StoreError::Unavailable("scoped operation storage unsupported".into()))
    }
    async fn prepare_operation_delete(&self, _instance: &str, _id: &str) -> Result<super::Operation, StoreError> {
        Err(StoreError::Unavailable("operation storage unsupported".into()))
    }
    async fn complete_operation_delete(&self, _instance: &str, _id: &str, _success: bool) -> Result<usize, StoreError> {
        Err(StoreError::Unavailable("operation storage unsupported".into()))
    }
    /// Remove only old timeline rows with no surviving operation/log reference.
    async fn clear_legacy_events(&self, _instance: &str, _through: i64, _live_log: Option<String>) -> Result<usize, StoreError> {
        Err(StoreError::Unavailable("event history cleanup unsupported".into()))
    }
    /// Called only after the application's exclusive supervisor lock is held.
    async fn recover_operations(&self) -> Result<(), StoreError> { Ok(()) }
    async fn list_instances(&self) -> Result<Vec<StoredInstance>, StoreError>;
    async fn get_instance(&self, id: &str) -> Result<StoredInstance, StoreError>;
    /// Insert only; an existing ID or canonical directory must never be replaced.
    async fn insert_instance(&self, instance: StoredInstance) -> Result<(), StoreError>;
    /// Update only; a missing ID is an explicit NotFound error.
    async fn save_instance(&self, instance: StoredInstance) -> Result<(), StoreError>;
    /// Atomically update an existing instance and insert a new run (never replace).
    async fn begin_run(&self, instance: &StoredInstance, run: &RunRecord)
        -> Result<(), StoreError>;
    /// Atomically update an existing instance and upsert its run.
    async fn save_state(
        &self,
        instance: &StoredInstance,
        run: &RunRecord,
    ) -> Result<(), StoreError>;
    async fn save_run(&self, run: RunRecord) -> Result<(), StoreError>;
    /// Delete an instance together with every run and event that belongs to it,
    /// in one transaction. Returns `Ok(false)` when the ID is unknown so a
    /// repeated delete cannot fabricate success.
    ///
    /// A default is provided so stores that predate deletion (e.g. test
    /// fault-injection stores) keep compiling; it reports the capability as
    /// unavailable and callers must treat deletion as failed.
    async fn delete_instance(&self, _id: &str) -> Result<bool, StoreError> {
        Err(StoreError::Unavailable(
            "instance deletion is not supported by this store".into(),
        ))
    }
    /// Newest started_at first, with ID as a deterministic tie breaker.
    async fn list_runs(
        &self,
        instance_id: &str,
        limit: usize,
    ) -> Result<Vec<RunRecord>, StoreError>;
    /// Append one lifecycle event, returning it with the assigned `id`.
    ///
    /// A default is provided so stores that predate the timeline (e.g. test
    /// fault-injection stores) keep compiling; it reports the capability as
    /// unavailable, and callers treat event recording as best-effort.
    async fn append_event(&self, _event: InstanceEvent) -> Result<InstanceEvent, StoreError> {
        Err(StoreError::Unavailable(
            "event storage is not supported by this store".into(),
        ))
    }
    /// Newest event first (descending `id`); `limit` is clamped to
    /// `1..=MAX_EVENT_LIMIT`.
    async fn list_events(
        &self,
        _instance_id: &str,
        _limit: u32,
    ) -> Result<Vec<InstanceEvent>, StoreError> {
        Err(StoreError::Unavailable(
            "event storage is not supported by this store".into(),
        ))
    }
}
