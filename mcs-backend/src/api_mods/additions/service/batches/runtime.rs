//! Durable history plus process-owned leases. A disk record is never a lease.
use super::{planner::Graph, types::*};
use crate::{api_mods::additions::{staging::StagingDir, storage::StorageDir, types::{InternalPlan, Task}},
    application::StoredInstance, catalog::budget::BatchBudget};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs::File, os::unix::fs::MetadataExt, sync::{Arc, Mutex}};

pub(super) const RECORD_CAP: usize = 512 * 1024;
pub(super) const PREVIEW_MS: u64 = 900_000;
pub(super) const ACQUISITION_MS: u64 = 3_600_000;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct LeaseOwner { pub pid: u32, pub process_start_ticks: String, pub boot_id: String }
impl LeaseOwner {
    pub fn current() -> Result<Self, String> {
        let stat = std::fs::read_to_string("/proc/self/stat").map_err(|e| e.to_string())?;
        let (_, fields) = stat.rsplit_once(')').ok_or("无法确认进程身份")?;
        let ticks = fields.split_whitespace().nth(19).ok_or("无法确认进程启动标识")?;
        if !ticks.bytes().all(|b| b.is_ascii_digit()) { return Err("进程启动标识无效".into()); }
        let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").map_err(|e| e.to_string())?;
        if boot_id.len() > 64 || boot_id.trim().is_empty() { return Err("启动标识无效".into()); }
        Ok(Self { pid: std::process::id(), process_start_ticks: ticks.into(), boot_id: boot_id.trim().into() })
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Record {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_intent: Option<InstallIntent>,
    pub schema_version: u32,
    pub batch_id: String,
    pub instance_id: String,
    pub instance_created_at: String,
    pub instance_dev: u64,
    pub instance_ino: u64,
    pub actor_sub: String,
    pub runtime_id: String,
    pub lease_owner: LeaseOwner,
    pub phase: BatchPhase,
    pub expires_at_ms: u64,
    pub worker_active: bool,
    pub cancel_requested: bool,
    pub plan_id: Option<String>,
    pub execution_task_id: Option<String>,
    pub created_at_ms: u64,
    pub revision: u64,
    pub current_task_id: Option<String>,
    pub selection_token: Option<String>,
    pub acquisition_started: bool,
    pub environment_spec: String,
    pub preview_physical: Option<String>,
    pub acquisition_physical: Option<String>,
    pub acquisition_environment: Option<String>,
    pub graph: Graph,
    pub issues: Vec<IssueView>,
    /// Exact admitted stage IDs; persisted before a stage can allocate staging.
    #[serde(default)]
    pub staging_task_ids:Vec<String>,
}
impl Record {
    pub fn matches(&self, instance: &StoredInstance, root: &File, actor: &str) -> bool {
        root.metadata().is_ok_and(|m| self.schema_version == 2 && self.instance_id == instance.metadata.id
            && self.instance_created_at == instance.metadata.created_at && self.actor_sub == actor
            && (self.instance_dev, self.instance_ino) == (m.dev(), m.ino()))
    }
    pub fn save(&self, root: &File) -> Result<(), String> {
        StorageDir::open_with_root(root, true).map_err(outcome_unknown)?.ok_or_else(|| outcome_unknown("无法打开批次目录"))?
            .write_json(&format!("batch-{}.json", self.batch_id), self, RECORD_CAP).map_err(outcome_unknown)
    }
    pub fn view(&self) -> BatchView {
        let mut issues = self.graph.issues.clone(); issues.extend(self.issues.clone());
        BatchView { install_intent: self.install_intent, batch_id: self.batch_id.clone(), instance_id: self.instance_id.clone(), revision: self.revision,
            phase: self.phase, created_at_ms: self.created_at_ms, expires_at_ms: self.expires_at_ms,
            current_task_id: self.current_task_id.clone(), cancel_requested: self.cancel_requested,
            selection_complete: self.graph.complete, selection_token: None,
            items: self.graph.items(), files: self.graph.files(),
            environment_checks: vec![CheckView { kind: CheckKind::Minecraft, state: CheckState::MetadataOnly,
                message: "平台游戏版本声明；实际文件及约束将在获取后检查".into() },
                CheckView { kind: CheckKind::Loader, state: CheckState::MetadataOnly, message: "平台 Loader 声明；实际文件及运行环境尚未验证".into() },
                CheckView { kind: CheckKind::Java, state: CheckState::Unknown, message: "将在实际 JAR 检查时核对 Java 约束".into() }],
            issues, progress: Progress::default(), capabilities: Capabilities::default(), plan: None,
            execution_task_id: self.execution_task_id.clone(), changed_files: vec![], refresh_error: None }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Receipt {
    pub view: RequestView,
    pub actor_sub: String,
    pub instance_created_at: String,
    pub instance_dev: u64,
    pub instance_ino: u64,
    pub payload: String,
    #[serde(default)]
    pub cancellation: bool,
    pub upload_size: Option<u64>,
    pub upload_sha512: Option<String>,
}
impl Receipt {
    pub fn save(&self, root: &File) -> Result<(), String> {
        StorageDir::open_with_root(root, true).map_err(outcome_unknown)?.ok_or_else(|| outcome_unknown("无法打开请求目录"))?
            .write_json(&format!("request-{}.json", self.view.client_request_id), self, 16 * 1024).map_err(outcome_unknown)
    }
}
pub(super) struct Batch {
    pub transfer: super::transfer::LiveTransfer,
    pub record: Mutex<Record>,
    pub root: File,
    pub staging: Mutex<Option<StagingDir>>,
    pub budget: BatchBudget,
}
pub(crate) struct Registry {
    pub(super) runtime_id: String,
    pub(super) live: Mutex<HashMap<String, Arc<Batch>>>,
    pub(super) retention: Mutex<Option<super::retention::Ledger>>,
    pub(super) live_limits: Mutex<HashMap<String, String>>,
    pub(super) operation_monitors:Mutex<std::collections::HashSet<String>>,
}
impl Default for Registry {
    fn default() -> Self { Self { runtime_id: crate::api_mods::additions::types::secure_random_token(),
        live: Mutex::new(HashMap::new()), retention: Mutex::new(None), live_limits: Mutex::new(HashMap::new()),operation_monitors:Mutex::new(Default::default()) } }
}

pub(super) fn physical_key(physical: &std::collections::HashMap<String, String>) -> String {
    use sha2::{Digest, Sha256};
    let sorted: std::collections::BTreeMap<_, _> = physical.iter().collect();
    format!("{:x}", Sha256::digest(serde_json::to_vec(&sorted).expect("physical snapshot serialization")))
}
pub(super) fn spec(instance: &StoredInstance) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let m = &instance.metadata;
    let bytes = serde_json::to_vec(&(&m.mc_version, m.loader, &m.loader_version, &m.launch_spec)).map_err(|e| e.to_string())?;
    if bytes.len() > 1024 * 1024 { return Err("运行环境元数据超过限制".into()); }
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
pub(super) fn metadata_context(instance: &StoredInstance) -> crate::api_mods::ModsContext {
    // Unlike context_from_instance, this does not inspect Java release files or
    // enumerate libraries. Missing environment proof remains explicit unknown.
    let m = &instance.metadata;
    crate::api_mods::ModsContext { id: m.id.clone(), dir: m.instance_dir.clone(), mc_version: m.mc_version.clone(),
        loader: m.loader, loader_version: m.loader_version.clone(), java_version: None, state: m.state,
        recovery_required: instance.recovery_required,
        has_pack_provenance: m.modpack_info.as_ref().is_some_and(|p| !p.disabled && !p.project_id.is_empty()) }
}
pub(super) fn issue(code: &str, message: impl Into<String>, scope: Scope) -> IssueView {
    IssueView { code: code.into(), message: message.into(), severity: Severity::Blocker, scope,
        item_ids: vec![], requires_acknowledgement: false }
}
pub(super) fn outcome_unknown(error: impl std::fmt::Display) -> String { format!("outcome_unknown: {error}") }
pub(super) fn acquisition_precondition(instance: &StoredInstance) -> Option<(&'static str, &'static str)> {
    if instance.recovery_required { return Some(("recovery_required", "实例进程归属尚待恢复确认；完成恢复前不能获取或提交文件")); }
    if instance.last_error.as_deref().is_some_and(|e| e.starts_with("delete_pending:")) {
        return Some(("instance_deleting", "实例正在删除，暂不能获取或提交文件"));
    }
    if instance.metadata.pid.is_some() || !matches!(instance.metadata.state, crate::instance::InstanceState::Stopped | crate::instance::InstanceState::Crashed) {
        return Some(("instance_not_stopped", "请先停止实例，再获取或提交文件；当前选择和固定期限保持不变"));
    }
    None
}
pub(super) fn phase_name(phase: BatchPhase) -> String {
    serde_json::to_value(phase).expect("phase serialization").as_str().unwrap().to_owned()
}

impl super::super::Service {
    /// Lightweight live-only inputs not represented by durable batch JSON:
    /// byte offsets, lease expiry and staging loss. No graph/plan is cloned.
    pub(crate) fn batch_status_stamp(&self, instance: &StoredInstance, actor: &str) -> Option<(serde_json::Value,Vec<String>)> {
        // Never wait for a worker performing storage I/O under a record lock,
        // nor clone Batch/StagingDir owners into a GET. Contention just defers
        // this sample; the stream keeps the previous batch revision.
        let mut rows = std::collections::BTreeMap::new();
        let mut stages=vec![];
        let live=self.batches.live.try_lock().ok()?;
        for batch in live.values() {
            let record = batch.record.try_lock().ok()?;
            if record.instance_id != instance.metadata.id || record.instance_created_at != instance.metadata.created_at || record.actor_sub != actor { continue; }
            let row=serde_json::json!([record.revision, record.phase, record.cancel_requested, record.worker_active, record.current_task_id,record.expires_at_ms <= super::super::now_ms(),batch.transfer.counters()]);
            rows.insert(record.batch_id.clone(),row);
            drop(record);
            if let Some(s)=batch.staging.try_lock().ok()?.as_ref() {stages.push(s.task_id().to_owned());}
        }
        drop(live);
        stages.sort_unstable();
        Some((serde_json::json!(rows),stages))
    }
    pub(in crate::api_mods::additions::service) fn reopen_batch_tasks(&self, instance_id: &str, root: &File,
        identity: Option<(&str, &str)>) -> Vec<(String, String)> {
        let Ok(meta) = root.metadata() else { return vec![]; };
        let live = self.batches.live.lock().unwrap();
        live.values().filter_map(|batch| {
            let record = batch.record.lock().unwrap();
            if record.instance_id != instance_id || (record.instance_dev, record.instance_ino) != (meta.dev(), meta.ino())
                || identity.is_some_and(|(created, actor)| record.instance_created_at != created || record.actor_sub != actor)
                || record.expires_at_ms <= super::super::now_ms() || record.cancel_requested
                || !matches!(record.phase, BatchPhase::SelectionReady | BatchPhase::AwaitingFiles | BatchPhase::FinalReview) { return None; }
            Some((record.batch_id.clone(), record.current_task_id.clone()?))
        }).take(super::retention::MAX_INSTANCE_LIVE).collect()
    }
    /// Borrow the registry and any staging owner. No Arc<StagingDir>/Arc<Batch>
    /// clone escapes a GET, so GET cannot become the final cleanup owner.
    pub(crate) fn batch_view(&self, instance: &StoredInstance, id: &str, actor: &str) -> Result<BatchView, String> {
        if !super::types::valid_request_id(id) { return Err("批次不存在".into()); }
        let root = crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).map_err(|e| e.to_string())?;
        let live = self.batches.live.lock().unwrap();
        let owned = live.get(id);
        let mut record = if let Some(batch) = owned { batch.record.lock().unwrap().clone() }
        else { StorageDir::open_with_root(&root, false).map_err(|e| e.to_string())?.ok_or("批次不存在")?
            .read_json::<Record>(&format!("batch-{id}.json"), RECORD_CAP as u64).map_err(|e| e.to_string())?.ok_or("批次不存在")? };
        if record.batch_id != id || !record.matches(instance, &root, actor) { return Err("批次不存在".into()); }
        record.graph.fill_publisher_names(); // response-only for legacy records
        let mut view = record.view();
        let acquisition_blocked = acquisition_precondition(instance);
        let environment_changed = spec(instance)? != record.environment_spec;
        let slots = self.instances.lock().unwrap();
        let slot = slots.get(&record.instance_id);
        let active = slot.and_then(|s| s.active_job.as_ref());
        if let Some(job) = active.filter(|j| Some(j.view().id) == record.current_task_id) {
            let task = job.public_view();
            view.progress = Progress { total: task.total, completed: task.completed, current_file: task.current_file, ..Default::default() };
            if task.status.active() && !task.cancel_requested && !record.cancel_requested && record.phase == BatchPhase::Acquiring
                && !environment_changed && record.expires_at_ms > super::super::now_ms() {
                if let Some(batch) = owned { batch.transfer.project(&mut view.progress); }
            }
        }
        // Submitted/consumed authority takes precedence over expiry and cancellation.
        if let Some(task_id) = &record.execution_task_id {
            view.phase = BatchPhase::Submitted;
            let task = active.filter(|j| j.view().id == *task_id).map(|j| j.public_view()).or_else(||
                StorageDir::open_with_root(&root, false).ok().flatten()?.read_json::<Task>(&format!("{task_id}.json"), 128 * 1024).ok().flatten());
            let task = task.filter(|t| t.id == *task_id && t.kind == crate::api_mods::additions::types::TaskKind::Install && t.plan_id == record.plan_id && t.instance_id == record.instance_id && t.batch_id.as_deref() == Some(id));
            let projection = super::execution_views::project(&root, task_id, record.plan_id.as_deref(), task.as_ref().map(|t| t.status),
                active.is_some_and(|j| j.view().id == *task_id) || self.draining_install(&record.instance_id, task_id).is_some(), task.as_ref().and_then(|t| t.changed_files.as_deref()));
            view.phase = projection.phase; view.changed_files = projection.changed_files;
            view.refresh_error = task.and_then(|t| t.refresh_error);
            if let Some(message) = projection.message { view.issues.push(issue("publication_state_unavailable", message, Scope::Commit)); }
            return Ok(view);
        }
        if let Some(plan_id) = &record.plan_id {
            let plan = StorageDir::open_with_root(&root, false).map_err(|e| e.to_string())?
                .and_then(|d| d.read_json::<InternalPlan>(&format!("plan-{plan_id}.json"), RECORD_CAP as u64).ok().flatten());
            if let Some(plan) = plan.filter(|p| p.source_batch_id.as_deref() == Some(id)
                && p.instance_id == record.instance_id && p.actor_sub.as_deref() == Some(actor)
                && p.instance_created_at == record.instance_created_at
                && (p.instance_dev, p.instance_ino) == (record.instance_dev, record.instance_ino)) {
                if plan.committed || plan.execution_task_id.is_some() {
                    view.phase = BatchPhase::Submitted;
                    view.execution_task_id = plan.execution_task_id.clone();
                    if let Some(task_id) = &plan.execution_task_id {
                        let task = active.filter(|j| j.view().id == *task_id).map(|j| j.public_view()).or_else(||
                            StorageDir::open_with_root(&root, false).ok().flatten()?.read_json::<Task>(&format!("{task_id}.json"), 128 * 1024).ok().flatten());
                        let task = task.filter(|t| t.id == *task_id && t.kind == crate::api_mods::additions::types::TaskKind::Install && t.plan_id.as_ref() == Some(plan_id) && t.instance_id == record.instance_id && t.batch_id.as_deref() == Some(id));
                        let projection = super::execution_views::project(&root, task_id, Some(plan_id), task.as_ref().map(|t| t.status),
                            active.is_some_and(|j| j.view().id == *task_id) || self.draining_install(&record.instance_id, task_id).is_some(), task.as_ref().and_then(|t| t.changed_files.as_deref()));
                        view.phase = projection.phase; view.changed_files = projection.changed_files;
                        view.refresh_error = task.and_then(|t| t.refresh_error);
                        if let Some(message) = projection.message { view.issues.push(issue("publication_state_unavailable", message, Scope::Commit)); }
                    }
                    return Ok(view);
                }
                if environment_changed {
                    view.phase = BatchPhase::Stale;
                    view.issues.push(issue("context_stale", "实例启动环境已变化，请重新创建选择批次", Scope::Selection));
                    return Ok(view);
                }
                if plan.plan.expires_at_ms <= super::super::now_ms() { view.phase = BatchPhase::Expired; return Ok(view); }
                if record.phase == BatchPhase::FinalReview && owned.is_some() && !record.cancel_requested && record.expires_at_ms > super::super::now_ms()
                    && plan.plan.expires_at_ms > super::super::now_ms() && !record.worker_active {
                    if let Some((expiry, lease)) = slot.and_then(|s| s.plan_staging.get(plan_id)) {
                        if *expiry > super::super::now_ms() && lease.available_at(&root, &plan.artifacts) {
                            view.expires_at_ms = view.expires_at_ms.min(*expiry).min(plan.plan.expires_at_ms);
                            if let Some((code, message)) = acquisition_blocked { view.issues.push(issue(code, message, Scope::Commit)); }
                            view.capabilities.can_commit = acquisition_blocked.is_none() && active.is_none() && plan.plan.blockers.is_empty();
                            view.capabilities.can_cancel = true;
                            let mut review = plan.plan;
                            // Old plans copied a nullable name into a separate JSON snapshot.
                            // Join only on this batch's declared project; never rewrite a reviewed plan.
                            for dep in review.dependencies.iter_mut().filter(|d| d.name.is_none()) {
                                dep.name = view.items.iter().find(|i| i.role != Role::Root && i.project_id.as_deref() == Some(dep.id.as_str()))
                                    .and_then(|i| i.name.clone());
                            }
                            view.plan = Some(review);
                            return Ok(view);
                        }
                    }
                }
            }
        }
        if matches!(view.phase, BatchPhase::Expired | BatchPhase::Completed | BatchPhase::Failed | BatchPhase::Cancelled | BatchPhase::Stale | BatchPhase::RecoveryRequired | BatchPhase::Unavailable) { return Ok(view); }
        if owned.is_none() {
            view.phase = BatchPhase::Unavailable;
            view.issues.push(issue("batch_unavailable", "服务已失去此批次的进程租约，不能继续下载或补齐；请重新创建选择批次", Scope::Acquisition));
            return Ok(view);
        }
        if environment_changed {
            view.phase = BatchPhase::Stale;
            view.issues.push(issue("context_stale", "实例启动环境已变化，请重新创建选择批次", Scope::Selection));
            return Ok(view);
        }
        if record.expires_at_ms <= super::super::now_ms() { view.phase = BatchPhase::Expired; return Ok(view); }
        if let Some((code, message)) = acquisition_blocked { view.issues.push(issue(code, message, Scope::Acquisition)); }
        view.capabilities.can_cancel = !record.cancel_requested;
        if active.is_some() || record.worker_active || record.cancel_requested { return Ok(view); }
        match view.phase {
            BatchPhase::SelectionReady if !record.acquisition_started => {
                view.capabilities.can_select = true;
                view.capabilities.can_acquire = record.graph.complete && record.selection_token.is_some()
                    && !view.issues.iter().any(|i| i.severity == Severity::Blocker && i.scope != Scope::Commit);
                if view.capabilities.can_acquire { view.selection_token = record.selection_token.clone(); }
            }
            BatchPhase::AwaitingFiles => {
                if !owned.is_some_and(|batch| batch.staging.lock().unwrap().as_ref().is_some_and(|s| s.directory_available_at(&root))) {
                    view.phase = BatchPhase::Unavailable; view.capabilities = Capabilities::default(); return Ok(view);
                }
                let methods = view.files.iter().filter(|f| f.state != FileState::Verified).flat_map(|f| &f.allowed_methods).collect::<Vec<_>>();
                view.capabilities.can_upload = acquisition_blocked.is_none() && methods.contains(&&AcquisitionMethod::UploadExact);
                view.capabilities.can_sync_modrinth = acquisition_blocked.is_none() && methods.contains(&&AcquisitionMethod::ModrinthExact);
                view.capabilities.can_retry = acquisition_blocked.is_none() && methods.contains(&&AcquisitionMethod::OfficialDownload);
            }
            BatchPhase::FinalReview => view.phase = BatchPhase::Unavailable,
            _ => (),
        }
        Ok(view)
    }
}
