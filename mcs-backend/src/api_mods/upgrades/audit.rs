use super::*;
use crate::application::{
    operation::{Issue, OperationLog},
    Operation, OperationStatus,
};
fn plan_digest(r: &Record) -> String {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(&(
        &r.actor,
        &r.started,
        &r.view.id,
        &r.view.instance_id,
        &r.view.file,
        &r.view.target,
        &r.view.sha512,
        &r.view.edits,
        &r.view.analysis,
        &r.inventory,
        &r.artifacts,
        &r.environment,
    ))
    .expect("serializable owned plan");
    format!("{:x}", Sha256::digest(bytes))
}
/// Instance-local JSON is not authority to substitute staged bytes. The
/// reviewed graph, inventory, candidate pins and actor must match server history.
pub(super) async fn verify_review(app: &Application, r: &Record) -> Result<(), AppError> {
    let op = app
        .operation_snapshot(&r.view.instance_id, &r.view.unified_operation_id)
        .await?
        .operation;
    if op.owner_sub.as_deref() != Some(&r.actor)
        || op.source_id != r.view.id
        || op.phase != "review"
        || op.kind != "mod_upgrade"
        || op.context["plan_digest"] != plan_digest(r)
        || op.context["revision"] != r.view.revision
    {
        return Err(conflict("升级计划与服务端审核记录不符，请取消后重新创建"));
    }
    Ok(())
}
pub(super) fn operation(r: &Record) -> Operation {
    let v = &r.view;
    let mut op = Operation::new(&v.instance_id, "upgrade", &v.id, "mod_upgrade", &r.started);
    op.owner_sub = Some(r.actor.clone());
    op.updated_at = crate::application::now();
    op.phase = v.phase.clone();
    op.context = json!({"file":v.file,"target":v.target,"old_sha512":v.sha512,"revision":v.revision,"accepted":v.accepted,"plan_digest":plan_digest(r)});
    op.logs.push(OperationLog {
        kind: "scan".into(),
        id: v.id.clone(),
        owned: true,
    });
    match v.phase.as_str() {
        "completed" | "failed" | "cancelled" => {
            op.finish(match v.phase.as_str(){"completed"=>"succeeded","cancelled"=>"cancelled",_=>"failed"},json!({"changed_files":v.changed_files,"accepted":v.accepted,"target":v.target,"file":v.file}),&crate::application::now());
            if let Some(result) = op.result.as_mut() {
                result.item_results = v.edits.iter().map(|e| {
                    let destination = if e.destination.is_empty() { &e.file } else { &e.destination };
                    let versions = v.analysis.as_ref().and_then(|a| a.changes.iter().find(|c| {
                        c.source.as_ref().unwrap_or(&c.file) == &e.file
                    }));
                    // Interrupted exchanges can leave new bytes under the old name.
                    let actual = [destination, &e.file].into_iter().find(|p| v.changed_files.contains(p));
                    json!({"file":e.file,"destination":destination,"actual_file":actual,"target":e.target,
                        "sha512":e.sha512,"old_sha512":r.inventory.get(&e.file),
                        "old_version":versions.and_then(|c|c.old_version.as_ref()),"version":versions.and_then(|c|c.version.as_ref()),
                        "changed":actual.is_some(),"published":actual==Some(destination)})
                }).collect();
            }
        }
        "review" | "recovery_required" => {
            op.status = OperationStatus::Blocked;
            op.blockers.push(Issue {
                code: if v.phase == "review" {
                    "upgrade_review"
                } else {
                    "upgrade_recovery"
                }
                .into(),
                payload: json!({}),
            });
        }
        _ => {}
    }
    op
}
pub(super) async fn transition(
    app: &Application,
    root: &File,
    r: &mut Record,
    phase: &str,
    line: &str,
) -> Result<(), AppError> {
    r.view.phase = phase.into();
    r.view.revision = r
        .view
        .revision
        .checked_add(1)
        .ok_or_else(|| conflict("升级版本编号无效"))?;
    let v = &r.view;
    // Keep the prior nonterminal journal/lock if final history or logs fail.
    // In particular, an executing journal is always durable before any rename.
    if !terminal(phase) {
        storage::save(root, r)?;
    }
    let mut op = operation(r);
    // Preparatory Sync/Diagnose may have appended owned scan logs via events.
    if phase != "preparing" {
        let previous = app.operation_snapshot(&v.instance_id, &op.id).await?;
        // DB finish can commit just before power loss or journal fsync failure.
        // Never rewrite an immutable Finished row or re-execute its file actions.
        if previous.operation.status == OperationStatus::Finished {
            let saved = previous
                .operation
                .result
                .as_ref()
                .ok_or(AppError::Unavailable)?;
            if !terminal(phase)
                || op.result.as_ref().is_none_or(|o| o.code != saved.code)
                || saved.payload["changed_files"] != json!(v.changed_files)
                || previous.operation.owner_sub.as_deref() != Some(&r.actor)
            {
                return Err(conflict("终态审计记录与实际文件不一致"));
            }
            if !previous.events.iter().any(|e| e.details["phase"] == phase) {
                app.record_mod_event(&v.instance_id,"mod_upgrade",line,Some(v.id.clone()),json!({"unified_operation_id":op.id,"phase":phase,"revision":v.revision,"changed_files":v.changed_files})).await?;
            }
            storage::save(root, r)?;
            return Ok(());
        }
        for log in previous.operation.logs {
            if !op.logs.contains(&log) {
                op.logs.push(log)
            }
        }
    }
    if terminal(phase) {
        app.finish_scan_log(&v.instance_id, &v.id, &[line.into()])
            .await?;
    } else {
        app.append_scan_log(&v.instance_id, &v.id, &[line.into()])
            .await?;
    }
    app.persist_operation(op).await?;
    app.record_mod_event(&v.instance_id,"mod_upgrade",line,Some(v.id.clone()),json!({"unified_operation_id":v.unified_operation_id,"phase":phase,"revision":v.revision,"file":v.file,"target":v.target,"planned":v.edits,"accepted":v.accepted,"changed_files":v.changed_files})).await?;
    if terminal(phase) {
        storage::save(root, r)?;
    }
    Ok(())
}
