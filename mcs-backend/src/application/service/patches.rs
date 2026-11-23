//! One durable identity and one lifecycle-exclusive lease from upload admission
//! through review, publication, dependency reanalysis and workspace/audit drain.
use super::*;
use crate::application::operation::{ActivityQuery, Issue, OperationAction, OperationLog};
use crate::{
    api_patches::Error,
    patch_fs::{self, Action, Selection},
};
use axum::body::Body;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, watch};

const IDLE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const MAX_ACTIVE: usize = 4;
#[derive(Clone, Serialize)]
pub(crate) struct PatchItem {
    path: String,
    size: u64,
    conflict: bool,
}
#[derive(Clone, Serialize)]
pub(crate) struct PatchTask {
    operation_id: String,
    filename: String,
    phase: String,
    completed: u64,
    total: Option<u64>,
    items: Vec<PatchItem>,
    error: Option<String>,
}
impl PatchTask {
    fn terminal(&self) -> bool {
        matches!(self.phase.as_str(), "succeeded" | "failed" | "cancelled")
    }
    fn cancellable(&self) -> bool {
        !self.terminal() && !matches!(self.phase.as_str(), "copying" | "reanalyzing" | "cleaning")
    }
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    pub path: String,
    pub resolution: String,
}
enum Command {
    Upload(Body, oneshot::Sender<Result<(), Error>>),
    Confirm(Vec<Decision>),
}
pub(super) struct Job {
    instance: String,
    actor: String,
    size: u64,
    view: std::sync::Mutex<PatchTask>,
    commands: mpsc::Sender<Command>,
    cancel: watch::Sender<bool>,
    upload_claimed: AtomicBool,
}
impl Job {
    fn view(&self) -> PatchTask {
        self.view.lock().unwrap().clone()
    }
}

impl Application {
    async fn patch_admission(&self, id: &str) -> Result<StoredInstance, AppError> {
        self.writable()?;
        self.reconcile().await?;
        let instance = self.store.get_instance(id).await?;
        if instance.metadata.state != InstanceState::Stopped
            || instance.metadata.pid.is_some()
            || instance.recovery_required
            || instance
                .last_error
                .as_deref()
                .is_some_and(|e| e.starts_with("delete_pending:"))
        {
            return Err(AppError::Conflict(
                "请先停止实例并完成恢复，再应用补丁".into(),
            ));
        }
        self.inspector
            .ensure_stopped(&instance.metadata.instance_dir)?;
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
        Ok(instance)
    }

    pub(crate) async fn create_patch(
        self: &Arc<Self>,
        id: String,
        actor: String,
        filename: String,
        size: u64,
    ) -> Result<String, Error> {
        if filename.is_empty()
            || filename.len() > 255
            || filename.contains(['/', '\\'])
            || filename.chars().any(char::is_control)
            || !filename.to_ascii_lowercase().ends_with(".zip")
            || size == 0
        {
            return Err(Error::Invalid("请选择 ZIP 补丁文件"));
        }
        if size > patch_fs::Limits::default().max_archive_bytes {
            return Err(Error::Engine(patch_fs::Error::LimitExceeded));
        }
        let lease = self.manager.lifecycle_lease(&id).map_err(AppError::from)?;
        // ZIP contents are unknown at admission; a patch may publish mods/*.jar.
        let mod_lease = self.mod_edit_lease(&id).await?;
        let gate = self.gate.lock().await;
        let instance = self.patch_admission(&id).await?;
        let pinned =
            crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir)
                .map_err(|_| AppError::Unavailable)?;
        let mut jobs = self.patch_jobs.lock().await;
        // Finished views can be reloaded from their durable operations.
        jobs.retain(|_, job| !job.view().terminal());
        if jobs.len() >= MAX_ACTIVE {
            return Err(Error::Full);
        }
        let source = crate::operation_id("patch");
        let mut op = Operation::new(&id, "patch", &source, "patch_apply", &now());
        op.owner_sub = Some(actor.clone());
        let operation_id = op.id.clone();
        let (commands, rx) = mpsc::channel(1);
        let (cancel, _) = watch::channel(false);
        let job = Arc::new(Job {
            instance: id.clone(),
            actor,
            size,
            view: std::sync::Mutex::new(PatchTask {
                operation_id: operation_id.clone(),
                filename,
                phase: "uploading".into(),
                completed: 0,
                total: Some(size),
                items: Vec::new(),
                error: None,
            }),
            commands,
            cancel,
            upload_claimed: AtomicBool::new(false),
        });
        let app = self.clone();
        let live = job.clone();
        let (accepted, receipt) = oneshot::channel();
        let worker = tokio::spawn(async move {
            let (_lease, _mod_lease) = (lease, mod_lease);
            // Persist before creating resources and before returning upload URL.
            if let Err(error) = app.patch_phase(&live, &mut op, "uploading").await {
                live.view.lock().unwrap().phase = "failed".into();
                let _ = accepted.send(Err(error));
                return;
            }
            if let Err(error) = app.begin_scan_log(&id, &source, "开始上传补丁\n").await {
                op.finish("failed", json!({"reason":"log_creation_failed"}), &now());
                let _ = app.persist_operation(op).await;
                live.view.lock().unwrap().phase = "failed".into();
                let _ = accepted.send(Err(error));
                return;
            }
            op.logs.push(OperationLog {
                kind: "scan".into(),
                id: source.clone(),
                owned: true,
            });
            if let Err(error) = app.persist_operation(op.clone()).await {
                let _ = app
                    .finish_scan_log(&id, &source, &["补丁未应用".into()])
                    .await;
                op.finish(
                    "failed",
                    json!({"reason":"admission_persistence_failed"}),
                    &now(),
                );
                let _ = app.persist_operation(op).await;
                live.view.lock().unwrap().phase = "failed".into();
                let _ = accepted.send(Err(error));
                return;
            }
            if app
                .record_mod_event(
                    &id,
                    "patch_apply",
                    "补丁任务已创建，等待上传",
                    Some(source.clone()),
                    json!({"unified_operation_id":op.id,"phase":"uploading"}),
                )
                .await
                .is_err()
            {
                app.finish_patch(
                    &live,
                    &mut op,
                    "failed",
                    json!({"reason":"event_write_failed"}),
                    Some("无法记录补丁审计事件".into()),
                )
                .await;
                let _ = accepted.send(Err(AppError::Unavailable));
                return;
            }
            let _ = accepted.send(Ok(()));
            let result = app.patch_work(&live, &mut op, instance, pinned, rx).await;
            let (code, summary, error) = match result {
                Ok(outcome) => outcome,
                Err(_error) if *live.cancel.borrow() || app.is_closing() => {
                    ("cancelled", json!({"applied_count":0}), None)
                }
                Err(error) => (
                    "failed",
                    json!({"reason":error.reason()}),
                    Some(error.message().to_string()),
                ),
            };
            app.finish_patch(&live, &mut op, code, summary, error).await;
        });
        jobs.insert(operation_id.clone(), job);
        drop(jobs);
        {
            let mut workers = self.lifecycle_workers.lock().unwrap();
            workers.retain(|w| !w.is_finished());
            workers.push(worker);
        }
        drop(gate);
        receipt.await.map_err(|_| AppError::Unavailable)??;
        Ok(operation_id)
    }

    async fn patch_job(&self, id: &str, actor: &str, operation: &str) -> Result<Arc<Job>, Error> {
        let jobs = self.patch_jobs.lock().await;
        jobs.get(operation)
            .filter(|job| job.instance == id && job.actor == actor)
            .cloned()
            .ok_or(Error::Missing)
    }
    pub(crate) async fn active_patch(
        &self,
        id: &str,
        actor: &str,
    ) -> Result<Option<String>, Error> {
        self.get(id).await?;
        Ok(self
            .patch_jobs
            .lock()
            .await
            .values()
            .find(|job| job.instance == id && job.actor == actor && !job.view().terminal())
            .map(|job| job.view().operation_id))
    }
    pub(crate) async fn patch_task(
        &self,
        id: &str,
        actor: &str,
        operation: &str,
    ) -> Result<Value, Error> {
        if let Ok(job) = self.patch_job(id, actor, operation).await {
            return Ok(json!(job.view()));
        }
        let detail = self.operation_for_actor(id, operation, actor).await?;
        if detail.operation.kind != "patch_apply" {
            return Err(Error::Missing);
        }
        let mut task = detail.operation.context["task"].clone();
        if detail.operation.status == OperationStatus::Finished {
            let code = detail
                .operation
                .result
                .as_ref()
                .map(|r| r.code.as_str())
                .unwrap_or("failed");
            task["phase"] = json!(match code {
                "succeeded" => "succeeded",
                "cancelled" => "cancelled",
                _ => "failed",
            });
            if code != "succeeded" && task["error"].is_null() {
                task["error"] = json!("补丁操作未完成，请查看操作日志");
            }
        }
        Ok(task)
    }
    pub(crate) async fn upload_patch(
        &self,
        id: &str,
        actor: &str,
        operation: &str,
        body: Body,
    ) -> Result<(), Error> {
        let job = self.patch_job(id, actor, operation).await?;
        if job.view().phase != "uploading"
            || *job.cancel.borrow()
            || job.upload_claimed.swap(true, Ordering::AcqRel)
        {
            return Err(Error::Conflict);
        }
        let (ack, receipt) = oneshot::channel();
        job.commands
            .try_send(Command::Upload(body, ack))
            .map_err(|_| Error::Conflict)?;
        receipt.await.map_err(|_| AppError::Unavailable)?
    }
    pub(crate) async fn confirm_patch(
        &self,
        id: &str,
        actor: &str,
        operation: &str,
        decisions: Vec<Decision>,
    ) -> Result<(), Error> {
        let job = self.patch_job(id, actor, operation).await?;
        let mut view = job.view.lock().unwrap();
        if view.phase != "awaiting_confirmation" || *job.cancel.borrow() {
            return Err(Error::Conflict);
        }
        validate_decisions(&view.items, &decisions)?;
        view.phase = "copying".into();
        job.commands
            .try_send(Command::Confirm(decisions))
            .map_err(|_| Error::Conflict)?;
        Ok(())
    }
    pub(crate) async fn cancel_patch(
        &self,
        id: &str,
        actor: &str,
        operation: &str,
    ) -> Result<(), Error> {
        let job = self.patch_job(id, actor, operation).await?;
        let view = job.view.lock().unwrap();
        if !view.cancellable() {
            return Err(Error::Conflict);
        }
        job.cancel.send_replace(true);
        Ok(())
    }

    async fn patch_phase(
        &self,
        job: &Job,
        op: &mut Operation,
        phase: &str,
    ) -> Result<(), AppError> {
        {
            let mut view = job.view.lock().unwrap();
            view.phase = phase.into();
            if matches!(phase, "reanalyzing" | "cleaning") {
                view.completed = 0;
                view.total = None;
            }
        }
        op.phase = phase.into();
        op.updated_at = now();
        op.context = json!({"task":task_summary(&job.view())});
        op.progress = Some(operation::Progress {
            completed: job.view().completed,
            total: job.view().total,
            unit: if phase == "uploading" {
                "bytes"
            } else {
                "files"
            }
            .into(),
        });
        op.status = if phase == "awaiting_confirmation" {
            OperationStatus::Blocked
        } else {
            OperationStatus::Running
        };
        op.blockers = if op.status == OperationStatus::Blocked {
            vec![Issue {
                code: "patch_confirmation_required".into(),
                payload: json!({}),
            }]
        } else {
            Vec::new()
        };
        let base = format!("/api/instances/{}/patches/{}", job.instance, op.id);
        op.capabilities.cancel_url = job.view().cancellable().then(|| format!("{base}/cancel"));
        op.capabilities.cancel_action =
            op.capabilities
                .cancel_url
                .as_ref()
                .map(|url| OperationAction {
                    method: "POST".into(),
                    url: url.clone(),
                    body_schema: json!({}),
                    identity: "owner".into(),
                });
        op.capabilities.resolve_url =
            (op.status == OperationStatus::Blocked).then(|| format!("{base}/confirm"));
        op.capabilities.resolve_action =
            op.capabilities
                .resolve_url
                .as_ref()
                .map(|url| OperationAction {
                    method: "POST".into(),
                    url: url.clone(),
                    body_schema: json!({"decisions":"array of {path,resolution:skip|overwrite}"}),
                    identity: "owner".into(),
                });
        self.persist_operation(op.clone()).await?;
        if !op.logs.is_empty() {
            self.append_scan_log(
                &job.instance,
                &op.source_id,
                &[format!("补丁阶段：{phase}")],
            )
            .await?;
        }
        Ok(())
    }

    async fn patch_work(
        self: &Arc<Self>,
        job: &Arc<Job>,
        op: &mut Operation,
        instance: StoredInstance,
        pinned: File,
        mut rx: mpsc::Receiver<Command>,
    ) -> Result<(&'static str, Value, Option<String>), Error> {
        let mut cancel = job.cancel.subscribe();
        let mut shutdown = self.shutdown_signal.subscribe();
        let upload = next_command(&mut rx, &mut cancel, &mut shutdown).await;
        let Some(Command::Upload(body, mut ack)) = upload else {
            return Ok(("cancelled", json!({"applied_count":0}), None));
        };
        let workspace = patch_workspace_root(&self.config)?;
        let uploaded = self
            .stream_patch_upload(job, op, body, &mut ack, &workspace)
            .await;
        let mut archive = match uploaded {
            Ok(file) => {
                let _ = ack.send(Ok(()));
                file
            }
            Err(error) => {
                let _ = ack.send(Err(Error::Invalid("补丁上传未完成")));
                return Err(error);
            }
        };
        self.patch_phase(job, op, "extracting").await?;
        Self::check_mod_write_instance(&instance, &pinned)?;
        self.inspector
            .ensure_stopped(&instance.metadata.instance_dir)?;
        let root = pinned.try_clone().map_err(|_| AppError::Unavailable)?;
        // Record bounded path-only audit before format validation. Escaped paths
        // cannot inject fake log lines; file contents never enter history.
        let (file, names) = tokio::task::spawn_blocking(move || {
            let names = patch_fs::archive_paths(&mut archive, patch_fs::Limits::default());
            (archive, names)
        })
        .await
        .map_err(|_| AppError::Unavailable)?;
        let names = names.map_err(Error::Engine)?;
        let lines: Vec<_> = names
            .iter()
            .map(|name| {
                format!(
                    "归档路径 {:?}{}",
                    name,
                    if patch_fs::protected_reason(name).is_some() {
                        " [受保护，禁止应用]"
                    } else {
                        ""
                    }
                )
            })
            .collect();
        self.append_scan_log(&job.instance, &op.source_id, &lines)
            .await?;
        let metadata = instance.metadata.clone();
        let progress_job = job.clone();
        let prepared = tokio::task::spawn_blocking(move || {
            patch_fs::prepare_with_progress(
                root,
                &workspace,
                &metadata,
                file,
                patch_fs::Limits::default(),
                move |stage, completed, total| {
                    let mut view = progress_job.view.lock().unwrap();
                    view.phase = stage.into();
                    view.completed = completed as u64;
                    view.total = Some(total as u64);
                },
            )
        })
        .await
        .map_err(|_| AppError::Unavailable)?
        .map_err(Error::Engine)?;
        self.patch_phase(job, op, "analyzing").await?;
        let plan = prepared.plan();
        if plan
            .iter()
            .any(|entry| matches!(entry.action, Action::Protected | Action::Conflict))
        {
            tokio::task::spawn_blocking(move || drop(prepared))
                .await
                .map_err(|_| AppError::Unavailable)?;
            return Err(Error::Engine(patch_fs::Error::Protected));
        }
        {
            let mut view = job.view.lock().unwrap();
            view.items = plan
                .iter()
                .map(|entry| PatchItem {
                    path: entry.path.clone(),
                    size: entry.size_bytes,
                    conflict: entry.action == Action::Replace,
                })
                .collect();
            view.total = Some(plan.len() as u64);
            view.completed = 0;
        }
        self.patch_phase(job, op, "awaiting_confirmation").await?;
        let confirm = next_command(&mut rx, &mut cancel, &mut shutdown).await;
        let Some(Command::Confirm(decisions)) = confirm else {
            tokio::task::spawn_blocking(move || drop(prepared))
                .await
                .map_err(|_| AppError::Unavailable)?;
            return Ok(("cancelled", json!({"applied":[]}), None));
        };
        Self::check_mod_write_instance(&instance, &pinned)?;
        self.inspector
            .ensure_stopped(&instance.metadata.instance_dir)?;
        validate_decisions(&job.view().items, &decisions)?;
        let selections: Vec<_> = plan
            .iter()
            .filter_map(|entry| match entry.action {
                Action::Add => Some(Selection {
                    path: entry.path.clone(),
                    overwrite: false,
                }),
                Action::Replace
                    if decisions
                        .iter()
                        .any(|d| d.path == entry.path && d.resolution == "overwrite") =>
                {
                    Some(Selection {
                        path: entry.path.clone(),
                        overwrite: true,
                    })
                }
                _ => None,
            })
            .collect();
        let lines: Vec<_> = plan
            .iter()
            .map(|entry| format!("计划 {:?}: {:?}", entry.action, entry.path))
            .chain(
                decisions
                    .iter()
                    .map(|decision| format!("确认 {}: {:?}", decision.resolution, decision.path)),
            )
            .collect();
        self.append_scan_log(&job.instance, &op.source_id, &lines)
            .await?;
        {
            let mut view = job.view.lock().unwrap();
            view.completed = 0;
            view.total = Some(selections.len() as u64);
        }
        self.patch_phase(job, op, "copying").await?;
        let progress_job = job.clone();
        let result = tokio::task::spawn_blocking(move || {
            if selections.is_empty() {
                drop(prepared);
                Ok(patch_fs::ApplyOutcome::default())
            } else {
                prepared.apply_with_progress(&selections, move |completed, total| {
                    let mut view = progress_job.view.lock().unwrap();
                    view.completed = completed as u64;
                    view.total = Some(total as u64);
                })
            }
        })
        .await
        .map_err(|_| AppError::Unavailable)?;
        let (code, applied, error) = match result {
            Ok(outcome) => ("succeeded", outcome.applied, None),
            Err(failure) => (
                if failure.applied.is_empty() {
                    "failed"
                } else {
                    "partial"
                },
                failure.applied,
                Some(Error::Engine(failure.error).message().to_string()),
            ),
        };
        job.view.lock().unwrap().completed = applied.len() as u64;
        let lines: Vec<_> = applied
            .iter()
            .map(|path| format!("已复制 {:?}", path))
            .collect();
        let audit_failed = self
            .append_scan_log(&job.instance, &op.source_id, &lines)
            .await
            .is_err();
        let mut summary = json!({"applied_count":applied.len(),"audit_incomplete":audit_failed});
        if applied.iter().any(|path| path.starts_with("mods/")) {
            if self.patch_phase(job, op, "reanalyzing").await.is_err() {
                summary["audit_incomplete"] = json!(true);
            }
            // Already own lifecycle-exclusive admission; nested mutation leases
            // would self-conflict. Keep it until both exact native tasks drain.
            let operations = self.mod_operations();
            operations.bind_external_parent(&op.source_id, Some(&op.id));
            let scan = operations
                .tasks
                .prepare_scan(&job.instance, &op.source_id, true);
            let refreshed = match scan {
                Ok(scan) => scan.wait().await.is_ok(),
                Err(_) => false,
            };
            operations.bind_external_parent(&op.source_id, None);
            // Native log ownership was attached durably by its events while the
            // patch row stayed running. Retain every link in our next snapshot.
            if let Ok(snapshot) = self.operation_snapshot(&job.instance, &op.id).await {
                op.logs = snapshot.operation.logs;
            }
            summary["dependency_reanalysis_succeeded"] = json!(refreshed);
        }
        Ok((code, summary, error))
    }
    async fn stream_patch_upload(
        &self,
        job: &Job,
        op: &mut Operation,
        body: Body,
        ack: &mut oneshot::Sender<Result<(), Error>>,
        workspace: &Path,
    ) -> Result<File, Error> {
        let workspace = workspace.to_path_buf();
        let file = tokio::task::spawn_blocking(move || tempfile::tempfile_in(workspace))
            .await
            .map_err(|_| AppError::Unavailable)?
            .map_err(|_| AppError::Unavailable)?;
        let mut file = tokio::fs::File::from_std(file);
        let mut stream = body.into_data_stream();
        let mut received = 0u64;
        let mut last = std::time::Instant::now();
        let mut cancel = job.cancel.subscribe();
        let mut shutdown = self.shutdown_signal.subscribe();
        let deadline = tokio::time::sleep(Duration::from_secs(120));
        tokio::pin!(deadline);
        loop {
            if *cancel.borrow() || *shutdown.borrow() || ack.is_closed() {
                return Err(Error::Invalid("补丁上传已中断"));
            }
            let chunk = tokio::select! {biased;
                _=cancel.changed()=>return Err(Error::Invalid("补丁上传已取消")),
                _=shutdown.changed()=>return Err(Error::Invalid("服务正在关闭")),
                _=&mut deadline=>return Err(Error::Invalid("补丁上传超时")),
                _=ack.closed()=>return Err(Error::Invalid("补丁上传请求已断开")),
                chunk=stream.next()=>chunk,
            };
            let Some(chunk) = chunk else {
                break;
            };
            let chunk = chunk.map_err(|_| Error::Invalid("补丁上传连接已中断"))?;
            received = received
                .checked_add(chunk.len() as u64)
                .ok_or(Error::Engine(patch_fs::Error::LimitExceeded))?;
            if received > job.size || received > patch_fs::Limits::default().max_archive_bytes {
                return Err(Error::Engine(patch_fs::Error::LimitExceeded));
            }
            file.write_all(&chunk)
                .await
                .map_err(|_| AppError::Unavailable)?;
            job.view.lock().unwrap().completed = received;
            if last.elapsed() >= Duration::from_millis(250) {
                self.patch_phase(job, op, "uploading").await?;
                last = std::time::Instant::now();
            }
        }
        if received != job.size {
            return Err(Error::Invalid("上传大小与声明不一致"));
        }
        file.flush().await.map_err(|_| AppError::Unavailable)?;
        file.rewind().await.map_err(|_| AppError::Unavailable)?;
        self.patch_phase(job, op, "uploading").await?;
        Ok(file.into_std().await)
    }
    async fn finish_patch(
        &self,
        job: &Job,
        op: &mut Operation,
        code: &str,
        summary: Value,
        error: Option<String>,
    ) {
        let mut issues = Vec::new();
        if summary["audit_incomplete"] == true {
            issues.push(Issue {
                code: "copy_audit_failed".into(),
                payload: json!({}),
            });
        }
        if summary["dependency_reanalysis_succeeded"] == false {
            issues.push(Issue {
                code: "dependency_reanalysis_failed".into(),
                payload: json!({}),
            });
        }
        if self.patch_phase(job, op, "cleaning").await.is_err() {
            issues.push(Issue {
                code: "cleanup_audit_failed".into(),
                payload: json!({}),
            });
        }
        let text = match code {
            "succeeded" => "补丁应用完成",
            "cancelled" => "补丁已取消",
            _ => "补丁应用失败或部分完成",
        };
        if self
            .finish_scan_log(&job.instance, &op.source_id, &[text.into()])
            .await
            .is_err()
        {
            issues.push(Issue {
                code: "log_footer_failed".into(),
                payload: json!({}),
            });
        }
        if self
            .record_mod_event(
                &job.instance,
                "patch_apply",
                text,
                Some(op.source_id.clone()),
                json!({"unified_operation_id":op.id,"result":code,"summary":summary}),
            )
            .await
            .is_err()
        {
            issues.push(Issue {
                code: "event_write_failed".into(),
                payload: json!({}),
            });
        }
        let mut terminal = job.view();
        terminal.phase = match code {
            "succeeded" => "succeeded",
            "cancelled" => "cancelled",
            _ => "failed",
        }
        .into();
        terminal.error = error;
        terminal.items.clear();
        op.context = json!({"task":task_summary(&terminal)});
        op.finish(code, summary, &now());
        op.result.as_mut().expect("finished").issues = issues;
        let persisted = self.persist_operation(op.clone()).await.is_ok();
        if !persisted {
            tracing::error!(operation=%op.id,"Patch terminal persistence failed");
        }
        *job.view.lock().unwrap() = terminal;
        if persisted {
            self.patch_jobs.lock().await.remove(&op.id);
        }
    }
}
async fn next_command(
    rx: &mut mpsc::Receiver<Command>,
    cancel: &mut watch::Receiver<bool>,
    shutdown: &mut watch::Receiver<bool>,
) -> Option<Command> {
    if *cancel.borrow() || *shutdown.borrow() {
        return None;
    }
    tokio::select! {biased;
        _=cancel.changed()=>None,
        _=shutdown.changed()=>None,
        _=tokio::time::sleep(IDLE_TIMEOUT)=>None,
        command=rx.recv()=>command,
    }
}
fn validate_decisions(items: &[PatchItem], decisions: &[Decision]) -> Result<(), Error> {
    let conflicts: std::collections::BTreeSet<_> = items
        .iter()
        .filter(|item| item.conflict)
        .map(|item| item.path.as_str())
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    for decision in decisions {
        if !conflicts.contains(decision.path.as_str())
            || !seen.insert(decision.path.as_str())
            || !matches!(decision.resolution.as_str(), "skip" | "overwrite")
        {
            return Err(Error::Invalid("冲突选择无效，请重新确认"));
        }
    }
    if seen != conflicts {
        return Err(Error::Invalid("请确认每个同名文件的处理方式"));
    }
    Ok(())
}

fn task_summary(view: &PatchTask) -> Value {
    json!({"operation_id":view.operation_id,"filename":view.filename,"phase":view.phase,"completed":view.completed,"total":view.total,"item_count":view.items.len(),"error":view.error})
}
fn patch_workspace_root(config: &ApplicationConfig) -> Result<PathBuf, AppError> {
    use std::os::unix::fs::DirBuilderExt;
    let path = config
        .database_path
        .parent()
        .ok_or(AppError::Unavailable)?
        .join("patch-workspaces");
    match std::fs::DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(_) => return Err(AppError::Unavailable),
    }
    crate::instance::manager::open_directory_nofollow(&path).map_err(|_| AppError::Unavailable)?;
    Ok(path)
}
pub(super) fn cleanup_stale_workspaces(config: &ApplicationConfig) -> Result<(), AppError> {
    use std::os::fd::AsRawFd;
    let path = patch_workspace_root(config)?;
    let root = crate::instance::manager::open_directory_nofollow(&path)
        .map_err(|_| AppError::Unavailable)?;
    let pinned = PathBuf::from(format!("/proc/self/fd/{}", root.as_raw_fd()));
    for entry in std::fs::read_dir(pinned).map_err(|_| AppError::Unavailable)? {
        let entry = entry.map_err(|_| AppError::Unavailable)?;
        if !entry.file_name().to_string_lossy().starts_with("patch-") {
            continue;
        }
        let kind = entry.file_type().map_err(|_| AppError::Unavailable)?;
        if kind.is_dir() {
            std::fs::remove_dir_all(entry.path())
        } else {
            std::fs::remove_file(entry.path())
        }
        .map_err(|_| AppError::Unavailable)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "patches_tests.rs"]
mod tests;
