//! Mod Additions service coordinator.
//!
//! Enforces:
//! 1. Single-flight per instance (at most one additions task running per instance).
//! 2. Globally bounded concurrency (4 permits).
//! 3. Cooperative cancellation with graceful drain.
//! 4. Non-blocking `forget(id)` that retains active jobs in `draining_jobs` for `shutdown` tracking.
//! 5. Asynchronous `shutdown()` that cancels and awaits all tasks (including draining ones).
//! 6. Idempotent commit: key strictly binds instance_id, actor_sub, plan_id, confirmation_token.
//! 7. Startup detection and operator recovery of interrupted mid-commit journals (`pending_commit`).
//! 8. Serialized plan select/commit under `plan_lock` to prevent racing plan resurrection.
//! 9. Preserves `StagingDir` lease across upload inspection and pending confirmation.

pub(crate) mod batches;
mod task_views;
mod local_operations;
use super::community::run_community_install;
#[cfg(test)]
use super::{community::run_community_prepare, types::PrepareRequest};
use super::staging::StagingDir;
use super::storage;
use super::types::{
    secure_random_token, CommitRequest, PhysicalFileStatus, Plan,
    RecoveryConfirmRequest, RecoveryConfirmResponse, RecoveryStatus, RiskView, Task,
    TaskKind, TaskStatus, TaskSummary, MAX_SINGLE_FILE_BYTES,
};
use super::upload::run_upload_inspect;
use crate::application::{AppError, Application};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};

const MAX_GLOBAL_CONCURRENT_TASKS: usize = 4;
const MAX_RECENT_TASKS: usize = 50;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub struct ActiveJob {
    task: Mutex<Task>,
    // No plan cloning, disk projection or byte hashing in the status sampler.
    status_id: String,
    status_owner: std::sync::OnceLock<String>,
    status_revision: std::sync::atomic::AtomicU64,
    cancel_tx: watch::Sender<bool>,
    cancel_rx: watch::Receiver<bool>,
    updates_tx: watch::Sender<Task>,
    drained_tx: watch::Sender<bool>,
    drained_rx: watch::Receiver<bool>,
}

impl ActiveJob {
    pub fn new(task: Task) -> Arc<Self> {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (updates_tx, _) = watch::channel(task.clone());
        let (drained_tx, drained_rx) = watch::channel(false);
        Arc::new(Self {
            status_id: task.id.clone(), status_owner: Default::default(), status_revision: Default::default(),
            task: Mutex::new(task),
            cancel_tx,
            cancel_rx,
            updates_tx,
            drained_tx,
            drained_rx,
        })
    }

    pub(crate) fn status_owner(&self, actor: &str) { let _ = self.status_owner.set(actor.into()); }
    pub fn view(&self) -> Task {
        self.task.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn public_view(&self) -> Task {
        let mut task = self.view();
        if !*self.drained_rx.borrow() && !task.status.active() {
            task.status = TaskStatus::Running;
            task.phase = "finalizing".into();
            task.finished_ms = None;
            task.plan = None;
        }
        task
    }

    pub fn update(&self, f: impl FnOnce(&mut Task)) -> Task {
        let mut t = self.task.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut t);
        self.status_revision.fetch_add(1,std::sync::atomic::Ordering::Release);
        let updated = t.clone();
        let _ = self.updates_tx.send(updated.clone());
        updated
    }

    pub fn cancel(&self) -> Task {
        let mut t = self.task.lock().unwrap_or_else(|e| e.into_inner());
        t.cancel_requested = true;
        let _ = self.cancel_tx.send(true);
        self.status_revision.fetch_add(1,std::sync::atomic::Ordering::Release);
        let updated = t.clone();
        let _ = self.updates_tx.send(updated.clone());
        updated
    }

    pub fn cancel_rx(&self) -> watch::Receiver<bool> {
        self.cancel_rx.clone()
    }

    pub fn finish_drained(&self) {
        let _ = self.drained_tx.send(true);
    }
}

struct ValidationDrain(Arc<ActiveJob>);
impl Drop for ValidationDrain {
    fn drop(&mut self) { self.0.finish_drained(); }
}

/// Owns admission until all request/worker resources have been released.
pub struct Admission {
    svc: Arc<Service>,
    pub job: Arc<ActiveJob>,
    pub staging: Option<StagingDir>,
    permit: Option<OwnedSemaphorePermit>,
    root: std::fs::File,
}

impl Drop for Admission {
    fn drop(&mut self) {
        drop(self.staging.take());
        drop(self.permit.take());
        let task = self.job.update(|t| {
            if t.status.active() {
                t.status = if t.cancel_requested { TaskStatus::Cancelled } else { TaskStatus::Failed };
                t.phase = "aborted".into();
                t.error = Some("请求断开、取消或工作线程异常退出".into());
                t.finished_ms = Some(now_ms());
            }
        });
        self.svc.batch_execution_finished(&task, &self.root);
        if let Ok(Some(dir)) = storage::StorageDir::open_with_root(&self.root, true) {
            let task_cap = if task.kind == TaskKind::CommunityBatch { 16 * 1024 } else { 128 * 1024 };
            let _ = dir.write_json(&format!("{}.json", task.id), &task, task_cap);
            let _ = dir.write_json("latest-task.json", &task, task_cap);
        }
        let mut instances = self.svc.instances.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = instances.get_mut(&task.instance_id) {
            if slot.active_job.as_ref().is_some_and(|j| Arc::ptr_eq(j, &self.job)) {
                if task.cancel_requested {
                    slot.plan_staging.retain(|_, (_, lease)| lease.task_id() != task.id);
                }
                slot.active_job = None;
                slot.recent.push_front(TaskSummary::from(&task));
                slot.recent.truncate(MAX_RECENT_TASKS);
            }
        }
        self.job.finish_drained();
    }
}
#[derive(Default)]
struct InstanceSlot {
    active_job: Option<Arc<ActiveJob>>,
    recent: VecDeque<TaskSummary>,
    plan_staging: HashMap<String, (u64, Arc<StagingDir>)>,
}

pub struct Service {
    app: Weak<Application>,
    semaphore: Arc<Semaphore>,
    instances: Mutex<HashMap<String, InstanceSlot>>,
    commits: Mutex<HashMap<String, String>>, // (instance_id + actor + plan_id + token) -> execution_task_id
    draining_jobs: Mutex<Vec<Arc<ActiveJob>>>,
    plan_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    initialized: tokio::sync::OnceCell<()>,
    closing: std::sync::atomic::AtomicBool,
    batches: batches::Registry,
    local_operations:std::sync::Mutex<local_operations::Registry>,
}

impl Service {
    pub fn new(app: Weak<Application>) -> Arc<Self> {
        let service=Arc::new(Self {
            app,
            semaphore: Arc::new(Semaphore::new(MAX_GLOBAL_CONCURRENT_TASKS)),
            instances: Mutex::new(HashMap::new()),
            commits: Mutex::new(HashMap::new()),
            draining_jobs: Mutex::new(Vec::new()),
            plan_locks: Mutex::new(HashMap::new()),
            initialized: tokio::sync::OnceCell::new(),
            closing: std::sync::atomic::AtomicBool::new(false),
            batches: batches::Registry::default(),
            local_operations:std::sync::Mutex::new(Default::default()),
        });
        if tokio::runtime::Handle::try_current().is_ok() { service.recover_batch_operations(); service.recover_local_operations(); }
        service
    }

    fn app(&self) -> Result<Arc<Application>, String> {
        self.app.upgrade().ok_or_else(|| "服务正在关闭".into())
    }

    async fn initialize(&self, app: &Application, instance_id: &str) -> Result<(), String> {
        self.initialized.get_or_try_init(|| async {
            let pinned = app.pin_mod_write_instance(instance_id).await.map_err(|e| e.to_string())?;
            // Reuse the application's global lifecycle gate: registration/deletion
            // cannot replace any child instance while the one-time sweep is writing.
            app.mod_task_admission(instance_id, &pinned, |_| async {
                super::staging::purge_instances(&app.config().instances_root).map_err(AppError::Invalid)
            }).await.map_err(|e| e.to_string())
        }).await.map(|_| ())
    }

    fn expire_plans(&self) {
        let mut instances = self.instances.lock().unwrap();
        for slot in instances.values_mut() {
            slot.plan_staging.retain(|_, (expiry, _)| *expiry > now_ms());
        }
    }
    fn retain_plan(self: &Arc<Self>, job: &Arc<ActiveJob>, plan: &Plan, staging: StagingDir) -> Result<(), String> {
        let task = job.view();
        let mut instances = self.instances.lock().unwrap();
        let slot = instances.get_mut(&task.instance_id).ok_or("实例已遗忘")?;
        if self.closing.load(std::sync::atomic::Ordering::SeqCst) || *job.cancel_rx.borrow() || !slot.active_job.as_ref().is_some_and(|j| Arc::ptr_eq(j, job)) {
            return Err("任务已取消或实例已重建".into());
        }
        if slot.plan_staging.len() >= MAX_RECENT_TASKS || slot.plan_staging.contains_key(&plan.plan_id) { return Err("待确认计划达到上限或标识冲突".into()); }
        slot.plan_staging.insert(plan.plan_id.clone(), (plan.expires_at_ms, Arc::new(staging)));
        let weak = Arc::downgrade(self);
        let delay = std::time::Duration::from_millis(plan.expires_at_ms.saturating_sub(now_ms()));
        tokio::spawn(async move { tokio::time::sleep(delay).await; if let Some(svc) = weak.upgrade() { svc.expire_plans(); } });
        Ok(())
    }
    fn check_plan_identity(internal: &super::types::InternalPlan, id: &str, created_at: &str, root: &std::fs::File) -> Result<(), String> {
        use std::os::unix::fs::MetadataExt;
        let meta = root.metadata().map_err(|e| e.to_string())?;
        if internal.instance_id != id || internal.instance_created_at != created_at
            || internal.instance_dev != meta.dev() || internal.instance_ino != meta.ino() {
            return Err("实例身份已变化，请重新准备计划".into());
        }
        Ok(())
    }
    fn plan_lock(&self, instance_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.plan_locks.lock().unwrap();
        locks.entry(instance_id.to_string()).or_default().clone()
    }


    /// Copy only small status inputs under the slot lock. Never clone staging
    /// owners into readers (commit requires exclusive ownership), and never do
    /// filesystem I/O under this lock. The bounded plan IDs are process-owned.
    pub(crate) fn status_inputs(&self,id:&str,actor:&str)->(Option<(String,u64)>, Vec<(String,bool)>) {
        let slots=self.instances.lock().unwrap();
        let Some(slot)=slots.get(id) else { return Default::default() };
        let active=slot.active_job.as_ref().filter(|j|j.status_owner.get().is_none_or(|a|a==actor))
            .map(|j|(j.status_id.clone(), j.status_revision.load(std::sync::atomic::Ordering::Acquire)));
        let now=now_ms();
        let mut leases:Vec<_>=slot.plan_staging.values().map(|(expiry,s)|(s.task_id().to_owned(),*expiry<=now)).collect();
        leases.sort_unstable(); (active,leases)
    }
    /// Checks whether an instance currently has active additions tasks running or draining.
    pub fn busy(&self, id: &str) -> bool {
        let instances = self.instances.lock().unwrap();
        if let Some(slot) = instances.get(id) {
            if slot.active_job.is_some() {
                return true;
            }
        }
        let draining = self.draining_jobs.lock().unwrap();
        draining.iter().any(|j| {
            let task = j.task.lock().unwrap();
            task.instance_id == id && !*j.drained_rx.borrow()
        })
    }

    // -----------------------------------------------------------------------
    // Recovery Workflow
    // -----------------------------------------------------------------------

    async fn recovery_snapshot(root: &std::fs::File) -> Result<(Option<super::types::CommitJournal>, std::collections::HashMap<String, String>), String> {
        static READERS: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
        let permit = READERS.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(2)))
            .clone().try_acquire_owned().map_err(|_| "恢复核对繁忙，请稍后重试".to_string())?;
        let root = root.try_clone().map_err(|e| e.to_string())?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let journal = storage::load_commit_journal_with_root(&root)?;
            let physical = if journal.is_some() { super::inventory::at_root(&root)? } else { std::collections::HashMap::new() };
            Ok((journal, physical))
        }).await.map_err(|e| e.to_string())?
    }

    pub async fn get_recovery_status(
        &self,
        instance_id: &str,
        actor_sub: Option<&str>,
    ) -> Result<RecoveryStatus, String> {
        let app = self.app()?;
        let instance = app.get(instance_id).await.map_err(|e| e.to_string())?;
        let instance_dir = &instance.metadata.instance_dir;

        let root = crate::instance::manager::open_directory_nofollow(instance_dir).map_err(|e| e.to_string())?;
        let (journal, physical) = Self::recovery_snapshot(&root).await?;
        let has_pending = journal.as_ref().is_some_and(|j| j.in_progress);

        let mut physical_statuses = Vec::new();
        let mut unknown_files = Vec::new();
        let mut risks = Vec::new();

        let mut confirm_token = None;
        let mut expires_at_ms = None;

        if let Some(ref j) = journal {
            for (name, hash) in &physical {
                let is_planned = j.planned_files.contains(name);
                let is_changed = j.changed_files.contains(name);
                if !is_planned && !is_changed {
                    unknown_files.push(name.clone());
                }
                physical_statuses.push(PhysicalFileStatus {
                    file_name: name.clone(),
                    sha512: Some(hash.clone()),
                    is_planned,
                    is_changed_by_journal: is_changed,
                });
            }

            if j.in_progress && j.includes_squaremap_config {
                risks.push(RiskView { code: "squaremap_config_uncertain".into(), message: "此次安装还涉及 squaremap/config.yml，请同时核对地图配置".into() });
            }
            if j.in_progress {
                risks.push(RiskView {
                    code: "interrupted_commit".into(),
                    message: format!(
                        "检测到未完成的提交 (任务: {}, 计划: {})，服务在写入过程中可能异常中断",
                        j.task_id, j.plan_id
                    ),
                });
            }
            if !j.failed_files.is_empty() {
                risks.push(RiskView {
                    code: "partial_failed_files".into(),
                    message: format!("部分文件写入失败: {:?}", j.failed_files),
                });
            }

            // Generate confirm token binding journal, incarnation, physical inventory, actor, and TTL
            use sha2::{Digest, Sha256};
            let mut sorted_physical: Vec<_> = physical.iter().collect();
            sorted_physical.sort_by_key(|(n, _)| *n);
            let mut inv_hasher = Sha256::new();
            for (n, h) in sorted_physical {
                inv_hasher.update(n.as_bytes());
                inv_hasher.update(b":");
                inv_hasher.update(h.as_bytes());
                inv_hasher.update(b"\n");
            }
            let inv_hash = format!("{:x}", inv_hasher.finalize());

            let journal_bytes = serde_json::to_vec(j).map_err(|e| e.to_string())?;

            use std::os::unix::fs::MetadataExt;
            let inst_meta = root.metadata().map_err(|e| e.to_string())?;
            let exp = now_ms() + 600_000;
            let tok = super::types::compute_recovery_confirm_token(
                &journal_bytes,
                inst_meta.dev(),
                inst_meta.ino(),
                &instance.metadata.created_at,
                &inv_hash,
                actor_sub,
                exp,
            );
            confirm_token = Some(tok);
            expires_at_ms = Some(exp);
        }

        let can_accept = journal.is_some();
        let can_rollback = false; // Strictly disabled per security policy

        Ok(RecoveryStatus {
            has_pending,
            journal,
            physical_files: physical_statuses,
            unknown_files,
            risks,
            can_accept,
            can_rollback,
            confirm_token,
            expires_at_ms,
        })
    }

    pub async fn confirm_recovery(
        self: &Arc<Self>, instance_id: &str, req: RecoveryConfirmRequest, actor_sub: Option<String>,
    ) -> Result<RecoveryConfirmResponse, String> {
        let app = self.app()?;
        let _admission = app.mod_edit_lease(instance_id).await.map_err(|e| e.to_string())?;
        if app.is_closing() || self.closing.load(std::sync::atomic::Ordering::SeqCst) { return Err("服务正在关闭".into()); }
        let action = req.action.to_lowercase();
        if action != "accept" { return Err("当前安全策略仅支持 accept，不支持自动回滚删除文件".into()); }
        if req.confirm_token.trim().is_empty() { return Err("需要有效的 confirm_token".into()); }
        let plan_guard = self.plan_lock(instance_id).lock_owned().await;
        if self.busy(instance_id) { return Err("实例仍有活动任务或正在排空，不能认领其提交日志".into()); }
        let pinned = app.pin_mod_write_instance(instance_id).await.map_err(|e| e.to_string())?;
        let instance = app.mod_metadata_write(instance_id, &pinned, |stored| async { Ok(stored) }).await.map_err(|e| e.to_string())?;
        let permit = self.semaphore.clone().try_acquire_owned().map_err(|_| "恢复操作繁忙".to_string())?;
        let op_id = crate::mod_operations::operation_id("modrecover");
        let job = ActiveJob::new(Task {
            community_failure: None,
            batch_id: None,
            id: op_id.clone(), instance_id: instance_id.into(), kind: TaskKind::RecoveryAccept, status: TaskStatus::Running,
            phase: "recovering".into(), started_ms: now_ms(), finished_ms: None, current_file: None, total: 1, completed: 0,
            cancel_requested: false, error: None, log_id: op_id.clone(), plan_id: None, plan: None, changed_files: None, refresh_error: None,
        });
        let root = pinned.try_clone().map_err(|e| e.to_string())?;
        {
            let mut instances = self.instances.lock().unwrap();
            if self.closing.load(std::sync::atomic::Ordering::SeqCst) || app.is_closing() { return Err("服务正在关闭".into()); }
            let slot = instances.entry(instance_id.into()).or_default();
            if slot.active_job.is_some() { return Err("实例已有活动操作".into()); }
            slot.active_job = Some(job.clone());
        }
        let admission = Admission { svc: self.clone(), job: job.clone(), staging: None, permit: Some(permit), root };
        let inst_id = instance_id.to_string();
        // The tracked worker owns admission, gate and all filesystem awaits. Dropping
        // the HTTP waiter cannot detach an untracked audit/clear operation.
        tokio::spawn(async move {
            let _admission = admission;
            let _plan_guard = plan_guard;
            let audit_app = app.clone();
            let audit_id = inst_id.clone();
            let created_at = instance.metadata.created_at.clone();
            let pinned_ref = &pinned;
            let cancel = job.cancel_rx();
            let outcome = app.mod_files_write(&inst_id, &pinned, |stored| async move {
                if *cancel.borrow() { return Err(AppError::Conflict("恢复操作已取消".into())); }
                let (journal, physical) = Self::recovery_snapshot(pinned_ref).await.map_err(AppError::Invalid)?;
                let journal = journal.ok_or_else(|| AppError::Conflict("提交日志不存在，无需恢复".into()))?;
                let journal_bytes = serde_json::to_vec(&journal).map_err(|e| AppError::Invalid(e.to_string()))?;
                use sha2::{Digest, Sha256};
                let mut sorted_physical: Vec<_> = physical.iter().collect();
                sorted_physical.sort_by_key(|(name, _)| *name);
                let mut inv_hasher = Sha256::new();
                for (name, hash) in sorted_physical {
                    inv_hasher.update(name.as_bytes()); inv_hasher.update(b":"); inv_hasher.update(hash.as_bytes()); inv_hasher.update(b"\n");
                }
                let inv_hash = format!("{:x}", inv_hasher.finalize());
                use std::os::unix::fs::MetadataExt;
                let meta = pinned_ref.metadata().map_err(|e| AppError::Invalid(e.to_string()))?;
                let now = now_ms();
                if req.expires_at_ms <= now || req.expires_at_ms > now.saturating_add(600_000)
                    || stored.metadata.created_at != created_at
                    || !super::types::verify_recovery_confirm_token(&req.confirm_token, &journal_bytes, meta.dev(), meta.ino(),
                        &created_at, &inv_hash, actor_sub.as_deref(), req.expires_at_ms) {
                    return Err(AppError::Conflict("恢复确认已过期或实例/文件已变化，请重新核对".into()));
                }
                if *cancel.borrow() { return Err(AppError::Conflict("恢复操作已取消".into())); }
                // Durable intent MUST precede journal removal. Audit failure leaves it pending.
                audit_app.begin_scan_log(&audit_id, &op_id, "已验证恢复确认，准备接受现状（不删除模组文件）\n").await?;
                audit_app.record_mod_event(&audit_id, "mod_recovery_accept_intent", "接受未完成提交前的持久审计", Some(op_id.clone()),
                    json!({"actor": actor_sub, "journal_task_id": journal.task_id, "plan_id": journal.plan_id,
                        "inventory_hash": inv_hash, "expires_at_ms": req.expires_at_ms, "action": "accept"})).await?;
                audit_app.mod_operations().native.clear(&crate::api_mods::context_from_instance(stored)).await
                    .map_err(|e| AppError::Invalid(e.to_string()))?;
                if *cancel.borrow() { return Err(AppError::Conflict("恢复操作已取消，提交日志保留".into())); }
                storage::clear_commit_journal_with_root(pinned_ref).map_err(AppError::Invalid)?;
                let retained: Vec<String> = physical.into_keys().collect();
                audit_app.finish_scan_log(&audit_id, &op_id, &[format!("恢复完成：保留 {} 个文件，未删除任何模组文件", retained.len())]).await?;
                audit_app.record_mod_event(&audit_id, "mod_recovery_confirmed", "已接受未完成提交的现状", Some(op_id),
                    json!({"action":"accept", "retained_files": retained, "removed_files": []})).await?;
                Ok(RecoveryConfirmResponse { action_taken: "accept".into(), cleared_journal: true, retained_files: retained, removed_files: Vec::new() })
            }).await.map_err(|e: AppError| e.to_string());
            job.update(|t| {
                t.finished_ms = Some(now_ms());
                match &outcome {
                    Ok(_) => { t.status = TaskStatus::Succeeded; t.phase = "recovered".into(); t.completed = 1; }
                    Err(error) => { t.status = TaskStatus::Failed; t.phase = "failed".into(); t.error = Some(error.clone()); }
                }
            });
            outcome
        }).await.map_err(|e| format!("恢复工作线程退出: {e}"))?
    }

    // -----------------------------------------------------------------------
    // Community Prepare
    // -----------------------------------------------------------------------

    // The HTTP prepare endpoint rejects this retired flow; keep its regression harness.
    #[cfg(test)]
    pub async fn start_community_prepare(
        self: &Arc<Self>,
        instance_id: &str,
        req: PrepareRequest,
        actor_sub: Option<String>,
    ) -> Result<Task, String> {
        let app = self.app()?;
        let _admission = app.mod_edit_lease(instance_id).await.map_err(|e| e.to_string())?;
        if app.is_closing() {
            return Err("应用正在关闭，拒绝新任务".into());
        }
        self.initialize(&app, instance_id).await?;
        self.expire_plans();
        let plan_lock = self.plan_lock(instance_id);
        let _plan_guard = plan_lock.lock().await;
        if self.busy(instance_id) { return Err("实例仍有任务或选项校验正在排空".into()); }
        let root = app.pin_mod_write_instance(instance_id).await.map_err(|e| e.to_string())?;
        if storage::pending_commit_with_root(&root)? { return Err("实例存在未决提交".into()); }
        storage::prune_plans_with_root(&root, now_ms())?;

        let task_id = crate::mod_operations::operation_id("modadd");
        let initial_task = Task {
            community_failure: None,
            batch_id: None,
            id: task_id.clone(),
            instance_id: instance_id.to_string(),
            kind: TaskKind::CommunityPrepare,
            status: TaskStatus::Queued,
            phase: "queued".into(),
            started_ms: now_ms(),
            finished_ms: None,
            current_file: None,
            total: 0,
            completed: 0,
            cancel_requested: false,
            error: None,
            log_id: task_id.clone(),
            plan_id: None,
            plan: None,
            changed_files: None,
            refresh_error: None,
        };

        let permit = self.semaphore.clone().try_acquire_owned().map_err(|_| "新增任务达到全局并发上限".to_string())?;
        let job = ActiveJob::new(initial_task.clone());

        {
            let mut instances = self.instances.lock().unwrap();
            if self.closing.load(std::sync::atomic::Ordering::SeqCst) || app.is_closing() { return Err("服务正在关闭".into()); }
            let slot = instances.entry(instance_id.to_string()).or_default();
            if slot.plan_staging.len() >= MAX_RECENT_TASKS { return Err("待确认计划达到上限".into()); }
            if slot.active_job.is_some() {
                return Err("该实例当前已有模组新增任务正在进行或清理".into());
            }
            slot.active_job = Some(job.clone());
        }

        let admission = Admission { svc: Arc::clone(self), job: job.clone(), staging: None, permit: Some(permit), root };

        let app_clone = Arc::clone(&app);
        let inst_id = instance_id.to_string();
        let t_id = task_id.clone();
        let cancel_rx = job.cancel_rx.clone();
        let job_updater = Arc::clone(&job);

        tokio::spawn(async move {
            let admission = admission;
            let updater = Arc::new(move |f: Box<dyn FnOnce(&mut Task) + Send>| {
                job_updater.update(f);
            });

            let plan_res = run_community_prepare(
                app_clone.clone(),
                inst_id.clone(),
                t_id.clone(),
                req,
                actor_sub,
                cancel_rx,
                updater,
                &admission.root,
            )
            .await;

            let result = plan_res.and_then(|(plan, staging)| admission.svc.retain_plan(&job, &plan, staging));
            if let Err(error) = result { job.update(|t| { t.status = TaskStatus::Failed; t.error = Some(error); t.finished_ms = Some(now_ms()); }); }
        });

        Ok(initial_task)
    }

    // -----------------------------------------------------------------------
    // Upload Slot Reservation (FIRST before streaming body)
    // -----------------------------------------------------------------------

    pub async fn reserve_upload_slot(
        self: &Arc<Self>,
        instance_id: &str,
    ) -> Result<(Task, Admission), String> {
        let app = self.app()?;
        let _admission = app.mod_edit_lease(instance_id).await.map_err(|e| e.to_string())?;
        if app.is_closing() {
            return Err("应用正在关闭，拒绝新任务".into());
        }
        self.initialize(&app, instance_id).await?;
        self.expire_plans();
        let plan_lock = self.plan_lock(instance_id);
        let _plan_guard = plan_lock.lock().await;
        if self.busy(instance_id) { return Err("实例仍有任务或选项校验正在排空".into()); }
        let root = app.pin_mod_write_instance(instance_id).await.map_err(|e| e.to_string())?;
        if storage::pending_commit_with_root(&root)? { return Err("实例存在未决提交".into()); }

        let permit = self
            .semaphore
            .clone()
            .try_acquire_owned()
            .map_err(|_| "新增模组并发任务达到全局上限 (4)，请稍后重试".to_string())?;

        let task_id = crate::mod_operations::operation_id("modupload");
        let initial_task = Task {
            community_failure: None,
            batch_id: None,
            id: task_id.clone(),
            instance_id: instance_id.to_string(),
            kind: TaskKind::UploadInspect,
            status: TaskStatus::Running,
            phase: "receiving_upload".into(),
            started_ms: now_ms(),
            finished_ms: None,
            current_file: None,
            total: 1,
            completed: 0,
            cancel_requested: false,
            error: None,
            log_id: task_id.clone(),
            plan_id: None,
            plan: None,
            changed_files: None,
            refresh_error: None,
        };

        let job = ActiveJob::new(initial_task.clone());

        {
            let mut instances = self.instances.lock().unwrap();
            if self.closing.load(std::sync::atomic::Ordering::SeqCst) || app.is_closing() { return Err("服务正在关闭".into()); }
            let slot = instances.entry(instance_id.to_string()).or_default();
            if slot.active_job.is_some() {
                return Err("该实例当前已有模组新增任务正在进行或清理".into());
            }
            if slot.plan_staging.len() >= MAX_RECENT_TASKS {
                return Err("待确认上传计划达到上限，请等待过期".into());
            }
            slot.active_job = Some(job.clone());
        }

        let mut admission = Admission {
            svc: Arc::clone(self), job, staging: None, permit: Some(permit), root,
        };
        admission.staging = Some(StagingDir::create_with_root(
            &admission.root, &task_id, MAX_SINGLE_FILE_BYTES,
        )?);
        Ok((initial_task, admission))
    }


    pub fn launch_upload_inspect(
        self: &Arc<Self>,
        mut admission: Admission,
        file_name: String,
        size_bytes: u64,
        sha1: String,
        sha512: String,
        actor_sub: Option<String>,
    ) {
        let app_res = self.app();
        tokio::spawn(async move {
            let job = Arc::clone(&admission.job);
            let task = job.view();
            let Ok(app) = app_res else { return };
            if let Some(actor)=actor_sub.as_deref() {
                if admission.svc.ensure_local_operation(&admission,actor).await.is_err() {
                    job.update(|t|{t.status=TaskStatus::Failed;t.phase="history_unavailable".into();t.error=Some("本地上传历史不可用，未执行校验或安装".into());t.finished_ms=Some(now_ms());}); return;
                }
            }
            let updater = Arc::new({
                let j = Arc::clone(&job);
                move |f: Box<dyn FnOnce(&mut Task) + Send>| { j.update(f); }
            });
            let staging = admission.staging.take().expect("admitted upload staging");
            let result = run_upload_inspect(
                app, task.instance_id.clone(), task.id.clone(), file_name, staging,
                size_bytes, sha1, sha512, actor_sub, job.cancel_rx(), updater,
                &admission.root,
            ).await;
            match result {
                Ok((plan, staging)) => {
                    if let Err(error) = admission.svc.retain_plan(&job, &plan, staging) {
                        job.update(|t| { t.status = TaskStatus::Failed; t.error = Some(error); });
                    }
                }
                Err((error, staging)) => {
                    drop(staging);
                    job.update(|t| {
                        t.status = if t.cancel_requested { TaskStatus::Cancelled } else { TaskStatus::Failed };
                        t.phase = "failed".into();
                        t.finished_ms = Some(now_ms());
                        t.error = Some(error);
                    });
                }
            }
            // Admission drops last, including on unwind: cleanup precedes drained.
        });
    }

    // -----------------------------------------------------------------------
    // Plan Selection Re-computation
    // -----------------------------------------------------------------------

    pub async fn select_plan(
        &self,
        instance_id: &str,
        plan_id: &str,
        include_dependencies: bool,
        actor_sub: Option<String>,
    ) -> Result<Plan, String> {
        let app = self.app()?;
        let _admission = app.mod_edit_lease(instance_id).await.map_err(|e| e.to_string())?;
        let instance = app.get(instance_id).await.map_err(|e| e.to_string())?;

        // Plan lock serialization to prevent race with commit_plan
        let plan_lock = self.plan_lock(instance_id);
        let _plan_guard = plan_lock.lock().await;
        if self.busy(instance_id) { return Err("实例仍有任务或选项校验正在排空".into()); }

        let root = app.pin_mod_write_instance(instance_id).await.map_err(|e| e.to_string())?;
        let dir = storage::StorageDir::open_with_root(&root, false).map_err(|e| e.to_string())?
            .ok_or_else(|| "计划不存在".to_string())?;
        let mut internal: super::types::InternalPlan = dir.read_json(&format!("plan-{plan_id}.json"), 512 * 1024)
            .map_err(|e| e.to_string())?.ok_or_else(|| "计划不存在或已过期".to_string())?;
        Self::check_plan_identity(&internal, instance_id, &instance.metadata.created_at, &root)?;
        if internal.plan.plan_id != plan_id { return Err("计划标识不匹配".into()); }

        if internal.plan.expires_at_ms <= now_ms() {
            return Err("计划已过期，请重新准备".into());
        }
        if internal.committed {
            return Err("计划已提交执行，不可再次修改选项".into());
        }
        if internal.actor_sub != actor_sub {
            return Err("只有计划创建者可以修改该计划选项".into());
        }

        if internal.source_batch_id.is_some() {
            return Err("此计划的主模组和必需闭包已冻结，不能通过旧选项接口修改；请创建新的选择批次".into());
        }
        let staging = {
            let instances = self.instances.lock().unwrap();
            let slot = instances.get(instance_id).ok_or("暂存会话已失效，请重新准备")?;
            if slot.active_job.is_some() { return Err("实例任务仍在排空，请稍后重试".into()); }
            Arc::clone(&slot.plan_staging.get(plan_id).ok_or("计划未持有暂存租约，请重新准备")?.1)
        };
        if include_dependencies && internal.plan.dependencies.iter().any(|dep| dep.required && dep.state == "missing"
            && dep.file.as_ref().is_some_and(|file| !internal.artifacts.iter().any(|a| &a.file_name == file))) {
            return Err("此计划未暂存所需依赖候选，请重新 prepare；不会按模组 ID 猜测平台下载来源".into());
        }
        let (current, records, physical) = super::community::verified_snapshot(&app, instance_id, &root).await?;
        if physical != internal.physical_hashes { return Err("物理模组清单已变化，请重新准备".into()); }
        Self::check_plan_identity(&internal, instance_id, &current.metadata.created_at, &root)?;
        if super::community::environment_fingerprint(&current, &root)? != internal.environment_fingerprint {
            return Err("运行环境已变化，请重新 prepare".into());
        }
        internal.plan.include_dependencies = include_dependencies;
        let selected = super::community::selected_artifacts(&internal);
        let validation_job = ActiveJob::new(Task {
            community_failure: None,
            batch_id: None,
            id: crate::mod_operations::operation_id("modselect"), instance_id: instance_id.into(), kind: TaskKind::CommunityPrepare,
            status: TaskStatus::Running, phase: "validating_selection".into(), started_ms: now_ms(), finished_ms: None,
            current_file: None, total: selected.len(), completed: 0, cancel_requested: false, error: None, log_id: String::new(),
            plan_id: Some(plan_id.into()), plan: None, changed_files: None, refresh_error: None,
        });
        let drain = ValidationDrain(validation_job.clone());
        {
            let mut draining = self.draining_jobs.lock().unwrap();
            if self.closing.load(std::sync::atomic::Ordering::SeqCst) { return Err("服务正在关闭".into()); }
            draining.retain(|j| !*j.drained_rx.borrow());
            draining.push(validation_job.clone());
        }
        let descriptor = staging.descriptor().map_err(|e| e.to_string())?;
        let results = super::community::validate_staged(root.try_clone().map_err(|e| e.to_string())?, descriptor, selected, current, records, internal.environment_fingerprint.clone(), (staging, drain)).await?;
        if *validation_job.cancel_rx.borrow() { return Err("选项校验已取消".into()); }
        super::community::apply_validation(&mut internal, &results);
        internal.plan.confirmation_token = secure_random_token();
        // Cancellation/expiry/forget may remove the lease while inspection is awaiting.
        // Keep the slot lock through persistence so no removed plan is resurrected.
        let instances = self.instances.lock().unwrap();
        let slot = instances.get(instance_id).ok_or("实例已遗忘，请重新准备")?;
        if self.closing.load(std::sync::atomic::Ordering::SeqCst) || slot.active_job.is_some()
            || !slot.plan_staging.contains_key(plan_id) || internal.plan.expires_at_ms <= now_ms() {
            return Err("计划暂存租约已失效或实例繁忙".into());
        }
        dir.write_json(&format!("plan-{plan_id}.json"), &internal, 512 * 1024).map_err(|e| e.to_string())?;

        Ok(internal.plan)
    }

    // -----------------------------------------------------------------------
    // Commit & Execution
    // -----------------------------------------------------------------------

    pub async fn commit_plan(
        self: &Arc<Self>,
        instance_id: &str,
        req: CommitRequest,
        actor_sub: Option<String>,
    ) -> Result<Task, String> {
        let app = self.app()?;
        let _admission = app.mod_edit_lease(instance_id).await.map_err(|e| e.to_string())?;
        if app.is_closing() {
            return Err("应用正在关闭，拒绝新任务".into());
        }
        self.initialize(&app, instance_id).await?;
        self.expire_plans();
        let instance = app.get(instance_id).await.map_err(|e| e.to_string())?;

        // Fail-closed check: verify no interrupted commit is pending
        if storage::pending_commit(&instance.metadata.instance_dir)? {
            return Err("检测到上次安装提交中断未完成，请先处理未决提交".into());
        }

        // Plan lock serialization to prevent race with select_plan
        let plan_lock = self.plan_lock(instance_id);
        let _plan_guard = plan_lock.lock().await;

        let root = app.pin_mod_write_instance(instance_id).await.map_err(|e| e.to_string())?;
        if storage::pending_commit_with_root(&root)? { return Err("实例存在未决提交".into()); }
        use std::os::unix::fs::MetadataExt;
        let meta = root.metadata().map_err(|e| e.to_string())?;
        let commit_key = serde_json::to_string(&(instance_id, meta.dev(), meta.ino(), &instance.metadata.created_at, &actor_sub, &req.plan_id, &req.confirmation_token)).map_err(|e| e.to_string())?;
        let dir = storage::StorageDir::open_with_root(&root, false).map_err(|e| e.to_string())?
            .ok_or_else(|| "计划不存在".to_string())?;

        let replay_id = self.commits.lock().unwrap().get(&commit_key).cloned();
        if let Some(task_id) = replay_id {
            let active = self.instances.lock().unwrap().get(instance_id)
                .and_then(|s| s.active_job.as_ref()).map(|j| j.public_view());
            if let Some(mut task) = active.filter(|t| t.id == task_id && t.instance_id == instance_id) { task.plan = None; return Ok(task); }
            if let Some(mut task) = dir.read_json::<Task>(&format!("{task_id}.json"), 128 * 1024).map_err(|e| e.to_string())? {
                if task.id != task_id || task.instance_id != instance_id { return Err("任务归属不匹配".into()); }
                task.plan = None;
                return Ok(task);
            }
        }

        if self.busy(instance_id) { return Err("实例仍有任务或选项校验正在排空".into()); }
        {
            let instances = self.instances.lock().unwrap();
            if let Some(slot) = instances.get(instance_id) {
                if slot.active_job.is_some() {
                    return Err("该实例当前已有模组新增任务正在进行或清理".into());
                }
            }
        }

        let mut internal: super::types::InternalPlan = dir.read_json(&format!("plan-{}.json", req.plan_id), 512 * 1024)
            .map_err(|e| e.to_string())?.ok_or_else(|| "计划不存在或已过期".to_string())?;
        Self::check_plan_identity(&internal, instance_id, &instance.metadata.created_at, &root)?;
        if super::community::environment_fingerprint(&instance, &root)? != internal.environment_fingerprint {
            return Err("运行环境已变化，请重新 prepare".into());
        }
        if internal.plan.plan_id != req.plan_id { return Err("计划标识不匹配".into()); }

        if internal.plan.confirmation_token != req.confirmation_token {
            return Err("确认令牌不匹配或已失效，请重新核对计划".into());
        }
        if internal.actor_sub != actor_sub {
            return Err("只有计划创建者可以提交安装该计划".into());
        }
        if internal.plan.expires_at_ms <= now_ms() {
            return Err("计划已过期，请重新准备".into());
        }
        if internal.committed {
            return Err("计划已提交，不可重复发布".into());
        }
        if !internal.plan.blockers.is_empty() {
            return Err(format!(
                "计划存在阻断项，无法执行提交: {}",
                internal.plan.blockers.join("; ")
            ));
        }

        if let Some(expected) = &internal.squaremap_config_revision {
            // Keep the staging lease and offer a fresh confirmation after an edit.
            let current = app.mod_files_write(instance_id, &root, |_| async {
                Ok::<_, AppError>(super::terrain::preview(&root))
            }).await.map_err(|e| e.to_string())?;
            if !current.as_ref().is_ok_and(|p| &p.revision == expected) {
                match current {
                    Ok(p) => { internal.plan.squaremap_config = Some(p.view); internal.squaremap_config_revision = Some(p.revision); }
                    Err(reason) => {
                        internal.plan.blockers.push(format!("squaremap/config.yml：{reason}"));
                        internal.plan.squaremap_config = Some(super::terrain::blocked_view(&reason));
                        internal.squaremap_config_revision = None;
                    }
                }
                internal.plan.confirmation_token = super::types::secure_random_token();
                dir.write_json(&format!("plan-{}.json", req.plan_id), &internal, 512 * 1024).map_err(|e| e.to_string())?;
                return Err("地图配置已变化，请刷新并重新确认".into());
            }
        }
        for risk in &internal.plan.risks {
            if !req.acknowledge_risks.contains(&risk.code) {
                return Err(format!("存在未确认的风险 ({})：{}", risk.code, risk.message));
            }
        }

        let permit = self.semaphore.clone().try_acquire_owned().map_err(|_| "新增任务达到全局并发上限".to_string())?;
        let task_id = crate::mod_operations::operation_id("modinstall");
        let initial_task = Task {
            community_failure: None,
            batch_id: internal.source_batch_id.clone(),
            id: task_id.clone(), instance_id: instance_id.to_string(), kind: TaskKind::Install,
            status: TaskStatus::Queued, phase: "queued".into(), started_ms: now_ms(),
            finished_ms: None, current_file: None, total: internal.artifacts.len(), completed: 0,
            cancel_requested: false, error: None, log_id: task_id.clone(),
            plan_id: Some(internal.plan.plan_id.clone()), plan: None,
            changed_files: None, refresh_error: None,
        };
        let job = ActiveJob::new(initial_task.clone());
        if let Some(actor)=actor_sub.as_deref() { job.status_owner(actor); }
        {
            let mut instances = self.instances.lock().unwrap();
            if self.closing.load(std::sync::atomic::Ordering::SeqCst) || app.is_closing() {
                return Err("服务正在关闭".into());
            }
            let slot = instances.entry(instance_id.to_string()).or_default();
            if slot.active_job.is_some() { return Err("实例已有活动任务".into()); }
            slot.active_job = Some(job.clone());
        }
        let mut admission = Admission {
            svc: Arc::clone(self), job: job.clone(), staging: None, permit: Some(permit), root,
        };
        {
            let mut instances = self.instances.lock().unwrap();
            let slot = instances.get_mut(instance_id).ok_or_else(|| "实例槽位已失效".to_string())?;
            if !slot.active_job.as_ref().is_some_and(|j| Arc::ptr_eq(j, &job)) {
                return Err("实例任务身份已变化".into());
            }
            let (expiry, lease) = slot.plan_staging.remove(&req.plan_id).ok_or_else(|| "准备期暂存会话已失效，请重新准备".to_string())?;
            admission.staging = Some(match Arc::try_unwrap(lease) {
                Ok(staging) => staging,
                Err(lease) => {
                    slot.plan_staging.insert(req.plan_id.clone(), (expiry, lease));
                    return Err("暂存文件仍在校验排空，请稍后重试".into());
                }
            });
        }
        internal.committed = true;
        internal.execution_task_id = Some(task_id.clone());
        if let Err(e) = dir.write_json(&format!("plan-{}.json", req.plan_id), &internal, 512 * 1024) {
            let mut instances = self.instances.lock().unwrap();
            if let Some(slot) = instances.get_mut(instance_id) {
                if slot.active_job.as_ref().is_some_and(|j| Arc::ptr_eq(j, &job)) {
                    if let Some(staging) = admission.staging.take() {
                        slot.plan_staging.insert(req.plan_id.clone(), (internal.plan.expires_at_ms, Arc::new(staging)));
                    }
                }
            }
            return Err(e.to_string());
        }
        self.batch_submitted(&internal, &admission.root)?;
        self.commits.lock().unwrap().insert(commit_key, task_id.clone());
        let local_source=match self.local_submitted(&internal,&admission.root) {
            Ok(source)=>source,Err(_)=>{
                job.update(|t|{t.status=TaskStatus::Failed;t.phase="history_unavailable".into();t.error=Some("本地安装来源绑定不可用，未执行发布".into());t.finished_ms=Some(now_ms());});
                drop(admission); return Ok(job.public_view());
            }
        };
        let app_clone = Arc::clone(&app);
        let inst_id = instance_id.to_string();
        let t_id = task_id.clone();
        let cancel_rx = job.cancel_rx.clone();
        let job_updater = Arc::clone(&job);

        tokio::spawn(async move {
            let mut admission = admission;
            if let Some(source)=local_source {
                if let Some(binding)=admission.svc.local_binding(&source) {
                    if admission.svc.update_local(&binding).await.is_err() {
                        job.update(|t|{t.status=TaskStatus::Failed;t.phase="history_unavailable".into();t.error=Some("本地安装历史不可用，未执行发布".into());t.finished_ms=Some(now_ms());}); return;
                    }
                }
            }
            let updater = Arc::new(move |f: Box<dyn FnOnce(&mut Task) + Send>| {
                job_updater.update(f);
            });

            let result = run_community_install(
                app_clone.clone(),
                inst_id.clone(),
                t_id.clone(),
                internal,
                admission.staging.take(),
                cancel_rx,
                updater,
                &admission.root,
                req.acknowledge_risks,
            )
            .await;

            if let Err(error) = result { job.update(|t| {
                if t.status.active() { t.status = TaskStatus::Failed; t.error = Some(error); t.finished_ms = Some(now_ms()); }
            }); }
        });

        Ok(initial_task)
    }

    // -----------------------------------------------------------------------
    // Querying & Task Controls
    // -----------------------------------------------------------------------

    // Production task projections require an actor; these unscoped views are fixtures.
    #[cfg(test)]
    pub fn get_task(&self, instance_id: &str, task_id: &str, instance_dir: &Path) -> Option<Task> {
        self.task_view(instance_id, task_id, instance_dir, None)
    }

    #[cfg(test)]
    pub fn list_tasks(&self, instance_id: &str, instance_dir: &Path) -> Vec<TaskSummary> {
        self.task_list_view(instance_id, instance_dir, None)
    }

    pub fn cancel_task(&self, instance_id: &str, task_id: &str) -> Result<Task, String> {
        let mut instances = self.instances.lock().unwrap();
        let slot = instances.get_mut(instance_id).ok_or_else(|| "操作不存在".to_string())?;
        if let Some(active) = &slot.active_job {
            if active.view().id == task_id { active.cancel(); let view=active.public_view(); drop(instances); self.note_local_cancel(task_id); return Ok(view); }
        }
        let plan_id = slot.plan_staging.iter().find(|(_, (_, lease))| lease.task_id() == task_id)
            .map(|(id, _)| id.clone()).ok_or_else(|| "操作不存在或已结束".to_string())?;
        drop(slot.plan_staging.remove(&plan_id));
        let summary = slot.recent.iter_mut().find(|t| t.id == task_id)
            .ok_or_else(|| "任务记录不存在".to_string())?;
        summary.cancel_requested = true;
        // Cancelling an unconsumed plan does not rewrite successful preparation
        // history into a failed/cancelled execution. Projection revokes readiness.
        summary.phase = "plan_cancelled".into();
        let task=Task {
            community_failure: summary.community_failure.clone(),
            batch_id: summary.batch_id.clone(),
            id: summary.id.clone(), instance_id: summary.instance_id.clone(), kind: summary.kind,
            status: summary.status, phase: summary.phase.clone(), started_ms: summary.started_ms,
            finished_ms: summary.finished_ms, current_file: summary.current_file.clone(),
            total: summary.total, completed: summary.completed, cancel_requested: true,
            error: summary.error.clone(), log_id: summary.log_id.clone(), plan_id: summary.plan_id.clone(),
            plan: None, changed_files: summary.changed_files.clone(), refresh_error: summary.refresh_error.clone(),
        };
        drop(instances); self.note_local_cancel(task_id); Ok(task)
    }

    // -----------------------------------------------------------------------
    // Lifecycle Hooks (forget / shutdown)
    // -----------------------------------------------------------------------

    /// Synchronous cancellation and unconfirmed plan removal for instance deletion.
    ///
    /// MUST NOT `.await` drain because the caller may already hold the application gate.
    /// Retains active jobs in `draining_jobs` so `shutdown()` will still await their completion!
    pub fn forget(&self, id: &str) {
        self.forget_batches(Some(id));
        let mut instances = self.instances.lock().unwrap();
        if let Some(mut slot) = instances.remove(id) {
            if let Some(active) = slot.active_job.take() {
                active.cancel();
                let mut draining = self.draining_jobs.lock().unwrap();
                draining.retain(|job| !*job.drained_rx.borrow());
                draining.push(active);
            }
            slot.plan_staging.clear();
        }
        let mut commits = self.commits.lock().unwrap();
        commits.retain(|k, _| serde_json::from_str::<serde_json::Value>(k).ok().and_then(|v| v.get(0).and_then(|v| v.as_str()).map(|s| s != id)).unwrap_or(false));
    }

    /// Asynchronous cancellation and idle drain for application shutdown.
    ///
    /// Cancels all active tasks (including forgotten draining tasks) and awaits their termination.
    pub async fn shutdown(&self) {
        self.closing.store(true, std::sync::atomic::Ordering::SeqCst);
        self.forget_batches(None);
        let jobs: Vec<Arc<ActiveJob>> = {
            let mut instances = self.instances.lock().unwrap();
            let mut all_jobs: Vec<Arc<ActiveJob>> = instances
                .values_mut()
                .filter_map(|s| {
                    s.plan_staging.clear();
                    s.active_job.clone()
                })
                .collect();
            let draining = self.draining_jobs.lock().unwrap();
            all_jobs.extend(draining.iter().cloned());
            all_jobs
        };

        for job in &jobs {
            job.cancel();
        }

        for job in jobs {
            let mut rx = job.drained_rx.clone();
            let _ = rx.wait_for(|drained| *drained).await;
        }
        self.draining_jobs.lock().unwrap().retain(|job| !*job.drained_rx.borrow());
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    #[tokio::test]
    async fn validator_capacity_rejects_at_two_permits_and_accepts_after_release() {
        use super::super::community::{environment_fingerprint, lock_validation_fixture, validate_staged, validator_capacity};
        use sha2::Digest;
        let _fixture = lock_validation_fixture().await;
        let (app, _temp) = super::super::tests::application_fixture(crate::modpack::ModLoaderType::Fabric).await;
        let instance = app.get("instance").await.unwrap();
        let staging = StagingDir::create(&instance.metadata.instance_dir, "validator-capacity", 4096).unwrap();
        let bytes = fabric_jar(json!({"schemaVersion":1,"id":"capacity_fixture","version":"1"}));
        std::fs::write(staging.file_path("capacity.jar"), &bytes).unwrap();
        let artifact = super::super::types::InternalArtifact {
            file_name: "capacity.jar".into(), download_url: None, size_bytes: bytes.len() as u64,
            sha1: Some(format!("{:x}", sha1::Sha1::digest(&bytes))), sha512: Some(format!("{:x}", sha2::Sha512::digest(&bytes))),
            is_dependency: false, relation: None, staged_path: Some(staging.file_path("capacity.jar")),
        };
        let root = app.pin_mod_write_instance("instance").await.unwrap();
        let environment = environment_fingerprint(&instance, &root).unwrap();
        let capacity = validator_capacity();
        assert_eq!(capacity.available_permits(), 2);
        let occupied = capacity.clone().try_acquire_many_owned(2).unwrap();
        assert_eq!(validator_capacity().available_permits(), 0);
        let rejected = validate_staged(root.try_clone().unwrap(), staging.descriptor().unwrap(), vec![artifact.clone()], instance.clone(), vec![], environment.clone(), ()).await;
        assert_eq!(rejected.unwrap_err(), "JAR 校验繁忙，请稍后重试");
        assert_eq!(capacity.available_permits(), 0, "rejection must not release another owner's permits");
        drop(occupied);
        assert_eq!(capacity.available_permits(), 2);
        let accepted = validate_staged(root.try_clone().unwrap(), staging.descriptor().unwrap(), vec![artifact], instance, vec![], environment, ()).await.unwrap();
        assert_eq!(accepted.len(), 1);
        assert!(accepted[0].blockers.is_empty(), "{:?}", accepted[0].blockers);
        assert_eq!(capacity.available_permits(), 2, "completed validation must return its permit");
        drop(staging);
        app.shutdown().await.unwrap();
    }

    async fn assert_real_publication_journal_failure(nth_write: usize, expected_changed: usize) {
        use std::os::unix::fs::MetadataExt;
        use sha2::Digest;
        let _fixture = super::super::community::lock_validation_fixture().await;
        let files = vec![("first.jar", fabric_jar(json!({"schemaVersion":1,"id":"first","version":"1"}))),
            ("second.jar", fabric_jar(json!({"schemaVersion":1,"id":"second","version":"1"})))];
        let (app, _temp, plan) = prepared_fixture(crate::modpack::ModLoaderType::Fabric, files.clone(), true).await;
        for provider in ["mods_modrinth_enabled", "mods_curseforge_enabled"] {
            app.config_store().set("fetcher", provider, crate::config::ConfigValue::Boolean(false)).await.unwrap();
        }
        let instance = app.get("instance").await.unwrap();
        let root = instance.metadata.instance_dir.clone();
        // Make path validation genuinely pass, so preflight must reach the
        // pending-publication gate, not fail on an unrelated missing entrypoint.
        std::fs::write(root.join("server.jar"), b"not executed in this test").unwrap();
        // The launch args were bound before preparation; changing them here must invalidate the token.
        let svc = app.mod_operations().additions.clone();
        let request = CommitRequest { plan_id:plan.plan_id, confirmation_token:plan.confirmation_token, acknowledge_risks:vec![] };
        let task = svc.commit_plan("instance",request,Some("owner".into())).await.unwrap();
        // These tests explicitly use a current-thread runtime. commit_plan's
        // final spawn cannot poll its worker before this synchronous registration.
        let fault = storage::journal_write_fault::fail_on_write(&task.id,nth_write);
        let prepared = svc.get_task("instance", "fixture-prepare", &root).unwrap();
        assert_eq!(prepared.status, TaskStatus::Succeeded);
        assert_eq!(prepared.phase, "plan_submitted");
        assert!(prepared.plan.is_none());
        assert!(task.status.active() && task.plan.is_none(), "consumption is visible before execution polls");
        assert_eq!(svc.list_tasks("instance", &root).into_iter().find(|t| t.id == "fixture-prepare").unwrap().phase, "plan_submitted");
        let done = wait_for_task(&svc,&task.id,&root).await;
        assert!(fault.triggered(), "must execute the selected real journal write");
        assert_eq!(done.status,TaskStatus::Failed);
        assert!(done.plan.is_none());
        let prepared = svc.get_task("instance", "fixture-prepare", &root).unwrap();
        assert_eq!(prepared.phase, "plan_submitted", "failed/partial execution never resurrects confirmation");
        assert_eq!(prepared.status, TaskStatus::Succeeded);
        assert!(prepared.plan.is_none());
        assert!(done.error.as_deref().is_some_and(|error| error.contains("injected journal write failure")),"{:?}",done.error);
        let expected: Vec<String> = files.iter().take(expected_changed).map(|(name,_)| (*name).into()).collect();
        assert_eq!(done.changed_files.as_ref().unwrap(),&expected);
        let pinned = app.pin_mod_write_instance("instance").await.unwrap();
        let physical = super::super::inventory::at_root(&pinned).unwrap();
        assert_eq!(physical.len(),expected_changed);
        for (index,(name,bytes)) in files.iter().enumerate() {
            if index < expected_changed {
                assert_eq!(std::fs::read(root.join("mods").join(name)).unwrap(),*bytes);
                assert_eq!(physical.get(*name).unwrap(),&format!("{:x}",sha2::Sha512::digest(bytes)));
                assert_eq!(std::fs::metadata(root.join("mods").join(name)).unwrap().nlink(),1);
            } else { assert!(!root.join("mods").join(name).exists()); }
        }
        assert!(std::fs::read_dir(root.join(".mcs/mod-additions/staging")).unwrap().next().is_none(), "remaining staging must drain without undoing published files");
        if expected_changed == 0 {
            assert!(!storage::pending_commit_with_root(&pinned).unwrap());
            assert!(storage::load_commit_journal(&root).unwrap().is_none());
        } else {
            let journal = storage::load_commit_journal(&root).unwrap().unwrap();
            assert_eq!(journal.task_id,task.id);
            assert_eq!(journal.changed_files,expected);
            assert!(journal.in_progress);
            assert!(storage::pending_commit_with_root(&pinned).unwrap());
            tokio::time::timeout(std::time::Duration::from_secs(10),app.mod_operations().tasks.wait_idle()).await.unwrap();
            let preflight = app.preflight("instance").await.unwrap_err();
            let start = app.start("instance","fixture-actor").await.unwrap_err();
            for error in [preflight,start] {
                assert!(matches!(error,AppError::Conflict(ref message) if message.contains("未完成的模组发布记录")),"wrong safety gate: {error:?}");
            }
            let admission_error = match svc.reserve_upload_slot("instance").await {
                Ok(_) => panic!("pending publication must refuse another upload"), Err(error) => error,
            };
            assert!(admission_error.contains("未决提交") || admission_error.contains("未完成"),"{admission_error}");
            assert!(app.runs("instance").await.unwrap().is_empty());
            assert!(app.get("instance").await.unwrap().metadata.pid.is_none());
            assert!(storage::pending_commit_with_root(&pinned).unwrap(),"failed start/preflight must not clear the journal");
        }
        drop(fault);
        app.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn initial_journal_write_failure_publishes_zero_files() {
        assert_real_publication_journal_failure(1,0).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn journal_failure_after_first_rename_preserves_real_partial_files_and_blocks_start() {
        assert_real_publication_journal_failure(2,1).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn final_complete_journal_failure_preserves_all_published_files_and_pending_gate() {
        assert_real_publication_journal_failure(4,2).await;
    }

    async fn prepared_fixture(loader: crate::modpack::ModLoaderType, files: Vec<(&str, Vec<u8>)>, include: bool)
        -> (Arc<Application>, tempfile::TempDir, Plan) {
        use sha2::Digest;
        use std::os::unix::fs::MetadataExt;
        let (app, temp) = super::super::tests::application_fixture_with_launch(loader,
            vec!["-jar".into(), "server.jar".into()], None).await;
        let svc = app.mod_operations().additions.clone();
        svc.initialize(&app, "instance").await.unwrap();
        let instance = app.get("instance").await.unwrap();
        let root = app.pin_mod_write_instance("instance").await.unwrap();
        let mut admission = admit(&svc, &instance.metadata.instance_dir, "fixture-prepare");
        let staging = admission.staging.take().unwrap();
        let mut artifacts = Vec::new();
        for (index, (name, bytes)) in files.iter().enumerate() {
            std::fs::write(staging.file_path(name), bytes).unwrap();
            artifacts.push(super::super::types::InternalArtifact {
                file_name: (*name).into(), download_url: Some("fixture://must-not-download-at-commit".into()),
                size_bytes: bytes.len() as u64, sha1: Some(format!("{:x}", sha1::Sha1::digest(bytes))),
                sha512: Some(format!("{:x}", sha2::Sha512::digest(bytes))), is_dependency: index != 0,
                relation: (index != 0).then(|| "required".into()), staged_path: Some(staging.file_path(name)),
            });
        }
        let environment = super::super::community::environment_fingerprint(&instance, &root).unwrap();
        let mut internal = super::super::types::InternalPlan {
            squaremap_config_revision: None, source_batch_id: None, source_task_id:None,
            plan: Plan { squaremap_config: None,
                plan_id: "fixture-plan".into(), confirmation_token: secure_random_token(), expires_at_ms: now_ms() + 60_000,
                include_dependencies: include, target_mod: super::super::types::TargetModView {
                    provider: Some("modrinth".into()), project_id: Some("root".into()), version_id: Some("v1".into()),
                    name: "fixture".into(), file_name: artifacts[0].file_name.clone(), size_bytes: artifacts[0].size_bytes,
                    sha512: artifacts[0].sha512.clone(), loader: None, game_versions: vec![],
                },
                install_items: vec![], dependencies: artifacts.iter().skip(1).map(|a| super::super::types::DependencyView {
                    id: a.file_name.clone(), name: None, icon_url: None, version_range: None, relation: "required".into(), required: true,
                    state: "missing".into(), satisfied_by: None, file: Some(a.file_name.clone()), reason: None, will_install: include,
                }).collect(), risks: vec![], warnings: vec![], blockers: vec![],
            },
            artifacts, instance_id: "instance".into(), instance_dev: root.metadata().unwrap().dev(), instance_ino: root.metadata().unwrap().ino(),
            instance_created_at: instance.metadata.created_at.clone(), actor_sub: Some("owner".into()), preparation_blockers: vec![], preparation_risks: vec![],
            environment_fingerprint: environment.clone(), physical_hashes: HashMap::new(), created_at_ms: now_ms(), committed: false, execution_task_id: None,
        };
        let results = super::super::community::validate_staged(root.try_clone().unwrap(), staging.descriptor().unwrap(), super::super::community::selected_artifacts(&internal), instance.clone(), vec![], environment, ()).await.unwrap();
        super::super::community::apply_validation(&mut internal, &results);
        storage::save_plan(&instance.metadata.instance_dir, &internal).unwrap();
        admission.job.update(|t| { t.status = TaskStatus::Succeeded; t.plan_id = Some(internal.plan.plan_id.clone()); t.plan = Some(internal.plan.clone()); });
        svc.retain_plan(&admission.job, &internal.plan, staging).unwrap();
        drop(admission);
        (app, temp, internal.plan)
    }

    fn fabric_jar(json: serde_json::Value) -> Vec<u8> {
        super::super::tests::jar_fixture(&[("fabric.mod.json", &serde_json::to_vec(&json).unwrap())])
    }

    async fn wait_for_task(svc: &Service, id: &str, root: &Path) -> Task {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let task = svc.get_task("instance", id, root).unwrap();
                if !task.status.active() {
                    assert!(!svc.busy("instance"), "a publicly terminal task must already be drained");
                    return task;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.unwrap()
    }

    #[tokio::test]
    async fn community_selected_batch_commit_consumes_staged_lease_without_download() {
        let _fixture = super::super::community::lock_validation_fixture().await;
        use crate::modpack::ModLoaderType;
        let root_jar = fabric_jar(json!({"schemaVersion":1,"id":"consumer","version":"1","depends":{"provider":">=2"}}));
        let dep_jar = fabric_jar(json!({"schemaVersion":1,"id":"provider","version":"2.1.0"}));
        let (app, _temp, plan) = prepared_fixture(ModLoaderType::Fabric, vec![("root.jar", root_jar), ("unrelated-name.jar", dep_jar)], true).await;
        let svc = app.mod_operations().additions.clone();
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        let unselected = svc.select_plan("instance", &plan.plan_id, false, Some("owner".into())).await.unwrap();
        assert_ne!(unselected.confirmation_token, plan.confirmation_token);
        assert_eq!(unselected.install_items.len(), 1);
        assert!(unselected.risks.iter().any(|r| r.code == "required_dependency_not_installed"));
        assert!(!unselected.dependencies[0].will_install);
        let selected = svc.select_plan("instance", &plan.plan_id, true, Some("owner".into())).await.unwrap();
        assert!(!selected.risks.iter().any(|r| r.code.contains("missing_dependency")));
        assert_eq!(selected.install_items.len(), 2);
        let req = CommitRequest { plan_id: selected.plan_id.clone(), confirmation_token: selected.confirmation_token.clone(), acknowledge_risks: selected.risks.iter().map(|r| r.code.clone()).collect() };
        assert!(svc.commit_plan("instance", req.clone(), None).await.is_err());
        assert!(svc.commit_plan("instance", req.clone(), Some("other".into())).await.is_err());
        let task = svc.commit_plan("instance", req.clone(), Some("owner".into())).await.unwrap();
        let root = app.get("instance").await.unwrap().metadata.instance_dir;
        let done = wait_for_task(&svc, &task.id, &root).await;
        assert_eq!(done.status, TaskStatus::Succeeded, "{:?}", done.error);
        assert!(root.join("mods/root.jar").is_file());
        assert!(root.join("mods/unrelated-name.jar").is_file());
        assert_eq!(svc.commit_plan("instance", req, Some("owner".into())).await.unwrap().id, task.id);
        assert!(app.mod_operations().tasks.current("instance", crate::mod_operations::Kind::Diagnose).is_some(), "follow-up diagnosis must be explicitly scheduled");
        let log = std::fs::read_to_string(root.join(".mcs/operations/add").join(format!("{}.log", task.log_id))).unwrap();
        for line in ["已确认安装 2 个文件，正在复核", "已写入：root.jar", "已写入：unrelated-name.jar", "模组安装完成，共写入 2 个文件"] {
            assert_eq!(log.lines().filter(|s| *s == line).count(), 1, "{log}");
        }
        assert!(!log.contains(&selected.confirmation_token));
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn neoforge_publication_does_not_require_language_acknowledgement() {
        let _fixture = super::super::community::lock_validation_fixture().await;
        let toml = b"modLoader=\"javafml\"\nloaderVersion=\"[4,)\"\nlicense=\"MIT\"\n[[mods]]\nmodId=\"fixture\"\nversion=\"1.0\"\n";
        let bytes = super::super::tests::jar_fixture(&[("META-INF/neoforge.mods.toml", toml)]);
        let (app, _temp, plan) = prepared_fixture(crate::modpack::ModLoaderType::NeoForge, vec![("neo.jar", bytes)], true).await;
        let svc = app.mod_operations().additions.clone();
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        assert!(plan.risks.is_empty(), "{:?}", plan.risks);
        let req = CommitRequest { plan_id: plan.plan_id.clone(), confirmation_token: plan.confirmation_token.clone(), acknowledge_risks: vec![] };
        let root = app.get("instance").await.unwrap().metadata.instance_dir;
        let task = svc.commit_plan("instance", req, Some("owner".into())).await.unwrap();
        let done = wait_for_task(&svc, &task.id, &root).await;
        assert_eq!(done.status, TaskStatus::Succeeded, "{:?}", done.error);
        assert!(root.join("mods/neo.jar").is_file());
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn confirmation_binds_launch_settings_but_does_not_probe_argument_file_contents() {
        use super::super::community::environment_fingerprint;
        let (app, _temp) = super::super::tests::application_fixture_with_launch(crate::modpack::ModLoaderType::NeoForge,
            vec!["@server.args".into()], None).await;
        let mut instance = app.get("instance").await.unwrap();
        let root = app.pin_mod_write_instance("instance").await.unwrap();
        let expected = environment_fingerprint(&instance, &root).unwrap();
        std::fs::write(instance.metadata.instance_dir.join("server.args"), "--fml.fmlVersion 99").unwrap();
        assert_eq!(environment_fingerprint(&instance, &root).unwrap(), expected);
        instance.metadata.launch_spec.jvm_args.push("-Xmx2G".into());
        assert_ne!(environment_fingerprint(&instance, &root).unwrap(), expected);
        let other = tempfile::tempdir().unwrap();
        assert!(environment_fingerprint(&instance, &std::fs::File::open(other.path()).unwrap()).is_err());
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn old_confirmation_key_is_rejected_even_with_all_risks_acknowledged() {
        let _fixture = super::super::community::lock_validation_fixture().await;
        let bytes = fabric_jar(json!({"id":"fixture","version":"1","environment":"client"}));
        let (app, _temp, plan) = prepared_fixture(crate::modpack::ModLoaderType::Fabric, vec![("root.jar", bytes)], true).await;
        let root = app.get("instance").await.unwrap().metadata.instance_dir;
        let mut old = storage::load_plan(&root, &plan.plan_id).unwrap().unwrap();
        assert!(old.plan.risks.iter().any(|r| r.code == "client_only_environment"));
        // Persist the pre-removal tuple and risk exactly as an older prepare would.
        let mut key: Vec<serde_json::Value> = serde_json::from_str(&old.environment_fingerprint).unwrap();
        key[4] = json!(app.get("instance").await.unwrap().metadata.launch_spec.java_path);
        key.push(json!("0".repeat(64)));
        old.environment_fingerprint = serde_json::to_string(&key).unwrap();
        old.plan.risks.push(super::super::types::RiskView { code: "loader_language_version_unknown".into(), message: "old risk".into() });
        storage::save_plan(&root, &old).unwrap();
        let req = CommitRequest { plan_id: plan.plan_id, confirmation_token: plan.confirmation_token,
            acknowledge_risks: old.plan.risks.iter().map(|r| r.code.clone()).collect() };
        let err = app.mod_operations().additions.commit_plan("instance", req, Some("owner".into())).await.unwrap_err();
        assert!(err.contains("环境已变化"), "{err}");
        assert!(!root.join("mods/root.jar").exists());
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn environment_change_invalidates_select_and_commit_confirmation() {
        let _fixture = super::super::community::lock_validation_fixture().await;
        let bytes = fabric_jar(json!({"schemaVersion":1,"id":"fixture","version":"1"}));
        let (app, temp, plan) = prepared_fixture(crate::modpack::ModLoaderType::Fabric, vec![("root.jar", bytes)], true).await;
        let svc = app.mod_operations().additions.clone();
        std::fs::write(temp.path().join("java/release"), "JAVA_VERSION=\"17.0.1\"\n").unwrap();
        assert!(svc.select_plan("instance", &plan.plan_id, true, Some("owner".into())).await.is_err());
        let req = CommitRequest { plan_id: plan.plan_id, confirmation_token: plan.confirmation_token, acknowledge_risks: plan.risks.iter().map(|r| r.code.clone()).collect() };
        assert!(svc.commit_plan("instance", req, Some("owner".into())).await.is_err());
        assert!(!temp.path().join("instances/instance/mods/root.jar").exists());
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn platform_required_dependency_omission_needs_ack_even_without_jar_declaration() {
        let _fixture = super::super::community::lock_validation_fixture().await;
        let root_jar = fabric_jar(json!({"schemaVersion":1,"id":"root","version":"1"}));
        let dependency = fabric_jar(json!({"schemaVersion":1,"id":"platform_required","version":"1"}));
        let (app, _temp, plan) = prepared_fixture(crate::modpack::ModLoaderType::Fabric,
            vec![("root.jar", root_jar), ("platform-required.jar", dependency)], true).await;
        for provider in ["mods_modrinth_enabled", "mods_curseforge_enabled"] {
            app.config_store().set("fetcher", provider, crate::config::ConfigValue::Boolean(false)).await.unwrap();
        }
        let svc = app.mod_operations().additions.clone();
        let selected = svc.select_plan("instance", &plan.plan_id, false, Some("owner".into())).await.unwrap();
        assert!(selected.blockers.is_empty());
        assert!(!selected.risks.iter().any(|r| r.code.contains("missing_dependency")), "root JAR deliberately declares no dependency");
        assert!(selected.risks.iter().any(|r| r.code == "required_dependency_not_installed" && r.message.contains("platform-required.jar")));
        let mut request = CommitRequest { plan_id:selected.plan_id, confirmation_token:selected.confirmation_token, acknowledge_risks:vec![] };
        assert!(svc.commit_plan("instance",request.clone(),Some("owner".into())).await.is_err());
        request.acknowledge_risks = vec!["required_dependency_not_installed".into()];
        let task = svc.commit_plan("instance",request,Some("owner".into())).await.unwrap();
        let root = app.get("instance").await.unwrap().metadata.instance_dir;
        let done = wait_for_task(&svc,&task.id,&root).await;
        assert_eq!(done.status,TaskStatus::Succeeded,"{:?}",done.error);
        assert!(root.join("mods/root.jar").exists());
        assert!(!root.join("mods/platform-required.jar").exists());
        let log = std::fs::read_to_string(root.join(format!(".mcs/operations/add/{}.log", task.log_id))).unwrap();
        assert!(log.contains("未选择，跳过：platform-required.jar"));
        assert!(!log.contains("已写入：platform-required.jar"));
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn second_upload_uses_published_diagnosis_not_info_only_sync_cache() {
        let _fixture = super::super::community::lock_validation_fixture().await;
        use sha2::Digest;
        let (app, _temp) = super::super::tests::application_fixture(crate::modpack::ModLoaderType::Fabric).await;
        for provider in ["mods_modrinth_enabled", "mods_curseforge_enabled"] {
            app.config_store().set("fetcher", provider, crate::config::ConfigValue::Boolean(false)).await.unwrap();
        }
        let ops = app.mod_operations();
        let svc = ops.additions.clone();
        let root = app.get("instance").await.unwrap().metadata.instance_dir;
        let files = [("base.jar", fabric_jar(json!({"schemaVersion":1,"id":"base","version":"1.2.3"}))),
            ("consumer.jar", fabric_jar(json!({"schemaVersion":1,"id":"consumer","version":"1","depends":{"base":">=1.2.0"}})))];
        for (index, (name, bytes)) in files.iter().enumerate() {
            let (task, admission) = svc.reserve_upload_slot("instance").await.unwrap();
            std::fs::write(admission.staging.as_ref().unwrap().file_path(name), bytes).unwrap();
            svc.launch_upload_inspect(admission, (*name).into(), bytes.len() as u64,
                format!("{:x}", sha1::Sha1::digest(bytes)), format!("{:x}", sha2::Sha512::digest(bytes)), Some("owner".into()));
            let inspected = wait_for_task(&svc,&task.id,&root).await;
            assert_eq!(inspected.status,TaskStatus::Succeeded,"{:?}",inspected.error);
            let plan = inspected.plan.unwrap();
            assert!(plan.blockers.is_empty(),"{:?}",plan.blockers);
            assert!(plan.risks.iter().all(|r| r.code == "platform_declarations_unknown"),"unexpected risk at upload {index}: {:?}",plan.risks);
            let selected = svc.select_plan("instance", &plan.plan_id, false, Some("owner".into())).await.unwrap();
            assert!(selected.risks.iter().all(|r| r.code == "platform_declarations_unknown"),"{:?}",selected.risks);
            let task = svc.commit_plan("instance",CommitRequest { plan_id:selected.plan_id, confirmation_token:selected.confirmation_token, acknowledge_risks:vec!["platform_declarations_unknown".into()] },Some("owner".into())).await.unwrap();
            let done = wait_for_task(&svc,&task.id,&root).await;
            assert_eq!(done.status,TaskStatus::Succeeded,"{:?}",done.error);
            assert!(done.refresh_error.is_none(),"{:?}",done.refresh_error);
            tokio::time::timeout(std::time::Duration::from_secs(10),ops.tasks.wait_idle()).await.unwrap();
            let diagnosis = ops.tasks.current("instance",crate::mod_operations::Kind::Diagnose).unwrap();
            assert_eq!(diagnosis.status,crate::mod_operations::Status::Succeeded,"{diagnosis:?}");
            let ctx = crate::api_mods::context_from_instance(app.get("instance").await.unwrap());
            let rows = ops.native.records(&ctx).await.unwrap();
            assert!(rows.iter().all(|row| !row.metadata.server_facts_complete));
            let pinned = app.pin_mod_write_instance("instance").await.unwrap();
            let (_, restored, _) = super::super::community::verified_snapshot(&app,"instance",&pinned).await.unwrap();
            assert_eq!(restored.len(),index+1);
            assert!(restored.iter().all(|row| row.metadata.server_facts_complete && row.metadata.server_provided.is_some()));
            assert_eq!(std::fs::read(root.join("mods").join(name)).unwrap(),*bytes);
        }
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn upload_missing_dependency_never_claims_unstaged_download() {
        let _fixture = super::super::community::lock_validation_fixture().await;
        use sha2::Digest;
        let (app, _temp) = super::super::tests::application_fixture(crate::modpack::ModLoaderType::Fabric).await;
        let svc = app.mod_operations().additions.clone();
        let bytes = fabric_jar(json!({"schemaVersion":1,"id":"localmod","version":"1","depends":{"manual_provider":">=2"}}));
        let (task, admission) = svc.reserve_upload_slot("instance").await.unwrap();
        std::fs::write(admission.staging.as_ref().unwrap().file_path("local.jar"), &bytes).unwrap();
        svc.launch_upload_inspect(admission, "local.jar".into(), bytes.len() as u64,
            format!("{:x}", sha1::Sha1::digest(&bytes)), format!("{:x}", sha2::Sha512::digest(&bytes)), Some("owner".into()));
        let root = app.get("instance").await.unwrap().metadata.instance_dir;
        let done = wait_for_task(&svc, &task.id, &root).await;
        assert_eq!(done.status, TaskStatus::Succeeded, "{:?}", done.error);
        let plan = done.plan.unwrap();
        assert!(plan.dependencies.is_empty());
        let selected = svc.select_plan("instance", &plan.plan_id, true, Some("owner".into())).await.unwrap();
        assert!(selected.dependencies.iter().all(|d| !d.will_install && d.file.is_none()));
        assert_eq!(selected.install_items.len(), 1);
        assert!(selected.risks.iter().any(|r| r.code == "platform_declarations_unknown"));
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn same_risk_code_keeps_every_affected_jar_message() {
        let _fixture = super::super::community::lock_validation_fixture().await;
        let one = fabric_jar(json!({"id":"first","version":"1","environment":"client"}));
        let two = fabric_jar(json!({"id":"second","version":"1","environment":"client"}));
        let (app, _temp, plan) = prepared_fixture(crate::modpack::ModLoaderType::Fabric, vec![("first.jar", one), ("second.jar", two)], true).await;
        let risks: Vec<_> = plan.risks.iter().filter(|r| r.code == "client_only_environment").collect();
        assert_eq!(risks.len(), 1);
        assert!(risks[0].message.contains("first.jar"));
        assert!(risks[0].message.contains("second.jar"));
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn selection_blocking_lease_survives_expiry_and_shutdown_waits_for_drain() {
        let temp = tempfile::tempdir().unwrap();
        let svc = Service::new(Weak::new());
        let lease = Arc::new(StagingDir::create(temp.path(), "select-reader", 1024).unwrap());
        let path = temp.path().join(".mcs/mod-additions/staging/select-reader");
        svc.instances.lock().unwrap().entry("instance".into()).or_default().plan_staging
            .insert("plan-reader".into(), (now_ms() - 1, lease.clone()));
        let job = ActiveJob::new(task("select-reader-job"));
        svc.draining_jobs.lock().unwrap().push(job.clone());
        let keep_alive = (lease, ValidationDrain(job.clone()));
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let (started, ready) = tokio::sync::oneshot::channel();
        let worker = tokio::task::spawn_blocking(move || {
            let _keep_alive = keep_alive;
            started.send(()).unwrap();
            wait.recv().unwrap();
        });
        ready.await.unwrap();
        svc.expire_plans();
        assert!(path.exists(), "expired map entry must not free a live parser's lease");
        let shutdown = tokio::spawn({ let svc = svc.clone(); async move { svc.shutdown().await } });
        tokio::task::yield_now().await;
        assert!(!shutdown.is_finished());
        assert!(!*job.drained_rx.borrow());
        release.send(()).unwrap();
        worker.await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), shutdown).await.unwrap().unwrap();
        assert!(!path.exists());
        assert!(*job.drained_rx.borrow());
    }

    #[test]
    fn public_terminal_state_waits_for_real_resource_drain() {
        let temp = tempfile::tempdir().unwrap();
        let svc = Service::new(Weak::new());
        let admission = admit(&svc, temp.path(), "finalizing");
        admission.job.update(|t| { t.status = TaskStatus::Succeeded; t.phase = "plan_ready".into(); t.finished_ms = Some(now_ms()); });
        let public = svc.get_task("instance", "finalizing", temp.path()).unwrap();
        assert_eq!(public.status, TaskStatus::Running);
        assert_eq!(public.phase, "finalizing");
        assert!(svc.busy("instance"));
        assert_eq!(svc.list_tasks("instance", temp.path())[0].status, TaskStatus::Running);
        drop(admission);
        assert!(!svc.busy("instance"));
        assert_eq!(svc.get_task("instance", "finalizing", temp.path()).unwrap().status, TaskStatus::Succeeded);
    }

    fn task(id: &str) -> Task {
        Task {
            community_failure: None,
            batch_id: None,
            id: id.into(), instance_id: "instance".into(), kind: TaskKind::UploadInspect,
            status: TaskStatus::Running, phase: "receiving_upload".into(), started_ms: now_ms(),
            finished_ms: None, current_file: None, total: 1, completed: 0,
            cancel_requested: false, error: None, log_id: id.into(), plan_id: None,
            plan: None, changed_files: None, refresh_error: None,
        }
    }

    #[test]
    fn mods_status_observes_in_memory_progress_cancel_and_drain_without_files() {
        let service=Service::new(Weak::new());
        let job=ActiveJob::new(task("sample")); job.status_owner("owner");
        service.instances.lock().unwrap().entry("instance".into()).or_default().active_job=Some(job.clone());
        let sample=||service.status_inputs("instance","owner").0;
        let before=sample(); job.update(|t|t.completed=1);
        assert_ne!(before,sample()); assert!(service.status_inputs("instance","peer").0.is_none());
        let before=sample();job.cancel();assert_ne!(before,sample());
        service.instances.lock().unwrap().clear(); assert!(sample().is_none());
    }

    fn admit(svc: &Arc<Service>, root: &Path, id: &str) -> Admission {
        let job = ActiveJob::new(task(id));
        svc.instances.lock().unwrap().entry("instance".into()).or_default().active_job = Some(job.clone());
        Admission {
            svc: svc.clone(), job, staging: Some(StagingDir::create(root, id, 1024).unwrap()),
            permit: Some(svc.semaphore.clone().try_acquire_owned().unwrap()),
            root: crate::instance::manager::open_directory_nofollow(root).unwrap(),
        }
    }

    #[tokio::test]
    async fn dropped_request_releases_spool_before_drain() {
        let temp = tempfile::tempdir().unwrap();
        let svc = Service::new(Weak::new());
        let admission = admit(&svc, temp.path(), "disconnect");
        std::fs::write(admission.staging.as_ref().unwrap().file_path("partial.jar"), b"partial").unwrap();
        let path = temp.path().join(".mcs/mod-additions/staging/disconnect");
        let job = admission.job.clone();
        let worker = tokio::spawn(async move {
            let _admission = admission;
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        worker.abort();
        assert!(worker.await.unwrap_err().is_cancelled());
        assert!(*job.drained_rx.borrow());
        assert!(!path.exists());
        assert!(!svc.busy("instance"));
        assert_eq!(svc.semaphore.available_permits(), MAX_GLOBAL_CONCURRENT_TASKS);
        tokio::time::timeout(std::time::Duration::from_secs(1), svc.shutdown()).await.unwrap();
    }

    #[tokio::test]
    async fn shutdown_cancels_slow_multipart_and_waits_for_cleanup() {
        use axum::extract::FromRequest;
        let temp = tempfile::tempdir().unwrap();
        let svc = Service::new(Weak::new());
        let mut jobs = Vec::new();
        let mut workers = Vec::new();
        for index in 0..MAX_GLOBAL_CONCURRENT_TASKS {
            let id = format!("slow-upload-{index}");
            let admission = admit(&svc, temp.path(), &id);
            admission.job.update(|t| t.instance_id = id.clone());
            let slot = svc.instances.lock().unwrap().remove("instance").unwrap();
            svc.instances.lock().unwrap().insert(id, slot);
            jobs.push(admission.job.clone());
            let body = axum::body::Body::from_stream(futures_util::stream::pending::<Result<axum::body::Bytes, std::io::Error>>());
            let request = axum::http::Request::builder()
                .header("content-type", "multipart/form-data; boundary=test-boundary")
                .body(body).unwrap();
            let multipart = axum::extract::Multipart::from_request(request, &()).await.unwrap();
            workers.push(tokio::spawn(async move {
                super::super::upload::receive_upload_stream(
                    admission.staging.as_ref().unwrap(), multipart, admission.job.cancel_rx(),
                ).await
            }));
        }
        tokio::task::yield_now().await;
        assert_eq!(svc.semaphore.available_permits(), 0);
        tokio::time::timeout(std::time::Duration::from_secs(1), svc.shutdown()).await.unwrap();
        for worker in workers { assert!(worker.await.unwrap().is_err()); }
        for (index, job) in jobs.iter().enumerate() {
            assert!(*job.drained_rx.borrow());
            assert!(!temp.path().join(format!(".mcs/mod-additions/staging/slow-upload-{index}")).exists());
        }
        assert_eq!(svc.semaphore.available_permits(), MAX_GLOBAL_CONCURRENT_TASKS);
    }

    #[tokio::test]
    async fn panic_drain_does_not_clear_replacement_job() {
        let temp = tempfile::tempdir().unwrap();
        let svc = Service::new(Weak::new());
        let old = admit(&svc, temp.path(), "old-upload");
        let old_job = old.job.clone();
        old_job.update(|t| t.status = TaskStatus::Succeeded);
        assert!(svc.busy("instance"), "terminal status is not resource drain");
        svc.forget("instance");
        let new = admit(&svc, temp.path(), "new-upload");
        let worker = tokio::spawn(async move {
            let _admission = old;
            panic!("injected worker panic");
        });
        assert!(worker.await.unwrap_err().is_panic());
        assert!(*old_job.drained_rx.borrow());
        assert!(Arc::ptr_eq(svc.instances.lock().unwrap()["instance"].active_job.as_ref().unwrap(), &new.job));
        drop(new);
        tokio::time::timeout(std::time::Duration::from_secs(1), svc.shutdown()).await.unwrap();
    }

    #[test]
    fn cancelling_waiting_plan_does_not_drop_other_plan() {
        let temp = tempfile::tempdir().unwrap();
        let svc = Service::new(Weak::new());
        let first = StagingDir::create(temp.path(), "cancel-first", 1024).unwrap();
        let second = StagingDir::create(temp.path(), "keep-second", 1024).unwrap();
        {
            let mut instances = svc.instances.lock().unwrap();
            let slot = instances.entry("instance".into()).or_default();
            slot.plan_staging.insert("first-plan".into(), (now_ms() + 60_000, Arc::new(first)));
            slot.plan_staging.insert("second-plan".into(), (now_ms() + 60_000, Arc::new(second)));
            let mut prepared = task("cancel-first");
            prepared.status = TaskStatus::Succeeded;
            prepared.plan_id = Some("first-plan".into());
            slot.recent.push_front(TaskSummary::from(&prepared));
        }
        let cancelled = svc.cancel_task("instance", "cancel-first").unwrap();
        assert_eq!(cancelled.status, TaskStatus::Succeeded);
        assert_eq!(cancelled.phase, "plan_cancelled");
        assert!(cancelled.cancel_requested && cancelled.plan.is_none());
        assert!(!temp.path().join(".mcs/mod-additions/staging/cancel-first").exists());
        assert!(temp.path().join(".mcs/mod-additions/staging/keep-second").exists());
        assert_eq!(svc.instances.lock().unwrap()["instance"].plan_staging.len(), 1);
    }

    #[test]
    fn two_plan_leases_are_independent_and_expire_by_lease() {
        let temp = tempfile::tempdir().unwrap();
        let svc = Service::new(Weak::new());
        let first = StagingDir::create(temp.path(), "first", 1024).unwrap();
        let second = StagingDir::create(temp.path(), "second", 1024).unwrap();
        std::fs::write(first.file_path("same.jar"), b"first").unwrap();
        std::fs::write(second.file_path("same.jar"), b"second").unwrap();
        {
            let mut instances = svc.instances.lock().unwrap();
            let slot = instances.entry("instance".into()).or_default();
            slot.plan_staging.insert("plan-first".into(), (now_ms() + 60_000, Arc::new(first)));
            slot.plan_staging.insert("plan-second".into(), (now_ms() - 1, Arc::new(second)));
            let (_, first) = slot.plan_staging.remove("plan-first").unwrap();
            assert_eq!(std::fs::read(first.file_path("same.jar")).unwrap(), b"first");
            assert_eq!(slot.plan_staging.len(), 1);
            assert!(slot.plan_staging.remove("plan-first").is_none());
        }
        svc.expire_plans();
        assert!(!temp.path().join(".mcs/mod-additions/staging/first").exists());
        assert!(!temp.path().join(".mcs/mod-additions/staging/second").exists());
    }
}
