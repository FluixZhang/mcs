//! The lease belongs to the operation, not the HTTP request. Timers never hold
//! the global gate. Neither interrupted countdowns nor PIDs are ever adopted.
use super::*;
use tokio::sync::{oneshot, OwnedRwLockReadGuard, OwnedRwLockWriteGuard};
use tokio::time::Instant;

impl Application {
    pub(crate) fn mutation_lease(&self, id: &str) -> Result<OwnedRwLockReadGuard<()>, AppError> {
        Ok(self.manager.mutation_lease(id)?)
    }

    pub(crate) fn lifecycle_lease(&self, id: &str) -> Result<OwnedRwLockWriteGuard<()>, AppError> {
        Ok(self.manager.lifecycle_lease(id)?)
    }

    pub async fn submit_lifecycle_action(
        self: &Arc<Self>,
        id: &str,
        action: &str,
        delay_seconds: u64,
        actor: &str,
        scheduled: bool,
    ) -> Result<String, AppError> {
        let restart = match action {
            "restart" => true,
            "stop" => false,
            _ => return Err(AppError::Invalid("Unknown lifecycle action".into())),
        };
        if delay_seconds != 0 && !LIFECYCLE_DELAYS.contains(&delay_seconds) {
            return Err(AppError::Invalid("Unsupported countdown duration".into()));
        }
        self.writable()?;
        let lease = self.manager.lifecycle_lease(id)?;
        let guard = if scheduled {
            self.gate
                .try_lock()
                .map_err(|_| AppError::from(InstanceError::LifecycleBusy))?
        } else {
            self.gate.lock().await
        };
        self.writable()?;
        self.reconcile().await?;
        let instance = self.store.get_instance(id).await?;
        let run = self
            .active
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(not_running)?;
        if instance.recovery_required
            || instance.metadata.state != InstanceState::Running
            || run.pid.is_none()
            || instance.metadata.pid != run.pid
        {
            return Err(not_running());
        }
        let activity = self
            .store
            .scoped_activity_summary(operation::ActivityQuery {
                instance_id: Some(id.into()),
                ..Default::default()
            })
            .await?;
        if activity.running != 0
            || activity.blocked != 0
            || activity.cleanup_pending != 0
            || self
                .mod_operations
                .get()
                .is_some_and(|ops| ops.tasks.busy(id) || ops.additions.busy(id))
        {
            return Err(InstanceError::LifecycleBusy.into());
        }
        if restart {
            let _admission = self.mod_launch_lease(&instance).await?;
            self.check_mod_additions_before_start(&instance).await?;
        }
        let mut op = Operation::new(
            id,
            "lifecycle",
            &crate::operation_id("action"),
            if restart {
                "lifecycle_restart"
            } else {
                "lifecycle_stop"
            },
            &now(),
        );
        op.context = json!({"action":action,"actor":actor,"trigger":if scheduled {"daily"} else {"manual"},"scheduled":scheduled,"delay_seconds":delay_seconds,"run_id":run.id});
        op.phase = if delay_seconds == 0 {
            "stopping"
        } else {
            "countdown"
        }
        .into();
        let actor = actor.to_owned();
        let app = self.clone();
        let (admitted, receipt) = oneshot::channel();
        let worker = tokio::spawn(async move {
            // Disconnect during the SQLite commit must not orphan a Running row.
            let _lease = lease;
            if let Err(error) = app.persist_operation(op.clone()).await {
                let _ = admitted.send(Err(error));
                return;
            }
            let _ = admitted.send(Ok(op.id.clone()));
            let outcome = app
                .execute_action(&mut op, &run, restart, delay_seconds, &actor)
                .await;
            let (code, payload) = match outcome {
                Ok(()) => ("succeeded", json!({})),
                Err(_) if app.is_closing() => {
                    ("interrupted", json!({"reason":"supervisor_shutdown"}))
                }
                Err(e) => {
                    tracing::warn!(error=%e, operation=%op.id,"Lifecycle action failed");
                    ("failed", json!({"phase":op.phase}))
                }
            };
            op.finish(code, payload, &now());
            if let Err(error) = app.persist_operation(op).await {
                tracing::error!(%error,"Failed to record terminal lifecycle outcome");
            }
        });
        {
            let mut workers = self.lifecycle_workers.lock().unwrap();
            workers.retain(|worker| !worker.is_finished());
            workers.push(worker);
        }
        drop(guard);
        receipt.await.map_err(|_| AppError::Unavailable)?
    }

    async fn require_live_run(&self, run: &RunRecord) -> Result<(), AppError> {
        self.writable()?;
        let active = self
            .active
            .lock()
            .await
            .get(&run.instance_id)
            .is_some_and(|r| r.id == run.id);
        let meta = self
            .manager
            .get_instance(&run.instance_id)
            .await
            .ok_or(AppError::NotFound)?;
        if !active || meta.state != InstanceState::Running || meta.pid != run.pid {
            return Err(not_running());
        }
        Ok(())
    }

    async fn execute_action(
        &self,
        op: &mut Operation,
        run: &RunRecord,
        restart: bool,
        delay: u64,
        actor: &str,
    ) -> Result<(), AppError> {
        let id = &run.instance_id;
        let mut shutdown = self.shutdown_signal.subscribe();
        let end = Instant::now() + Duration::from_secs(delay);
        let verb = if restart { "重启" } else { "关闭" };
        for remaining in LIFECYCLE_DELAYS
            .iter()
            .rev()
            .copied()
            .filter(|t| *t <= delay)
            .chain(std::iter::once(0))
        {
            let at = end - Duration::from_secs(remaining);
            loop {
                self.require_live_run(run).await?;
                if Instant::now() >= at {
                    break;
                }
                tokio::select! {
                    _ = shutdown.changed() => return Err(AppError::Unavailable),
                    _ = tokio::time::sleep_until(at.min(Instant::now() + Duration::from_secs(1))) => (),
                }
            }
            if let Some(message) = announcement(
                remaining,
                Instant::now().saturating_duration_since(at),
                verb,
            ) {
                let cmd = format!("say {message}");
                tokio::time::timeout(
                    Duration::from_secs(3),
                    self.manager.dispatch_command(id, &cmd, true),
                )
                .await
                .map_err(|_| AppError::Unavailable)??;
                self.store.append_event(InstanceEvent {
                    id: 0,
                    instance_id: id.clone(),
                    kind: "lifecycle_announcement".into(),
                    created_at: now(),
                    log_id: None,
                    message,
                    details: json!({"remaining_seconds": remaining, "unified_operation_id": op.id}),
                }).await?;
            }
        }
        let _guard = self.gate.lock().await;
        self.require_live_run(run).await?;
        self.action_phase(op, "stopping").await?;
        let stopped = self.stop_locked(id).await?;
        let exit = self.manager.last_exit(id).await;
        if stopped.metadata.state != InstanceState::Stopped
            || !exit.is_some_and(|e| Some(e.pid) == run.pid && e.graceful_stop)
        {
            return Err(AppError::Conflict(
                "Original run did not stop gracefully".into(),
            ));
        }
        if restart {
            self.writable()?;
            self.action_phase(op, "starting").await?;
            let started = self.start_locked(id, actor).await?;
            if started.metadata.state != InstanceState::Running {
                return Err(AppError::Conflict(
                    "Restart did not launch a running process".into(),
                ));
            }
            let active = self.active.lock().await;
            op.context["new_run_id"] = json!(&active.get(id).ok_or(AppError::Unavailable)?.id);
        }
        Ok(())
    }

    async fn action_phase(&self, op: &mut Operation, phase: &str) -> Result<(), AppError> {
        op.phase = phase.into();
        op.updated_at = now();
        self.persist_operation(op.clone()).await
    }
}

/// Only report a threshold in its own second. Replaying missed notices after
/// an executor stall would tell players the wrong time.
fn announcement(remaining: u64, late: Duration, verb: &str) -> Option<String> {
    if remaining == 0 || late >= Duration::from_secs(1) {
        return None;
    }
    let time = if remaining % 60 == 0 {
        format!("{} 分钟", remaining / 60)
    } else {
        format!("{remaining} 秒")
    };
    Some(format!("服务器将在 {time}后{verb}"))
}

fn not_running() -> AppError {
    AppError::Conflict("No longer the original running instance".into())
}

#[cfg(test)]
#[path = "lifecycle_actions_tests.rs"]
mod tests;
