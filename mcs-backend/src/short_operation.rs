//! Adapter bookkeeping only: the existing executor retains all mutation authority.
//! Call `begin` before side effects, inside the caller's disconnect-owned task;
//! finish only after the executor and its audit writes have drained.
use crate::application::{AppError, Application, Operation};
use crate::application::operation::Issue;
use serde_json::{json, Value};

pub(crate) struct ShortOperation(Operation, Vec<&'static str>, Option<tokio::sync::OwnedRwLockReadGuard<()>>);

#[derive(Clone, Debug)]
pub(crate) struct Outcome {
    code: &'static str,
    payload: Value,
    issues: Vec<Issue>,
}

impl Outcome {
    pub(crate) fn succeeded(payload: Value) -> Self {
        Self { code: "succeeded", payload, issues: Vec::new() }
    }

    /// Only status codes enter public history, never raw error text or request bodies.
    /// A server-side failure may follow a partial commit, so do not promise safe retry.
    pub(crate) fn http_error(status: u16) -> Self {
        let uncertain = status >= 500 || status == 202;
        let reason = match status {
            400 => "invalid_request", 403 => "path_read_only", 404 => "resource_not_found",
            408 => "transfer_timeout", 409 => "state_or_revision_conflict", 413 => "size_limit_exceeded",
            422 => "validation_failed", 428 => "revision_required", 429 => "capacity_exhausted",
            202 => "durability_unknown", 500..=599 => "verify_executor_state", _ => "request_rejected",
        };
        Self {
            code: if uncertain { "outcome_unknown" } else { "failed" },
            payload: json!({"http_status": status, "requires_reload": uncertain}),
            issues: vec![Issue { code: reason.into(), payload: json!({}) }],
        }
    }

    pub(crate) fn committed_unknown() -> Self {
        Self {
            code: "committed_unknown",
            payload: json!({"committed": true, "requires_reload": true, "durability_warning": true}),
            issues: vec![Issue { code: "durability_unknown".into(), payload: json!({}) }],
        }
    }

    pub(crate) fn failed(reason: &'static str, payload: Value) -> Self {
        Self { code: "failed", payload, issues: vec![Issue { code: reason.into(), payload: json!({}) }] }
    }
    pub(crate) fn summary(mut self, summary: Value) -> Self {
        self.payload["summary"] = summary;
        self
    }
    pub(crate) fn warning(mut self, code: &'static str) -> Self {
        self.issues.push(Issue { code: code.into(), payload: json!({}) });
        self
    }

    pub(crate) fn app_error(error: &AppError) -> Self {
        Self::http_error(match error {
            AppError::NotFound => 404,
            AppError::Invalid(_) => 400,
            AppError::Conflict(_) => 409,
            AppError::Preflight(_) => 422,
            AppError::Unavailable => 503,
        })
    }

}

impl ShortOperation {
    fn new(instance: &str, kind: &'static str) -> Self {
        let source = crate::operation_id("short");
        let mut operation = Operation::new(instance, "short", &source, kind, &crate::application::now());
        operation.phase = "executing".into();
        Self(operation, Vec::new(), None)
    }

    pub(crate) fn id(&self) -> &str { &self.0.id }
    pub(crate) async fn begin(app: &Application, instance: &str, kind: &'static str) -> Result<Self, AppError> {
        let mut operation = Self::new(instance, kind);
        operation.2 = Some(app.mutation_lease(instance)?);
        app.persist_operation(operation.0.clone()).await?;
        Ok(operation)
    }

    /// The caller must have successfully created this exact log exclusively.
    /// Never call this for a planned ID, an existing log, or failed creation.
    pub(crate) async fn claim_created_scan(&mut self, app: &Application, log: &str) -> Result<(), AppError> {
        self.0.logs.push(crate::application::operation::OperationLog { kind: "scan".into(), id: log.into(), owned: true });
        app.persist_operation(self.0.clone()).await
    }
    pub(crate) fn warning(&mut self, code: &'static str) {
        if !self.1.contains(&code) { self.1.push(code); }
    }
    /// No installed resources, backups, journals or shared caches become owned logs.
    /// If recording fails after a commit, preserve the executor's real response:
    /// reporting an ordinary write failure would invite unsafe duplicate mutations.
    /// The previously durable Running row remains available for reconciliation.
    pub(crate) async fn finish(self, app: &Application, outcome: Outcome) -> bool {
        self.finish_with_items(app, outcome, Vec::new()).await
    }

    pub(crate) async fn finish_with_items(mut self, app: &Application, outcome: Outcome, items: Vec<Value>) -> bool {
        self.0.finish(outcome.code, outcome.payload, &crate::application::now());
        let result = self.0.result.as_mut().expect("finished result");
        result.issues = outcome.issues;
        for code in self.1 { result.issues.push(Issue { code: code.into(), payload: json!({}) }); }
        result.item_results = items;
        if app.persist_operation(self.0.clone()).await.is_err() {
            tracing::error!(operation = %self.0.id, "Short operation terminal persistence failed; executor result preserved");
            return false;
        }
        true
    }

    /// Registration has no instance FK before commit. Never attach a failed new-ID
    /// request to an unrelated instance, nor roll back a successful registration
    /// merely because its history could not be persisted.
    pub(crate) async fn registered(app: &Application, instance: &str) -> bool {
        Self::new(instance, "instance_register").finish(app, Outcome::succeeded(json!({"registered": true}))).await
    }
}

/// Short operation whose underlying executor requires an exclusive lifecycle
/// lease (e.g. crash recovery or backup deletion). Holding the write lease here
/// avoids self-conflicting with the shared mutation read lease taken by
/// [`ShortOperation::begin`] while still excluding concurrent mutations and
/// lifecycle work through terminal persistence.
pub(crate) struct ExclusiveShortOperation {
    inner: ShortOperation,
    lease: tokio::sync::OwnedRwLockWriteGuard<()>,
}

impl ExclusiveShortOperation {
    pub(crate) async fn begin(app: &Application, instance: &str, kind: &'static str) -> Result<Self, AppError> {
        let lease = app.lifecycle_lease(instance)?;
        let inner = ShortOperation::new(instance, kind);
        app.persist_operation(inner.0.clone()).await?;
        Ok(Self { inner, lease })
    }

    pub(crate) fn lease(&self) -> &tokio::sync::OwnedRwLockWriteGuard<()> {
        &self.lease
    }

    pub(crate) async fn finish(self, app: &Application, outcome: Outcome) -> bool {
        let _lease = self.lease;
        self.inner.finish(app, outcome).await
    }
}

#[cfg(test)]
#[path = "short_operation/tests.rs"]
mod integration_tests;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_identity_is_distinct_and_never_claims_resource_ownership() {
        let first = ShortOperation::new("instance", "properties_update");
        let second = ShortOperation::new("instance", "properties_update");
        assert_ne!(first.0.id, second.0.id);
        assert!(first.0.logs.is_empty());
        assert_eq!(first.0.status, crate::application::OperationStatus::Running);
        assert!(!first.0.capabilities.delete);
        assert!(first.0.capabilities.cancel_url.is_none());
    }

    #[test]
    fn status_only_errors_do_not_copy_private_messages() {
        let outcome = Outcome::app_error(&AppError::Invalid("private request content".into()));
        assert_eq!(outcome.code, "failed");
        let payload = serde_json::to_string(&outcome.payload).unwrap();
        assert!(!payload.contains("private"));
        assert_eq!(outcome.payload["http_status"], 400);
        assert_eq!(Outcome::app_error(&AppError::Unavailable).code, "outcome_unknown");
    }

    #[test]
    fn committed_warning_is_not_an_uncommitted_failure() {
        let outcome = Outcome::committed_unknown().warning("audit_pending");
        assert_eq!(outcome.code, "committed_unknown");
        assert_eq!(outcome.payload["committed"], true);
        assert_eq!(outcome.payload["requires_reload"], true);
        assert_eq!(outcome.issues.len(), 2);
    }
}
