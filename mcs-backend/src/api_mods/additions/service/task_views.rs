//! Read-only task projections. Durable preparation history is not a live lease.
//! No cleanup, hashing, task admission, or mutation belongs in these GET paths.
use super::*;
use super::super::types::InternalPlan;
use crate::application::StoredInstance;
use std::fs::File;
use std::os::unix::fs::MetadataExt;

struct Projection {
    phase: &'static str,
    plan: Option<Plan>,
    expires_at_ms: Option<u64>,
}
impl Projection {
    fn without_plan(phase: &'static str) -> Self { Self { phase, plan: None, expires_at_ms: None } }
}

// Both HTTP routes supply the current registered incarnation and actor. Internal
// callers can inspect their own service fixture without an HTTP actor context.
type RequestIdentity<'a> = Option<(&'a str, &'a str)>;

fn project(summary: &TaskSummary, slot: Option<&InstanceSlot>, root: Option<&File>,
    identity: RequestIdentity<'_>) -> Option<Projection> {
    if summary.status != TaskStatus::Succeeded
        || !matches!(summary.kind, TaskKind::CommunityPrepare | TaskKind::UploadInspect) { return None; }
    let cancelled = summary.cancel_requested || slot.is_some_and(|slot|
        slot.recent.iter().any(|old| old.id == summary.id && old.cancel_requested));
    let unavailable = || Projection::without_plan(if cancelled { "plan_cancelled" } else { "plan_unavailable" });
    let read = || -> Option<(InternalPlan, &File)> {
        let root = root?;
        let id = summary.plan_id.as_ref()?;
        let dir = storage::StorageDir::open_with_root(root, false).ok()??;
        let plan: InternalPlan = dir.read_json(&format!("plan-{id}.json"), 512 * 1024).ok()??;
        if plan.plan.plan_id != *id || plan.instance_id != summary.instance_id { return None; }
        let stat = root.metadata().ok()?;
        if (plan.instance_dev, plan.instance_ino) != (stat.dev(), stat.ino()) { return None; }
        if let Some((created_at, actor)) = identity {
            if plan.instance_created_at != created_at || plan.actor_sub.as_deref() != Some(actor) { return None; }
        }
        Some((plan, root))
    };
    let Some((internal, root)) = read() else { return Some(unavailable()); };
    // Consumption is authoritative even after TTL, failure or partial publication.
    if internal.committed || internal.execution_task_id.is_some() {
        return Some(Projection::without_plan("plan_submitted"));
    }
    if internal.plan.expires_at_ms <= now_ms() {
        return Some(Projection::without_plan("plan_expired"));
    }
    if cancelled { return Some(Projection::without_plan("plan_cancelled")); }
    let Some((expiry, lease)) = slot.and_then(|slot| slot.plan_staging.get(&internal.plan.plan_id)) else {
        return Some(unavailable());
    };
    if *expiry <= now_ms() { return Some(Projection::without_plan("plan_expired")); }
    if lease.task_id() != summary.id || !lease.available_at(root, &internal.artifacts) {
        return Some(unavailable());
    }
    // Not the embedded historical Task.plan: select rotates this authoritative
    // token/selection. Commit still performs all actual environment/hash checks.
    Some(Projection { phase: "plan_ready", expires_at_ms: Some(internal.plan.expires_at_ms.min(*expiry)), plan: Some(internal.plan) })
}

impl Service {
    pub fn get_task_for_actor(&self, instance: &StoredInstance, task_id: &str, actor: &str) -> Option<Task> {
        self.task_view(&instance.metadata.id, task_id, &instance.metadata.instance_dir,
            Some((&instance.metadata.created_at, actor)))
    }

    pub fn list_tasks_for_actor(&self, instance: &StoredInstance, actor: &str) -> Vec<TaskSummary> {
        self.task_list_view(&instance.metadata.id, &instance.metadata.instance_dir,
            Some((&instance.metadata.created_at, actor)))
    }

    pub(super) fn task_view(&self, instance_id: &str, task_id: &str, instance_dir: &Path,
        identity: RequestIdentity<'_>) -> Option<Task> {
        let root = crate::instance::manager::open_directory_nofollow(instance_dir).ok();
        let dir = root.as_ref().and_then(|root| storage::StorageDir::open_with_root(root, false).ok().flatten());
        // Keep only a borrowed lease under this lock. Cloning its Arc into a GET
        // could make GET drop the final owner (and clean files) after cancellation.
        let instances = self.instances.lock().unwrap();
        let slot = instances.get(instance_id);
        let mut task = slot.and_then(|slot| slot.active_job.as_ref()).map(|job| job.public_view())
            .filter(|task| task.id == task_id)
            .or_else(|| dir.as_ref()?.read_json::<Task>(&format!("{task_id}.json"), 128 * 1024).ok().flatten())?;
        if task.instance_id != instance_id || task.id != task_id { return None; }
        // Install tasks, failures and still-draining workers never expose an
        // embedded confirmation token, including old persisted task formats.
        task.plan = None;
        if slot.is_some_and(|slot| slot.recent.iter().any(|old| old.id == task.id && old.cancel_requested)) {
            task.cancel_requested = true;
        }
        if let Some(projection) = project(&TaskSummary::from(&task), slot, root.as_ref(), identity) {
            task.phase = projection.phase.into();
            task.plan = projection.plan;
            if task.phase == "plan_cancelled" { task.cancel_requested = true; }
        }
        Some(task)
    }

    pub(super) fn task_list_view(&self, instance_id: &str, instance_dir: &Path,
        identity: RequestIdentity<'_>) -> Vec<TaskSummary> {
        let root = crate::instance::manager::open_directory_nofollow(instance_dir).ok();
        let latest = root.as_ref().and_then(|root| storage::StorageDir::open_with_root(root, false).ok().flatten())
            .and_then(|dir| dir.read_json::<Task>("latest-task.json", 128 * 1024).ok().flatten());
        let instances = self.instances.lock().unwrap();
        let slot = instances.get(instance_id);
        let mut list = Vec::new();
        if let Some(slot) = slot {
            if let Some(active) = &slot.active_job { list.push(TaskSummary::from(&active.public_view())); }
            for recent in &slot.recent {
                if !list.iter().any(|item| item.id == recent.id) { list.push(recent.clone()); }
            }
        }
        if let Some(latest) = latest {
            if !list.iter().any(|item| item.id == latest.id) { list.push(TaskSummary::from(&latest)); }
        }
        list.retain(|item| item.instance_id == instance_id);
        for summary in &mut list {
            summary.plan_expires_at_ms = None;
            if let Some(projection) = project(summary, slot, root.as_ref(), identity) {
                summary.phase = projection.phase.into();
                summary.plan_expires_at_ms = projection.expires_at_ms;
                if summary.phase == "plan_cancelled" { summary.cancel_requested = true; }
            }
        }
        list
    }
}

#[cfg(test)]
mod tests;
