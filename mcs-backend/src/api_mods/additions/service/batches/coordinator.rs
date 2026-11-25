//! Tracked stage admission. Every accepted operation has a durable receipt
//! before work starts; terminal batch states never confer publication authority.
use super::{runtime::*, types::*, planner::Graph};
use super::super::{ActiveJob, Admission, Service, now_ms};
use crate::{api_mods::additions::{storage::StorageDir, types::{Task, TaskKind, TaskStatus, secure_random_token}},
    application::StoredInstance, catalog::Catalog};
use std::{fs::File, os::unix::fs::MetadataExt, sync::{Arc, Mutex}};

pub(super) struct Work {
    pub batch: Arc<Batch>,
    pub receipt: Receipt,
    pub admission: Admission,
    pub fallback_phase: BatchPhase,
}
impl Work {
    /// Log only safe, human-readable outcomes after this stage created its log.
    pub(super) async fn write_log(&self, app: &crate::application::Application, lines: &[String], finished: bool) {
        let id = self.admission.job.view().instance_id;
        let task = &self.receipt.view.task_id;
        let _ = app.mod_task_admission(&id, &self.admission.root, |_| async {
            if finished { app.finish_scan_log(&id, task, lines).await }
            else { app.append_scan_log(&id, task, lines).await }
        }).await;
    }
    pub fn finish(&mut self, phase: BatchPhase, error: Option<(&str, String)>) {
        let error = error.map(|(code, message)| (code, message.chars().take(2048).collect::<String>()));
        let mut record = self.batch.record.lock().unwrap();
        record.phase = phase;
        if let Some((code, message)) = &error { record.issues.push(issue(code, message.clone(),
            if phase == BatchPhase::SelectionReady { Scope::Selection } else { Scope::Acquisition })); }
        self.receipt.view.error_code = error.as_ref().map(|(code, _)| (*code).into());
        self.receipt.view.message = error.as_ref().map(|(_, message)| message.clone());
        self.receipt.view.status = if error.is_some() { RequestStatus::Failed } else { RequestStatus::Succeeded };
        self.admission.job.update(|task| {
            task.status = if error.is_some() { TaskStatus::Failed } else { TaskStatus::Succeeded };
            task.phase = phase_name(phase); task.finished_ms = Some(now_ms());
            task.error = error.map(|(_, message)| message);
        });
    }
}
impl Drop for Work {
    fn drop(&mut self) {
        let mut record = self.batch.record.lock().unwrap_or_else(|e| e.into_inner());
        let task = self.admission.job.view();
        let cancelled = task.cancel_requested || record.cancel_requested
            || self.admission.svc.closing.load(std::sync::atomic::Ordering::SeqCst);
        let expired = record.expires_at_ms <= now_ms();
        if cancelled || expired || task.status.active() {
            record.selection_token = None;
            record.cancel_requested |= cancelled;
            // Disconnect during a later upload preserves previously accepted files,
            // but never revives a consumed initial selection authorization.
            record.phase = if cancelled { BatchPhase::Cancelled } else if expired { BatchPhase::Expired }
                else if self.fallback_phase == BatchPhase::AwaitingFiles { BatchPhase::AwaitingFiles } else { BatchPhase::Failed };
            self.receipt.view.status = if cancelled { RequestStatus::Cancelled } else { RequestStatus::Failed };
            self.receipt.view.error_code = Some(if expired { "expired" } else { "aborted" }.into());
            self.receipt.view.message = Some("操作已取消、过期或在接收/检查过程中中断".into());
            self.admission.job.update(|t| { t.status = if cancelled { TaskStatus::Cancelled } else { TaskStatus::Failed };
                t.phase = phase_name(record.phase); t.error = self.receipt.view.message.clone(); t.finished_ms = Some(now_ms()); });
        }
        let terminal = |phase| matches!(phase, BatchPhase::Cancelled | BatchPhase::Expired | BatchPhase::Failed
            | BatchPhase::Stale | BatchPhase::Unavailable | BatchPhase::Completed);
        if terminal(record.phase) {
            drop(self.admission.staging.take()); drop(self.batch.staging.lock().unwrap_or_else(|e| e.into_inner()).take());
            if let Some(id) = &record.plan_id {
                if let Some(slot) = self.admission.svc.instances.lock().unwrap().get_mut(&record.instance_id) { slot.plan_staging.remove(id); }
            }
        } else if let Some(staging) = self.admission.staging.take() {
            *self.batch.staging.lock().unwrap_or_else(|e| e.into_inner()) = Some(staging);
        }
        record.worker_active = false; record.revision = record.revision.saturating_add(1);
        if let Err(error) = record.save(&self.batch.root).and_then(|_| self.receipt.save(&self.batch.root)) {
            record.phase = BatchPhase::Unavailable; record.selection_token = None;
            drop(self.batch.staging.lock().unwrap_or_else(|e| e.into_inner()).take());
            if let Some(id) = &record.plan_id {
                if let Some(slot) = self.admission.svc.instances.lock().unwrap().get_mut(&record.instance_id) { slot.plan_staging.remove(id); }
            }
            self.admission.job.update(|t| { t.status = TaskStatus::Failed; t.error = Some(error); t.finished_ms = Some(now_ms()); });
        }
        let ended = terminal(record.phase); let id = record.batch_id.clone();
        drop(record);
        if ended {
            self.admission.svc.batches.live.lock().unwrap().remove(&id);
            self.admission.svc.batches.live_limits.lock().unwrap().remove(&id);
            self.admission.svc.release_request_reservation(&id);
        }
        // Admission drops last, after owned reads/streams and cleanup have drained.
    }
}
pub(super) fn receipt(instance: &StoredInstance, root: &File, batch_id: &str, task_id: &str, actor: &str, request: &str, payload: String) -> Result<Receipt, String> {
    let metadata = root.metadata().map_err(|e| e.to_string())?;
    Ok(Receipt { view: RequestView { client_request_id: request.into(), batch_id: batch_id.into(), task_id: task_id.into(),
        status: RequestStatus::Accepted, error_code: None, message: None, matched_file_ids: vec![] },
        actor_sub: actor.into(), instance_created_at: instance.metadata.created_at.clone(), instance_dev: metadata.dev(),
        instance_ino: metadata.ino(), payload, cancellation: false, upload_size: None, upload_sha512: None })
}
pub(super) fn payload<T: serde::Serialize>(action: &str, batch: Option<&str>, value: &T) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut normalized = serde_json::to_value(value).map_err(|e| e.to_string())?;
    for field in ["optional_ids", "file_ids"] {
        if let Some(values) = normalized.get_mut(field).and_then(serde_json::Value::as_array_mut) {
            values.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        }
    }
    let bytes = serde_json::to_vec(&(action, batch, normalized)).map_err(|e| e.to_string())?;
    if bytes.len() > 32 * 1024 { return Err("请求超过大小限制".into()); }
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
impl Service {
    /// The caller already owns a durably accepted receipt. A projection failure
    /// must never turn that acceptance into an apparent 4xx rejection.
    pub(super) fn accepted_response(&self, instance: &StoredInstance, request: RequestView, actor: &str) -> OperationResponse {
        let batch = self.batch_view(instance, &request.batch_id, actor).ok();
        OperationResponse { request, batch }
    }
    pub(crate) fn batch_request(&self, instance: &StoredInstance, request: &str, actor: &str) -> Result<OperationResponse, String> {
        if !valid_request_id(request) { return Err("请求不存在".into()); }
        let root = crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).map_err(outcome_unknown)?;
        let stored = self.read_receipt(instance, &root, request, actor)?.ok_or("请求不存在")?;
        let mut view = stored.view;
        let batch = self.batch_view(instance, &view.batch_id, actor).ok();
        if view.status == RequestStatus::Accepted {
            if let Some(task) = self.get_task_for_actor(instance, &view.task_id, actor) {
                if !task.status.active() {
                    if stored.cancellation {
                        if batch.as_ref().is_some_and(|b| b.phase == BatchPhase::Cancelled) || (task.kind == TaskKind::CommunityBatch && task.cancel_requested) { view.status = RequestStatus::Cancelled; }
                        else if !task.cancel_requested {
                            view.status = RequestStatus::Failed;
                            view.message = Some("取消请求未得到执行确认；原阶段已结束，请核对批次与发布记录".into());
                        }
                    } else {
                        view.status = match task.status { TaskStatus::Succeeded => RequestStatus::Succeeded,
                            TaskStatus::Cancelled => RequestStatus::Cancelled, _ => RequestStatus::Failed };
                        view.message = task.error;
                    }
                }
            } else {
                view.status = RequestStatus::Unavailable;
                view.message = Some("请求已接收，但无法确认对应工作进程或结束记录；请保留请求标识核对结果".into());
            }
            if batch.as_ref().is_some_and(|b| b.phase == BatchPhase::Unavailable) { view.status = RequestStatus::Unavailable; }
        }
        Ok(OperationResponse { request: view, batch })
    }
    pub(super) fn read_receipt(&self, instance: &StoredInstance, root: &File, id: &str, actor: &str) -> Result<Option<Receipt>, String> {
        if !valid_request_id(id) { return Err("请求标识无效".into()); }
        let Some(dir) = StorageDir::open_with_root(root, false).map_err(outcome_unknown)? else { return Ok(None) };
        let Some(receipt) = dir.read_json::<Receipt>(&format!("request-{id}.json"), 16 * 1024).map_err(outcome_unknown)? else { return Ok(None) };
        let metadata = root.metadata().map_err(outcome_unknown)?;
        if receipt.view.client_request_id != id || receipt.actor_sub != actor
            || receipt.instance_created_at != instance.metadata.created_at
            || (receipt.instance_dev, receipt.instance_ino) != (metadata.dev(), metadata.ino()) { return Err("请求不存在".into()); }
        Ok(Some(receipt))
    }
    pub(super) fn replay(&self, instance: &StoredInstance, root: &File, id: &str, actor: &str, payload: &str) -> Result<Option<OperationResponse>, String> {
        if let Some(receipt) = self.read_receipt(instance, root, id, actor)? {
            if receipt.payload != payload { return Err("request_id_conflict".into()); }
            return Ok(Some(self.accepted_response(instance, receipt.view, actor)));
        }
        Ok(None)
    }
    pub(super) fn owned_batch(&self, instance: &StoredInstance, root: &File, id: &str, actor: &str) -> Result<Arc<Batch>, String> {
        let live = self.batches.live.lock().unwrap();
        let batch = live.get(id).ok_or("batch_unavailable")?;
        let record = batch.record.lock().unwrap();
        if !record.matches(instance, root, actor) { return Err("批次不存在".into()); }
        if record.expires_at_ms <= now_ms() { return Err("expired".into()); }
        if record.cancel_requested { return Err("批次已取消".into()); }
        drop(record);
        // Owned POST only; GET never calls this method.
        Ok(batch.clone())
    }
    pub(super) fn reserve_batch(self: &Arc<Self>, instance: &StoredInstance, root: File, batch: Arc<Batch>, actor: &str,
        request_id: &str, payload: String, phase: BatchPhase) -> Result<Work, String> {
        if self.closing.load(std::sync::atomic::Ordering::SeqCst) || self.app()?.is_closing() { return Err("服务正在关闭".into()); }
        if self.busy(&instance.metadata.id) { return Err("busy".into()); }
        let permit = self.semaphore.clone().try_acquire_owned().map_err(|_| "busy")?;
        let id = crate::mod_operations::operation_id("modadd");
        let fallback_phase = batch.record.lock().unwrap().phase;
        let batch_id = batch.record.lock().unwrap().batch_id.clone();
        let task = Task { id: id.clone(), instance_id: instance.metadata.id.clone(), kind: TaskKind::CommunityBatch,
            status: TaskStatus::Running, phase: phase_name(phase), started_ms: now_ms(), finished_ms: None,
            current_file: None, total: 0, completed: 0, cancel_requested: false, error: None, community_failure: None,
            batch_id: Some(batch_id.clone()), log_id: id.clone(), plan_id: None, plan: None, changed_files: None, refresh_error: None };
        let job = ActiveJob::new(task); job.status_owner(actor);
        let receipt = receipt(instance, &root, &batch_id, &id, actor, request_id, payload)?;
        // Receipt precedes work and token consumption. The plan lock held by the
        // caller serializes all action admissions on this instance.
        self.retain_request(instance, &root, &batch_id, request_id, phase == BatchPhase::Cancelled)?;
        {
            let mut slots = self.instances.lock().unwrap();
            let slot = slots.entry(instance.metadata.id.clone()).or_default();
            if slot.active_job.is_some() { return Err("busy".into()); }
            receipt.save(&root)?;
            slot.active_job = Some(job.clone());
        }
        let admission = Admission { svc: self.clone(), job, staging: batch.staging.lock().unwrap().take(), permit: Some(permit), root };
        let work = Work { batch, receipt, admission, fallback_phase };
        {
            let mut record = work.batch.record.lock().unwrap();
            record.revision = record.revision.saturating_add(1); record.phase = phase;
            record.worker_active = true; record.current_task_id = Some(id.clone()); record.issues.clear();
            if !record.staging_task_ids.contains(&id) { record.staging_task_ids.push(id); }
            if phase == BatchPhase::ResolvingMetadata { record.selection_token = None; record.graph.complete = false; }
            if phase == BatchPhase::Acquiring && !record.acquisition_started {
                record.selection_token = None; record.acquisition_started = true; record.expires_at_ms = now_ms() + ACQUISITION_MS;
            }
            record.save(&work.batch.root)?;
        }
        Ok(work)
    }
    pub(crate) async fn create_batch(self: &Arc<Self>, instance_id: &str, request: CreateBatchRequest, actor: &str) -> Result<OperationResponse, String> {
        if !valid_request_id(&request.client_request_id) { return Err("请求标识无效".into()); }
        let app = self.app()?;
        let lock = self.plan_lock(instance_id); let _guard = lock.lock().await;
        let instance = app.get(instance_id).await.map_err(outcome_unknown)?;
        let read_root = crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).map_err(outcome_unknown)?;
        let digest = payload("create", None, &request)?;
        if let Some(existing) = self.replay(&instance, &read_root, &request.client_request_id, actor, &digest)? { return Ok(existing); }
        let _admission = app.mod_edit_lease(instance_id).await.map_err(|e| e.to_string())?;
        let root = app.pin_mod_write_instance(instance_id).await.map_err(|e| e.to_string())?;
        if crate::api_mods::additions::storage::pending_commit_with_root(&root)? { return Err("recovery_required".into()); }
        let metadata = root.metadata().map_err(|e| e.to_string())?;
        let batch_id = secure_random_token();
        if request.install_intent.is_some() && (request.provider != Platform::Modrinth
            || request.project_id != crate::catalog::SQUAREMAP_PROJECT
            || !matches!(instance.metadata.loader, Some(crate::modpack::ModLoaderType::Fabric | crate::modpack::ModLoaderType::NeoForge))) {
            return Err("地形底图安装仅适用于当前实例的 squaremap 项目".into());
        }
        let record = Record { install_intent: request.install_intent, schema_version: 2, batch_id: batch_id.clone(), instance_id: instance_id.into(),
            instance_created_at: instance.metadata.created_at.clone(), instance_dev: metadata.dev(), instance_ino: metadata.ino(),
            actor_sub: actor.into(), runtime_id: self.batches.runtime_id.clone(), lease_owner: LeaseOwner::current()?,
            phase: BatchPhase::ResolvingMetadata, expires_at_ms: now_ms() + PREVIEW_MS, worker_active: false, cancel_requested: false,
            plan_id: None, execution_task_id: None, created_at_ms: now_ms(), revision: 0, current_task_id: None,
            selection_token: None, acquisition_started: false, environment_spec: spec(&instance)?, preview_physical: None,
            acquisition_physical: None, acquisition_environment: None, graph: Graph::new(&request)?, issues: vec![], staging_task_ids:vec![] };
        let batch = Arc::new(Batch { record: Mutex::new(record), root: root.try_clone().map_err(|e| e.to_string())?,
            transfer: Default::default(), staging: Mutex::new(None), budget: Default::default() });
        {
            let mut limits = self.batches.live_limits.lock().unwrap();
            if limits.len() >= super::retention::MAX_LIVE
                || limits.values().filter(|id| id.as_str() == instance_id).count() >= super::retention::MAX_INSTANCE_LIVE {
                return Err("未完成批次已达到全局 32 / 实例 4 上限".into());
            }
            limits.insert(batch_id.clone(), instance_id.into());
        }
        let work = match self.reserve_batch(&instance, root, batch.clone(), actor, &request.client_request_id, digest, BatchPhase::ResolvingMetadata) {
            Ok(work) => work,
            Err(error) => { self.batches.live_limits.lock().unwrap().remove(&batch_id); return Err(error); }
        };
        self.batches.live.lock().unwrap().insert(batch_id.clone(), batch);
        self.schedule_batch_expiry(batch_id.clone());
        let catalog = fixture_catalog(Catalog::new(app.config_store()));
        let response = self.accepted_response(&instance, work.receipt.view.clone(), actor);
        let root=work.batch.root.try_clone().map_err(|e|e.to_string())?;
        let initial=self.initialize_batch_operation(&app,&instance,&root,&batch_id,actor).await;
        self.track_batch_operation(instance.clone(),root,batch_id,actor.into());
        if initial.is_err() {
            // The receipt is already durable. Preserve its 202 semantics, abort
            // before remote work, and let the adapter retry from the source record.
            drop(work); return Ok(response);
        }
        tokio::spawn(super::workers::metadata(work, app, instance, vec![], catalog));
        Ok(response)
    }
    pub(crate) async fn select_batch(self: &Arc<Self>, instance_id: &str, batch_id: &str, request: SelectBatchRequest, actor: &str) -> Result<OperationResponse, String> {
        let app = self.app()?;
        let lock = self.plan_lock(instance_id); let _guard = lock.lock().await;
        let instance = app.get(instance_id).await.map_err(outcome_unknown)?;
        let read_root = crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).map_err(outcome_unknown)?;
        let digest = payload("select", Some(batch_id), &request)?;
        if let Some(existing) = self.replay(&instance, &read_root, &request.client_request_id, actor, &digest)? { return Ok(existing); }
        let _admission = app.mod_edit_lease(instance_id).await.map_err(|e| e.to_string())?;
        let root = app.pin_mod_write_instance(instance_id).await.map_err(|e| e.to_string())?;
        let batch = self.owned_batch(&instance, &root, batch_id, actor)?;
        {
            let record = batch.record.lock().unwrap();
            if record.revision != request.expected_revision { return Err("revision_conflict".into()); }
            if record.phase != BatchPhase::SelectionReady || record.acquisition_started || record.worker_active { return Err("不能修改此批次选择".into()); }
            if record.environment_spec != spec(&instance)? { return Err("context_stale".into()); }
            record.graph.validate_intent(&request.optional_ids)?;
        }
        let work = self.reserve_batch(&instance, root, batch, actor, &request.client_request_id, digest, BatchPhase::ResolvingMetadata)?;
        let catalog = fixture_catalog(Catalog::new(app.config_store()));
        let response = self.accepted_response(&instance, work.receipt.view.clone(), actor);
        tokio::spawn(super::workers::metadata(work, app, instance, request.optional_ids, catalog));
        Ok(response)
    }
    pub(super) fn expire_batch(&self, id: &str) -> bool {
        {
            let mut live = self.batches.live.lock().unwrap();
            let Some(batch) = live.get(id) else { return true };
            let mut record = batch.record.lock().unwrap();
            if record.expires_at_ms > now_ms() { return false; }
            if record.phase == BatchPhase::Submitted || Self::consumed_batch_plan(&batch.root, &record) {
                // Selection/lease expiry never becomes cancellation authority over
                // an already submitted publisher. Its own journal/drain governs it.
                return false;
            }
            if record.worker_active {
                record.cancel_requested = true; record.selection_token = None;
                if let Some(job) = self.instances.lock().unwrap().get(&record.instance_id).and_then(|s| s.active_job.as_ref()) {
                    if job.view().batch_id.as_deref() == Some(id) { job.cancel(); }
                }
                return false;
            }
            if !matches!(record.phase, BatchPhase::Completed | BatchPhase::Failed | BatchPhase::Cancelled | BatchPhase::Submitted) {
                record.phase = BatchPhase::Expired; record.selection_token = None;
            }
            if let Some(plan) = &record.plan_id {
                if let Some(slot) = self.instances.lock().unwrap().get_mut(&record.instance_id) { slot.plan_staging.remove(plan); }
            }
            drop(batch.staging.lock().unwrap().take());
            let _ = record.save(&batch.root);
            drop(record); live.remove(id);
        }
        self.batches.live_limits.lock().unwrap().remove(id);
        self.release_request_reservation(id);
        true
    }
    fn schedule_batch_expiry(self: &Arc<Self>, id: String) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let wait = {
                    let Some(service) = weak.upgrade() else { return };
                    let live = service.batches.live.lock().unwrap();
                    let Some(batch) = live.get(&id) else { return };
                    let wait = batch.record.lock().unwrap().expires_at_ms.saturating_sub(now_ms()).clamp(50, 1_000);
                    wait
                };
                tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
                let Some(service) = weak.upgrade() else { return };
                if service.expire_batch(&id) { return; }
            }
        });
    }
}
pub(super) fn fixture_catalog(catalog: Catalog) -> Catalog {
    #[cfg(test)]
    if let Ok(fixture) = crate::api_mods::additions::resolver::PREPARE_CATALOG_FIXTURE.try_with(Clone::clone) { return fixture; }
    catalog
}
