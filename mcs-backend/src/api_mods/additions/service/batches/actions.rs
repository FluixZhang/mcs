//! Explicit acquisition/control actions. No authority is inferred from frontend flags.
use super::{coordinator::{fixture_catalog, payload, Work}, runtime::*, types::*};
use super::super::{Service, ActiveJob, Admission, now_ms};
use crate::{api_mods::additions::{storage::StorageDir, types::{Task, TaskKind, TaskStatus, InternalPlan}}, catalog::Catalog};
use std::sync::Arc;

impl Service {
    pub(crate) async fn acquire_batch(self: &Arc<Self>, instance_id: &str, batch_id: &str, request: AcquireBatchRequest, actor: &str) -> Result<OperationResponse, String> {
        let (revision, request_id, token, ids) = match &request {
            AcquireBatchRequest::Start { expected_revision, selection_token, client_request_id } => (*expected_revision, client_request_id, Some(selection_token), vec![]),
            AcquireBatchRequest::Retry { expected_revision, file_ids, client_request_id } => (*expected_revision, client_request_id, None, file_ids.clone()),
        };
        let digest = payload("acquire", Some(batch_id), &request)?;
        self.start_acquisition(instance_id, batch_id, revision, request_id, token.map(String::as_str), ids, false, digest, actor).await
    }
    pub(crate) async fn sync_batch(self: &Arc<Self>, instance_id: &str, batch_id: &str, request: FileActionRequest, actor: &str) -> Result<OperationResponse, String> {
        let digest = payload("sync_modrinth", Some(batch_id), &request)?;
        self.start_acquisition(instance_id, batch_id, request.expected_revision, &request.client_request_id, None, request.file_ids.clone(), true, digest, actor).await
    }
    async fn start_acquisition(self: &Arc<Self>, instance_id: &str, batch_id: &str, revision: u64, request_id: &str,
        token: Option<&str>, ids: Vec<String>, mr: bool, digest: String, actor: &str) -> Result<OperationResponse, String> {
        let app = self.app()?;
        let lock = self.plan_lock(instance_id); let _guard = lock.lock().await;
        let instance = app.get(instance_id).await.map_err(outcome_unknown)?;
        let read_root = crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).map_err(outcome_unknown)?;
        if let Some(existing) = self.replay(&instance, &read_root, request_id, actor, &digest)? { return Ok(existing); }
        let _admission = app.mod_edit_lease(instance_id).await.map_err(|e| e.to_string())?;
        let root = app.pin_mod_write_instance(instance_id).await.map_err(|e| e.to_string())?;
        if let Some((code, _)) = acquisition_precondition(&instance) { return Err(code.into()); }
        if crate::api_mods::additions::storage::pending_commit_with_root(&root)? { return Err("recovery_required".into()); }
        let batch = self.owned_batch(&instance, &root, batch_id, actor)?;
        {
            let record = batch.record.lock().unwrap();
            if record.worker_active { return Err("busy".into()); }
            if record.revision != revision { return Err("revision_conflict".into()); }
            if spec(&instance)? != record.environment_spec { return Err("context_stale".into()); }
            if let Some(token) = token {
                if record.phase != BatchPhase::SelectionReady || record.acquisition_started || !record.graph.complete
                    || record.selection_token.as_deref() != Some(token)
                    || record.graph.issues.iter().chain(&record.issues).any(|i| i.severity == Severity::Blocker && i.scope != Scope::Commit) {
                    return Err("selection_incomplete".into());
                }
            } else {
                if record.phase != BatchPhase::AwaitingFiles || !record.acquisition_started { return Err("不能重试此批次".into()); }
                validate_files(&record, &ids, if mr { AcquisitionMethod::ModrinthExact } else { AcquisitionMethod::OfficialDownload })?;
            }
        }
        let work_root = root.try_clone().map_err(|e| e.to_string())?;
        let work = app.mod_task_admission(instance_id, &root, |fresh| async move {
            Ok(if let Some((code, _)) = acquisition_precondition(&fresh) { Err(code.into()) }
                else { self.reserve_batch(&fresh, work_root, batch, actor, request_id, digest, BatchPhase::Acquiring) })
        }).await.map_err(|e| e.to_string())??;
        let catalog = fixture_catalog(Catalog::new(app.config_store()));
        let response = self.accepted_response(&instance, work.receipt.view.clone(), actor);
        tokio::spawn(super::workers::acquire(work, app, token.is_some(), ids, mr, catalog));
        Ok(response)
    }
    pub(super) async fn admit_batch_upload(self: &Arc<Self>, instance_id: &str, batch_id: &str, revision: u64,
        request_id: &str, actor: &str) -> Result<Work, String> {
        let app = self.app()?;
        let lock = self.plan_lock(instance_id); let _guard = lock.lock().await;
        let instance = app.get(instance_id).await.map_err(outcome_unknown)?;
        let read_root = crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).map_err(outcome_unknown)?;
        // Never claim that a second multipart body equals the first merely because
        // its nonce/revision match. Original byte identity is stored on completion.
        if self.read_receipt(&instance, &read_root, request_id, actor)?.is_some() { return Err("upload_request_already_received".into()); }
        let _admission = app.mod_edit_lease(instance_id).await.map_err(|e| e.to_string())?;
        let root = app.pin_mod_write_instance(instance_id).await.map_err(|e| e.to_string())?;
        if let Some((code, _)) = acquisition_precondition(&instance) { return Err(code.into()); }
        let batch = self.owned_batch(&instance, &root, batch_id, actor)?;
        {
            let record = batch.record.lock().unwrap();
            if record.revision != revision { return Err("revision_conflict".into()); }
            if record.worker_active || record.phase != BatchPhase::AwaitingFiles { return Err("busy".into()); }
            if record.graph.files().iter().all(|f| f.state == FileState::Verified || !f.allowed_methods.contains(&AcquisitionMethod::UploadExact)) { return Err("method_not_allowed".into()); }
            if record.environment_spec != spec(&instance)? { return Err("context_stale".into()); }
        }
        let digest = payload("upload", Some(batch_id), &(revision, request_id))?;
        let work_root = root.try_clone().map_err(|e| e.to_string())?;
        app.mod_task_admission(instance_id, &root, |fresh| async move {
            Ok(if let Some((code, _)) = acquisition_precondition(&fresh) { Err(code.into()) }
                else { self.reserve_batch(&fresh, work_root, batch, actor, request_id,
                    digest, BatchPhase::AwaitingFiles) })
        }).await.map_err(|e| e.to_string())?
    }
    pub(crate) async fn cancel_batch(self: &Arc<Self>, instance_id: &str, batch_id: &str, request: CancelBatchRequest, actor: &str) -> Result<OperationResponse, String> {
        let app = self.app()?;
        let lock = self.plan_lock(instance_id); let _guard = lock.lock().await;
        let instance = app.get(instance_id).await.map_err(outcome_unknown)?;
        let read_root = crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).map_err(outcome_unknown)?;
        let digest = payload("cancel", Some(batch_id), &request)?;
        if let Some(existing) = self.replay(&instance, &read_root, &request.client_request_id, actor, &digest)? { return Ok(existing); }
        let _admission = app.mod_edit_lease(instance_id).await.map_err(|e| e.to_string())?;
        let root = app.pin_mod_write_instance(instance_id).await.map_err(|e| e.to_string())?;
        let batch = self.owned_batch(&instance, &root, batch_id, actor)?;
        {
            let record = batch.record.lock().unwrap();
            if let Some(plan_id) = &record.plan_id {
                let plan = StorageDir::open_with_root(&root, false).map_err(|e| e.to_string())?.ok_or("计划目录不存在")?
                    .read_json::<InternalPlan>(&format!("plan-{plan_id}.json"), RECORD_CAP as u64).map_err(|e| e.to_string())?.ok_or("计划不存在")?;
                if plan.committed || plan.execution_task_id.is_some() { return Err("计划已提交；批次取消不能撤回发布或恢复令牌".into()); }
            }
            if matches!(record.phase, BatchPhase::Completed | BatchPhase::Submitted | BatchPhase::RecoveryRequired | BatchPhase::Cancelled) { return Err("批次已结束或已提交".into()); }
        }
        let active = self.instances.lock().unwrap().get(instance_id).and_then(|s| s.active_job.clone());
        let response;
        if let Some(job) = active {
            if job.view().batch_id.as_deref() != Some(batch_id) { return Err("busy".into()); }
            let mut receipt = super::coordinator::receipt(&instance, &root, batch_id, &job.view().id, actor, &request.client_request_id, digest)?;
            receipt.cancellation = true;
            self.retain_request(&instance, &root, batch_id, &request.client_request_id, true)?;
            receipt.save(&root)?;
            let (saved, already_draining) = {
                let mut record = batch.record.lock().unwrap(); record.cancel_requested = true; record.selection_token = None;
                record.revision = record.revision.saturating_add(1);
                // Revoke before the second durable write. An I/O error must not
                // leave an accepted cancellation unable to interrupt body reads.
                job.cancel();
                if let Some(plan) = &record.plan_id {
                    if let Some(slot) = self.instances.lock().unwrap().get_mut(instance_id) { slot.plan_staging.remove(plan); }
                }
                let already_draining = !record.worker_active;
                if already_draining {
                    // Work already released all readers and transferred its lease;
                    // Admission may still be persisting the terminal task. Do not
                    // leave this late-cancellation window waiting until TTL.
                    drop(batch.staging.lock().unwrap().take()); record.phase = BatchPhase::Cancelled;
                }
                (record.save(&root), already_draining)
            };
            if already_draining {
                self.batches.live.lock().unwrap().remove(batch_id);
                self.batches.live_limits.lock().unwrap().remove(batch_id);
                self.release_request_reservation(batch_id);
            }
            receipt.view.message = Some("已请求取消，正在等待实际工作排空".into());
            response = self.accepted_response(&instance, receipt.view.clone(), actor);
            saved?;
        } else {
            let id = crate::mod_operations::operation_id("modadd");
            let mut receipt = super::coordinator::receipt(&instance, &root, batch_id, &id, actor, &request.client_request_id, digest)?;
            receipt.cancellation = true;
            self.retain_request(&instance, &root, batch_id, &request.client_request_id, true)?;
            receipt.save(&root)?;
            let task = Task { id: id.clone(), instance_id: instance_id.into(), kind: TaskKind::CommunityBatch,
                status: TaskStatus::Running, phase: "cancelling".into(), started_ms: now_ms(), finished_ms: None, current_file: None,
                total: 0, completed: 0, cancel_requested: true, error: None, community_failure: None, batch_id: Some(batch_id.into()),
                log_id: id, plan_id: None, plan: None, changed_files: None, refresh_error: None };
            let job = ActiveJob::new(task); job.status_owner(actor); job.cancel();
            self.instances.lock().unwrap().entry(instance_id.into()).or_default().active_job = Some(job.clone());
            {
                let mut record = batch.record.lock().unwrap(); record.cancel_requested = true; record.selection_token = None;
                record.current_task_id = Some(job.view().id); record.worker_active = true;
            }
            let admission = Admission { svc: self.clone(), job, staging: batch.staging.lock().unwrap().take(), permit: None, root };
            let accepted = receipt.view.clone();
            let work = Work { batch, receipt, admission, fallback_phase: BatchPhase::Cancelled };
            let _ = crate::api_mods::additions::community::begin_task_audit(&app, instance_id, &work.admission.root,
                &accepted.task_id, "mod_add_cancel", "已取消添加模组，未安装文件".into(), serde_json::json!({})).await;
            drop(work);
            response = self.accepted_response(&instance, accepted, actor);
        }
        Ok(response)
    }
}
fn validate_files(record: &Record, ids: &[String], method: AcquisitionMethod) -> Result<(), String> {
    if ids.is_empty() || ids.len() > 32 { return Err("需要指定至多 32 个缺失文件".into()); }
    let unique: std::collections::BTreeSet<_> = ids.iter().collect();
    if unique.len() != ids.len() { return Err("文件标识重复".into()); }
    let files = record.graph.files();
    if ids.iter().any(|id| !files.iter().any(|f| &f.file_id == id && f.state != FileState::Verified && f.allowed_methods.contains(&method))) {
        return Err("method_not_allowed".into());
    }
    Ok(())
}
