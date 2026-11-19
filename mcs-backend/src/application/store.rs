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

#[async_trait]
pub trait ApplicationStore: Send + Sync {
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
    async fn complete_operation_delete(&self, _instance: &str, _id: &str, _success: bool) -> Result<(), StoreError> {
        Err(StoreError::Unavailable("operation storage unsupported".into()))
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
