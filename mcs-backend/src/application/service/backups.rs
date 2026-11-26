//! HTTP and interval submissions share fail-fast lifecycle admission. A worker,
//! never the request/connection, owns the lease until save-on and audit drain.
use super::*;
use crate::application::operation::{ActivityQuery, OperationLog, Progress};
use serde_json::Value;
use tokio::sync::oneshot;

fn backup_size(bytes: u64) -> String {
    if (1..11).contains(&bytes) { return "<0.01 KB".into(); }
    let mut size = bytes as f64 / 1024.0;
    let mut unit = "KB";
    for next in ["MB", "GB", "TB"] {
        if size < 1024.0 { break; }
        size /= 1024.0;
        unit = next;
    }
    let value = format!("{size:.2}");
    format!("{} {unit}", value.trim_end_matches('0').trim_end_matches('.'))
}

fn backup_notice(summary: &Value) -> String {
    let size = |field: &str| summary[field].as_u64().map(backup_size).unwrap_or_else(|| "—".into());
    format!("备份完成：{}（{}），共 {} 份，占用 {}", summary["name"].as_str().unwrap_or("—"), size("size_bytes"), summary["count"], size("total_bytes"))
}
#[derive(Clone)]
enum Action {
    Create,
    Managed(String),
    Peer { source: String, dir: PathBuf, name: String },
    External(String),
}
impl Action {
    fn creating(&self) -> bool {
        matches!(self, Self::Create)
    }
    fn event(&self) -> &'static str {
        if self.creating() {
            "backup"
        } else {
            "rollback"
        }
    }
}

impl Application {
    pub async fn submit_backup(
        self: &Arc<Self>,
        id: &str,
        actor: &str,
        scheduled: bool,
    ) -> Result<String, AppError> {
        self.submit_archive(id, actor, scheduled, Action::Create, None)
            .await
    }
    pub async fn submit_restore(
        self: &Arc<Self>,
        id: &str,
        actor: &str,
        name: Option<String>,
        path: Option<String>,
    ) -> Result<String, AppError> {
        // The file picker also exposes the managed backup directory. Route that
        // exact prefix through the same single-filename checks as a list restore.
        let (name, path) = match (name, path) {
            (None, Some(p)) => match p.strip_prefix(".mcs/backup/") {
                Some(file) => (Some(file.to_owned()), None),
                None => (None, Some(p)),
            },
            source => source,
        };
        let action = match (name, path) {
            (Some(n), None)
                if n.len() <= 255
                    && !n.chars().any(char::is_control)
                    && !n.is_empty()
                    && !n.contains(['/', '\\']) =>
            {
                Action::Managed(n)
            }
            (None, Some(p))
                if !p.is_empty()
                    && p.len() <= 4096
                    && !p.chars().any(char::is_control)
                    && !p.contains(['\\', '\0'])
                    && p.split('/').all(|c| !matches!(c, "" | "." | ".." | ".mcs")) =>
            {
                Action::External(p)
            }
            _ => return Err(AppError::Invalid("请选择一个有效的存档文件".into())),
        };
        self.submit_archive(id, actor, false, action, None).await
    }
    pub async fn submit_peer_restore(self: &Arc<Self>, id: &str, actor: &str, source: String, name: String) -> Result<String, AppError> {
        if id == source || !crate::backup_archive::is_managed_archive_name(&name) {
            return Err(AppError::Invalid("请选择其他实例中的备份".into()));
        }
        self.submit_archive(id, actor, false, Action::Managed(name), Some(source)).await
    }
    async fn submit_archive(
        self: &Arc<Self>,
        id: &str,
        actor: &str,
        scheduled: bool,
        action: Action,
        peer: Option<String>,
    ) -> Result<String, AppError> {
        self.writable()?;
        let slot = self
            .archive_slot
            .clone()
            .try_lock_owned()
            .map_err(|_| AppError::Conflict("已有备份或回滚任务正在执行".into()))?;
        let lease = self.manager.lifecycle_lease(id)?;
        let _gate = if scheduled {
            self.gate
                .try_lock()
                .map_err(|_| InstanceError::LifecycleBusy)?
        } else {
            self.gate.lock().await
        };
        self.writable()?;
        self.reconcile().await?;
        let inst = self.store.get_instance(id).await?;
        let (action, source_lease) = match (peer, action) {
            (Some(source), Action::Managed(name)) => {
                let lease = self.manager.lifecycle_lease(&source)?;
                let other = self.store.get_instance(&source).await?;
                if !matches!((&inst.metadata.modpack_info, &other.metadata.modpack_info), (Some(a), Some(b)) if a.same_project(b)) {
                    return Err(AppError::Invalid("来源实例不属于同一整合包".into()));
                }
                (Action::Peer { source, dir: other.metadata.instance_dir, name }, Some(lease))
            }
            (None, action) => (action, None),
            _ => return Err(AppError::Invalid("请选择来源实例的备份".into())),
        };
        let live = inst.metadata.state == InstanceState::Running && action.creating();
        let dir = inst.metadata.instance_dir;
        if inst.recovery_required
            || inst
                .last_error
                .as_deref()
                .is_some_and(|e| e.starts_with("delete_pending:"))
        {
            return Err(AppError::Conflict("实例需要恢复或正在删除".into()));
        }
        if live {
            let runs = self.active.lock().await;
            if inst.metadata.pid.is_none()
                || !runs.get(id).is_some_and(|r| r.pid == inst.metadata.pid)
            {
                return Err(AppError::Conflict("无法确认运行中的实例".into()));
            }
        } else {
            if inst.metadata.state != InstanceState::Stopped || inst.metadata.pid.is_some() {
                return Err(AppError::Conflict("请先停止实例".into()));
            }
            self.inspector.ensure_stopped(&dir)?;
        }
        let activity = self
            .store
            .scoped_activity_summary(ActivityQuery {
                instance_id: Some(id.into()),
                ..Default::default()
            })
            .await?;
        if activity.running + activity.blocked + activity.cleanup_pending != 0
            || self
                .mod_operations
                .get()
                .is_some_and(|ops| ops.tasks.busy(id) || ops.additions.busy(id))
        {
            return Err(InstanceError::LifecycleBusy.into());
        }
        let settings = self.backup_settings(id).await?;
        let log = crate::operation_id("backup");
        let mut op = Operation::new(
            id,
            "backup",
            &log,
            if action.creating() {
                "backup_create"
            } else {
                "backup_restore"
            },
            &now(),
        );
        op.context = json!({"actor":actor,"trigger":if scheduled{"interval"}else{"manual"},"live":live,"max_count":settings.max_count,"max_storage_gb":settings.max_storage_gb});
        match &action {
            Action::External(path) => op.context["path"] = json!(path),
            Action::Managed(name) => op.context["name"] = json!(name),
            Action::Peer { source, name, .. } => {
                op.context["source_instance_id"] = json!(source);
                op.context["name"] = json!(name);
            }
            _ => (),
        }
        let app = self.clone();
        let (accepted, receipt) = oneshot::channel();
        let worker = tokio::spawn(async move {
            let (_slot, _lease, _source_lease) = (slot, lease, source_lease);
            let admitted = async {
                app.begin_scan_log(
                    &op.instance_id,
                    &log,
                    if action.creating() {
                        "开始备份\n"
                    } else {
                        "开始回滚\n"
                    },
                )
                .await?;
                op.logs.push(OperationLog {
                    kind: "scan".into(),
                    id: log.clone(),
                    owned: true,
                });
                app.persist_operation(op.clone()).await
            }
            .await;
            if let Err(e) = admitted {
                let _ = accepted.send(Err(e));
                return;
            }
            let _ = accepted.send(Ok(op.id.clone()));
            let result = app
                .archive_work(&mut op, &action, &dir, live, settings)
                .await;
            let (code, text, payload) = match result {
                Ok(payload) => (
                    "succeeded",
                    if action.creating() {
                        backup_notice(&payload)
                    } else {
                        format!(
                            "已从 {} 回滚世界存档",
                            payload["name"]
                                .as_str()
                                .or(payload["path"].as_str())
                                .unwrap_or("")
                        )
                    },
                    payload,
                ),
                Err(e) => (
                    if op.context.get("committed").is_some() {
                        "committed_unknown"
                    } else {
                        "failed"
                    },
                    e.to_string(),
                    json!({"phase":op.phase,"message":e.to_string(),"committed":op.context.get("committed")}),
                ),
            };
            let log_failed = app
                .finish_scan_log(&op.instance_id, &log, std::slice::from_ref(&text))
                .await
                .is_err();
            let event_failed = app.store.append_event(InstanceEvent {
                id: 0,
                instance_id: op.instance_id.clone(),
                created_at: now(),
                kind: action.event().into(),
                log_id: Some(log),
                message: text,
                details: json!({"log_kind":"scan","unified_operation_id":op.id,"result":code,"summary":payload,"trigger":op.context["trigger"]}),
            }).await.is_err();
            op.finish(code, payload, &now());
            if log_failed || event_failed {
                tracing::error!(operation=%op.id,log_failed,event_failed,"Incomplete backup audit");
                op.result
                    .as_mut()
                    .expect("finished operation")
                    .issues
                    .push(operation::Issue {
                        code: "audit_pending".into(),
                        payload: json!({"log_failed":log_failed,"event_failed":event_failed}),
                    });
            }
            if let Err(e) = app.persist_operation(op).await {
                tracing::error!(%e,"Failed to record backup outcome");
            }
        });
        {
            let mut workers = self.lifecycle_workers.lock().unwrap();
            workers.retain(|w| !w.is_finished());
            workers.push(worker);
        }
        drop(_gate);
        receipt.await.map_err(|_| AppError::Unavailable)?
    }
    async fn archive_step(
        &self,
        op: &mut Operation,
        phase: &str,
        line: &str,
        step: u64,
        total: u64,
    ) -> Result<(), AppError> {
        op.phase = phase.into();
        op.updated_at = now();
        op.progress = Some(Progress {
            completed: step,
            total: Some(total),
            unit: "steps".into(),
        });
        self.append_scan_log(&op.instance_id, &op.source_id, &[line.into()])
            .await?;
        self.persist_operation(op.clone()).await
    }
}
mod game;
mod storage;
use storage::perform_archive;
#[cfg(test)]
mod tests;
