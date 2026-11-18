//! Batch bookkeeping around the existing commit coordinator. No publisher or
//! recovery algorithm is replaced here.
use super::{runtime::*, types::*};
use crate::api_mods::additions::{types::{InternalPlan, Task, TaskKind, TaskStatus}, storage::StorageDir};
use std::{fs::File, os::unix::fs::MetadataExt};

impl super::super::Service {
    pub(in crate::api_mods::additions::service) fn batch_submitted(&self, plan: &InternalPlan, root: &File) -> Result<(), String> {
        let Some(id) = &plan.source_batch_id else { return Ok(()) };
        let live = self.batches.live.lock().unwrap();
        let batch = live.get(id).ok_or("提交批次已失去进程租约")?;
        let mut record = batch.record.lock().unwrap();
        if record.plan_id.as_ref() != Some(&plan.plan.plan_id) || record.instance_id != plan.instance_id
            || Some(&record.actor_sub) != plan.actor_sub.as_ref() || record.instance_created_at != plan.instance_created_at
            || (record.instance_dev, record.instance_ino) != (plan.instance_dev, plan.instance_ino) {
            return Err("提交批次身份不匹配".into());
        }
        record.phase = BatchPhase::Submitted; record.selection_token = None;
        record.execution_task_id = plan.execution_task_id.clone(); record.current_task_id = plan.execution_task_id.clone();
        record.worker_active = true; record.revision = record.revision.saturating_add(1);
        record.save(root)
    }
    pub(in crate::api_mods::additions::service) fn batch_execution_finished(&self, task: &Task, root: &File) {
        if task.kind != TaskKind::Install || task.status.active() { return; }
        let Some(id) = &task.batch_id else { return };
        let Ok(meta) = root.metadata() else { return };
        let finish = |record: &mut Record| -> bool {
            if record.batch_id != *id || record.instance_id != task.instance_id || record.execution_task_id.as_deref() != Some(&task.id)
                || record.plan_id != task.plan_id || (record.instance_dev, record.instance_ino) != (meta.dev(), meta.ino()) { return false; }
            record.worker_active = false; record.revision = record.revision.saturating_add(1);
            record.phase = super::execution_views::project(root, &task.id, record.plan_id.as_deref(),
                Some(task.status), false, task.changed_files.as_deref()).phase;
            let _ = record.save(root); true
        };
        let mut live = self.batches.live.lock().unwrap();
        let complete = if let Some(batch) = live.get(id) { finish(&mut batch.record.lock().unwrap()) }
        else {
            // Shutdown/forget revokes runtime owners before draining publishers.
            // Record the real terminal outcome without recreating any lease.
            StorageDir::open_with_root(root, false).ok().flatten()
                .and_then(|dir| dir.read_json::<Record>(&format!("batch-{id}.json"), RECORD_CAP as u64).ok().flatten())
                .is_some_and(|mut record| finish(&mut record))
        };
        if complete { live.remove(id); }
        drop(live);
        if complete { self.batches.live_limits.lock().unwrap().remove(id); self.release_request_reservation(id); }
    }
    pub(in crate::api_mods::additions::service) fn forget_batches(&self, instance_id: Option<&str>) {
        let ids = {
            let mut live = self.batches.live.lock().unwrap();
            let ids: Vec<_> = live.iter().filter(|(_, b)| instance_id.is_none_or(|id| b.record.lock().unwrap().instance_id == id))
                .map(|(id, _)| id.clone()).collect();
            for id in &ids {
                if let Some(batch) = live.remove(id) {
                    let mut record = batch.record.lock().unwrap(); record.cancel_requested = true; record.selection_token = None;
                    if record.phase != BatchPhase::Submitted { record.phase = BatchPhase::Unavailable; }
                    if !record.worker_active { drop(batch.staging.lock().unwrap().take()); }
                    let _ = record.save(&batch.root);
                }
            }
            ids
        };
        for id in ids { self.batches.live_limits.lock().unwrap().remove(&id); self.release_request_reservation(&id); }
    }
    /// Metadata-only receipt lookup must not treat an accepted cancellation as
    /// successful merely because its referenced worker happened to succeed.
    pub(super) fn consumed_batch_plan(root: &File, record: &Record) -> bool {
        record.plan_id.as_ref().is_some_and(|id| StorageDir::open_with_root(root, false).ok().flatten()
            .and_then(|dir| dir.read_json::<InternalPlan>(&format!("plan-{id}.json"), RECORD_CAP as u64).ok().flatten())
            .is_some_and(|plan| plan.source_batch_id.as_ref() == Some(&record.batch_id) && (plan.committed || plan.execution_task_id.is_some())))
    }
}
