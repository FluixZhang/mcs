//! Passive publication outcome projection. Only this task/plan's journal applies.
use super::{runtime::{Record, RECORD_CAP}, types::BatchPhase};
use crate::api_mods::additions::{storage, types::{TaskStatus, TaskSummary}};
use std::{fs::File, os::unix::fs::MetadataExt};

pub(in crate::api_mods::additions::service) struct ExecutionView {
    pub phase: BatchPhase,
    pub changed_files: Vec<String>,
    pub message: Option<&'static str>,
}
impl ExecutionView {
    pub fn task_phase(&self) -> &'static str {
        match self.phase { BatchPhase::RecoveryRequired => "recovery_required", BatchPhase::Completed => "completed",
            BatchPhase::Cancelled => "cancelled", BatchPhase::Failed => "failed", BatchPhase::Submitted => "submitted", _ => "execution_unavailable" }
    }
}
pub(super) fn project(root: &File, task_id: &str, plan_id: Option<&str>, status: Option<TaskStatus>, live: bool,
    changed: Option<&[String]>) -> ExecutionView {
    let mut view = ExecutionView { phase: BatchPhase::Submitted, changed_files: changed.unwrap_or_default().to_vec(), message: None };
    let journal = storage::load_commit_journal_with_root(root);
    if let Ok(Some(journal)) = &journal {
        if journal.task_id == task_id && plan_id == Some(journal.plan_id.as_str()) {
            for file in &journal.changed_files { if !view.changed_files.contains(file) { view.changed_files.push(file.clone()); } }
            if !live && journal.in_progress {
                view.phase = BatchPhase::RecoveryRequired;
                view.message = Some("此发布任务的日志尚未完成，需要恢复检查；未恢复提交授权");
                return view;
            }
        }
    }
    if live { return view; }
    if journal.is_err() {
        view.phase = BatchPhase::Unavailable;
        view.message = Some("发布日志暂不可读，结果仍需核对；不能视为安全完成");
    } else {
        view.phase = match status {
            Some(TaskStatus::Succeeded) => BatchPhase::Completed,
            Some(TaskStatus::Failed) => BatchPhase::Failed,
            Some(TaskStatus::Cancelled) => BatchPhase::Cancelled,
            _ => BatchPhase::Unavailable,
        };
        if view.phase == BatchPhase::Unavailable { view.message = Some("发布任务进程租约已失效，历史运行状态不代表仍在执行；请核对发布和恢复记录"); }
    }
    view
}
impl super::super::Service {
    pub(in crate::api_mods::additions::service) fn draining_install(&self, instance_id: &str, task_id: &str) -> Option<crate::api_mods::additions::types::Task> {
        self.draining_jobs.lock().unwrap().iter().filter(|job| !*job.drained_rx.borrow()).map(|job| job.public_view())
            .find(|task| task.instance_id == instance_id && task.id == task_id && task.kind == crate::api_mods::additions::types::TaskKind::Install)
    }
    pub(in crate::api_mods::additions::service) fn orphaned_batch_install(&self, summary: &TaskSummary, root: Option<&File>,
        identity: Option<(&str, &str)>) -> ExecutionView {
        let unavailable = || ExecutionView { phase: BatchPhase::Unavailable, changed_files: summary.changed_files.clone().unwrap_or_default(),
            message: Some("历史发布任务的进程或身份无法确认；未恢复提交授权") };
        let Some(root) = root else { return unavailable(); };
        let Some(batch_id) = &summary.batch_id else { return unavailable(); };
        let record = storage::StorageDir::open_with_root(root, false).ok().flatten()
            .and_then(|dir| dir.read_json::<Record>(&format!("batch-{batch_id}.json"), RECORD_CAP as u64).ok().flatten());
        let Some(record) = record else { return unavailable(); };
        if record.plan_id != summary.plan_id || record.batch_id != *batch_id || record.instance_id != summary.instance_id || record.execution_task_id.as_ref() != Some(&summary.id)
            || !root.metadata().is_ok_and(|m| (m.dev(),m.ino()) == (record.instance_dev,record.instance_ino))
            || identity.is_some_and(|(created,actor)| record.instance_created_at != created || record.actor_sub != actor) { return unavailable(); }
        project(root,&summary.id,record.plan_id.as_deref(),Some(summary.status),false,summary.changed_files.as_deref())
    }
}
