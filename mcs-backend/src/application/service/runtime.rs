use super::Application;
use crate::application::{now, AppError, InstanceEvent, RunRecord};
use crate::instance::InstanceError;
use serde_json::json;
use std::sync::Arc;

/// True when a manager completion error means no mc-bridge runtime is connected
/// (the instance is not running, or no bridge runtime was bound for it). Such a
/// request is unsupported, not a genuine failure, so the API layer surfaces it as
/// a distinct 409 instead of a generic 503.
fn bridge_completion_unavailable(error: &InstanceError) -> bool {
    matches!(
        error,
        InstanceError::LaunchFailed(message)
            if message == "Bridge unavailable" || message == "Bridge instance is not running"
    )
}

/// True when a console dispatch failure means the child is gone or its stdin is
/// unavailable (the instance is not running). Such a request is a state
/// conflict, not a genuine server error, so the API layer must answer 409 rather
/// than a misleading 503. The message prefix is defined by the manager's
/// [`crate::instance::CONSOLE_UNAVAILABLE`]; bridge failures keep their own
/// (genuine) `Unavailable` mapping.
fn console_dispatch_unavailable(error: &InstanceError) -> bool {
    matches!(
        error,
        InstanceError::LaunchFailed(message)
            if message.starts_with(crate::instance::CONSOLE_UNAVAILABLE)
    )
}

impl Application {
    pub async fn send_message(&self, id: &str, message: &str) -> Result<(), AppError> {
        self.manager
            .send_say(id, message)
            .await
            .map_err(|error| match error {
                InstanceError::ServerChatUnavailable => AppError::Conflict(error.to_string()),
                InstanceError::NotFound(_) => AppError::NotFound,
                error if console_dispatch_unavailable(&error) => AppError::Conflict(
                    "Instance is not running; console stdin is unavailable".into(),
                ),
                _ => AppError::Unavailable,
            })
    }

    pub(crate) async fn delete_message_run(&self, id: &str, run_id: &str) -> Result<(), AppError> {
        crate::messages::valid_id(run_id)
            .map_err(|_| AppError::Invalid("Invalid message run id".into()))?;
        // Keep start and instance deletion/re-registration excluded through unlink. Do not
        // detach filesystem work that could outlive this guard on request cancellation.
        let _guard = self.gate.lock().await;
        self.writable()?;
        let instance = self.store.get_instance(id).await?;
        if self
            .manager
            .message_capture(id)
            .await
            .is_some_and(|c| c.run_id == run_id)
        {
            return Err(AppError::Conflict(
                "Cannot delete the current message run".into(),
            ));
        }
        crate::messages::delete_run(&instance.metadata.instance_dir, run_id).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AppError::NotFound
            } else {
                AppError::Unavailable
            }
        })
    }

    pub async fn message_capture(
        &self,
        id: &str,
    ) -> Option<Arc<crate::messages::MessageCapture>> {
        self.manager.message_capture(id).await
    }

    pub async fn message_status(&self, id: &str) -> Result<serde_json::Value, AppError> {
        self.manager
            .message_status(id)
            .await
            .map_err(|error| match error {
                InstanceError::NotFound(_) => AppError::NotFound,
                _ => AppError::Unavailable,
            })
    }

    /// Read-only bridge telemetry for the instance metrics view.
    ///
    /// A thin passthrough: no lifecycle gate and no mutation, exactly like
    /// [`Self::check_for_update`]. `NotFound` means the manager does not know the
    /// instance; every other manager failure is `Unavailable`, never a client
    /// error. `Ok(None)` means the mc-bridge is not connected (or not installed)
    /// and is *not* an error. The raw snapshot is returned unchanged; the API
    /// layer projects the bounded, untyped JSON defensively and never invents a
    /// missing value.
    pub async fn bridge_telemetry(
        &self,
        id: &str,
    ) -> Result<Option<crate::bridge::TelemetrySnapshot>, AppError> {
        match self.manager.bridge_telemetry(id).await {
            Ok(snapshot) => Ok(snapshot),
            Err(InstanceError::NotFound(_)) => Err(AppError::NotFound),
            Err(error) => {
                tracing::error!(%error, "Bridge telemetry read failed");
                Err(AppError::Unavailable)
            }
        }
    }

    /// Ordinary console input goes to the current child. Route the literal
    /// vanilla stop command through owned lifecycle admission; acknowledging an
    /// input line alone would release its lease before the child had exited.
    pub async fn send_console_command(
        self: &Arc<Self>,
        id: &str,
        command: &str,
    ) -> Result<(), AppError> {
        if crate::instance::manager::is_console_stop(command) {
            return self
                .submit_lifecycle_action(id, "stop", 0, "console", false)
                .await
                .map(|_| ());
        }
        match self.manager.send_command(id, command).await {
            Ok(()) => Ok(()),
            Err(InstanceError::NotFound(_)) => Err(AppError::NotFound),
            Err(InstanceError::LifecycleBusy) => Err(InstanceError::LifecycleBusy.into()),
            Err(error) if console_dispatch_unavailable(&error) => Err(AppError::Conflict(
                "Instance is not running; console stdin is unavailable".into(),
            )),
            Err(error) => {
                tracing::error!(%error, "Console command dispatch failed");
                Err(AppError::Unavailable)
            }
        }
    }

    /// Structured response only: unlike console input, never fall back to stdin.
    pub(crate) async fn run_bridge_command(
        &self,
        id: &str,
        command: &str,
    ) -> Result<crate::bridge::CommandResult, AppError> {
        self.writable()?;
        self.manager
            .bridge_command(id, command)
            .await
            .map_err(|error| match error {
                InstanceError::NotFound(_) => AppError::NotFound,
                error if bridge_completion_unavailable(&error) => {
                    AppError::Conflict("Bridge unavailable".into())
                }
                error => {
                    tracing::warn!(%error, "Bridge command dispatch failed");
                    AppError::Unavailable
                }
            })
    }

    /// Tab-complete a console buffer through the connected mc-bridge runtime.
    ///
    /// A thin passthrough like [`Self::send_console_command`]: no lifecycle gate
    /// and no persisted-state mutation. `NotFound` means the manager does not
    /// know the instance. When no bridge runtime is connected (the instance is
    /// not running, or the bridge is not bound), the error is surfaced as
    /// `Conflict` so the API layer can answer with a clear "completion
    /// unsupported" 409 rather than a 200 empty list or a misleading 503. Every
    /// other manager failure is a genuine `Unavailable`.
    pub async fn complete_console_command(
        &self,
        id: &str,
        buffer: &str,
        cursor: usize,
    ) -> Result<crate::bridge::CompletionResult, AppError> {
        match self.manager.complete_command(id, buffer, cursor).await {
            Ok(result) => Ok(result),
            Err(InstanceError::NotFound(_)) => Err(AppError::NotFound),
            Err(error) if bridge_completion_unavailable(&error) => Err(AppError::Conflict(
                "Tab completion requires a connected mc-bridge runtime".into(),
            )),
            Err(error) => {
                tracing::error!(%error, "Console completion failed");
                Err(AppError::Unavailable)
            }
        }
    }

    pub(crate) async fn active_run_log_id(&self, id: &str) -> Option<String> {
        self.manager.active_run_log_id(id).await
    }

    pub(crate) async fn delete_run_log(&self, id: &str, log_id: &str) -> Result<(), AppError> {
        if !crate::instance::valid_run_log_id(log_id) {
            return Err(AppError::Invalid("Invalid run log id".into()));
        }
        // Keep start/delete/re-registration excluded until unlink completes,
        // including on request cancellation. Do not detach this operation.
        let _guard = self.gate.lock().await;
        self.writable()?;
        let instance = self.store.get_instance(id).await?;
        if self.active_run_log_id(id).await.as_deref() == Some(log_id) {
            return Err(AppError::Conflict(
                "Cannot delete the active run log".into(),
            ));
        }
        crate::api_logs::unlink_run_log(&instance.metadata.instance_dir, log_id).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                AppError::NotFound
            } else {
                tracing::warn!(%error, "Run log deletion failed");
                AppError::Unavailable
            }
        })
    }

    pub async fn runs(&self, id: &str) -> Result<Vec<RunRecord>, AppError> {
        let _guard = self.gate.lock().await;
        self.reconcile().await?;
        self.store.get_instance(id).await?;
        Ok(self.store.list_runs(id, 100).await?)
    }

    /// Newest-first durable lifecycle timeline for one instance. An unknown
    /// instance is `NotFound`; `limit` is clamped by the store.
    pub async fn events(&self, id: &str, limit: u32) -> Result<Vec<InstanceEvent>, AppError> {
        let _guard = self.gate.lock().await;
        self.reconcile().await?;
        self.store.get_instance(id).await?;
        Ok(self.store.list_events(id, limit).await?)
    }

    /// Best-effort lifecycle timeline append. A recording failure is logged and
    /// never propagated: the underlying lifecycle operation must still succeed.
    pub(super) async fn record_event(
        &self,
        instance_id: &str,
        kind: &str,
        message: impl Into<String>,
        log_id: Option<String>,
        details: serde_json::Value,
    ) {
        let message = message.into();
        let mut log_id = log_id;
        let mut details = details;
        if log_id.is_none()
            && matches!(kind, "bridge_install" | "bridge_replace" | "bridge_uninstall")
        {
            let id = crate::operation_id("bridge");
            let audit = async {
                self.begin_scan_log(instance_id, &id, "Bridge 操作记录\n")
                    .await?;
                self.finish_scan_log(instance_id, &id, &[message.clone(), "操作完成".into()])
                    .await
            }
            .await;
            match audit {
                Ok(()) => {
                    log_id = Some(id);
                    details["log_kind"] = json!("scan");
                }
                Err(error) => {
                    tracing::warn!(%error, %instance_id, "Bridge operation log could not be persisted")
                }
            }
        }
        let event = InstanceEvent {
            id: 0,
            instance_id: instance_id.to_owned(),
            kind: kind.to_owned(),
            created_at: now(),
            log_id,
            message,
            details,
        };
        if let Err(error) = self.store.append_event(event).await {
            tracing::warn!(%error, instance = instance_id, kind, "Failed to record instance event; lifecycle operation preserved");
        }
    }

    /// Current run-log id used to link a timeline event to its process log.
    ///
    /// A live run reports its current log; once the child has exited (a crash is
    /// only detected after exit) the manager no longer calls it "current", so
    /// fall back to the newest retained run log, which is the run that ended.
    pub(super) async fn current_log_id(&self, id: &str) -> Option<String> {
        if let Some(info) = self.manager.current_run_log(id).await {
            return Some(info.id);
        }
        self.manager
            .list_run_logs(id)
            .await
            .ok()
            .and_then(|logs| logs.into_iter().next())
            .map(|info| info.id)
    }
}
