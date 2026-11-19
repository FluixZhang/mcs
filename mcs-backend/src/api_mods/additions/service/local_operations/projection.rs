//! Passive, exact-source projection. Never resurrects a preparation lease/token.
use super::*;

impl Service {
    pub(super) fn local_has_lease(&self,r:&Record)->bool {
        self.instances.lock().unwrap().get(&r.instance_id).is_some_and(|slot|slot.plan_staging.values().any(|(_,s)|s.task_id()==r.source_task_id))
    }
    fn local_writer(&self,r:&Record,plan:Option<&str>,execution:Option<&str>)->Option<Task> {
        let owns=|task:&Task|task.instance_id==r.instance_id && (task.id==r.source_task_id || execution==Some(task.id.as_str()) || plan.is_some_and(|id|task.plan_id.as_deref()==Some(id)));
        if let Some(task)=self.instances.lock().unwrap().get(&r.instance_id).and_then(|s|s.active_job.as_ref()).map(|j|j.public_view()).filter(&owns) { return Some(task); }
        self.draining_jobs.lock().unwrap().iter().filter(|j|!*j.drained_rx.borrow()).map(|j|j.public_view()).find(owns)
    }
    pub(super) fn project_local(&self,instance:&StoredInstance,root:&File,r:&Record)->Result<Operation,String> {
        if !r.matches(instance,root,&r.actor) { return Err("local identity mismatch".into()); }
        let dir=storage::StorageDir::open_with_root(root,false).map_err(|e|e.to_string())?.ok_or("local source unavailable")?;
        let original=self.get_task_for_actor(instance,&r.source_task_id,&r.actor);
        let plan_id=r.plan_id.as_ref().or_else(||original.as_ref().and_then(|t|t.plan_id.as_ref()));
        let plan=plan_id.map(|id|dir.read_json::<InternalPlan>(&format!("plan-{id}.json"),512*1024)).transpose().map_err(|e|e.to_string())?.flatten();
        if let Some(p)=&plan {
            if p.source_batch_id.is_some() || p.source_task_id.as_deref()!=Some(&r.source_task_id) || p.instance_id!=r.instance_id
                || p.actor_sub.as_deref()!=Some(&r.actor) || p.instance_created_at!=r.created_at || (p.instance_dev,p.instance_ino)!=(r.dev,r.ino)
                || Some(&p.plan.plan_id)!=plan_id { return Err("local plan binding mismatch".into()); }
        }
        let execution=plan.as_ref().and_then(|p|p.execution_task_id.as_deref()).or(r.execution_task_id.as_deref());
        let task=execution.and_then(|id|self.get_task_for_actor(instance,id,&r.actor)).filter(|t|t.kind==TaskKind::Install && t.batch_id.is_none() && t.plan_id.as_ref()==plan_id);
        let writer=self.local_writer(r,plan_id.map(String::as_str),execution);
        let journal=if execution.is_some() || plan.as_ref().is_some_and(|p|p.committed) { storage::load_commit_journal_with_root(root).map_err(|e|e.to_string())? } else { None };
        let matching_journal=journal.as_ref().filter(|j|Some(j.plan_id.as_str())==plan_id.map(String::as_str) && execution.is_none_or(|id|id==j.task_id));
        let mut changed=task.as_ref().and_then(|t|t.changed_files.clone()).unwrap_or_default();
        if let Some(j)=matching_journal { for file in &j.changed_files { if !changed.contains(file) { changed.push(file.clone()); } } }
        let cancel=r.cancel_requested || original.as_ref().is_some_and(|t|t.cancel_requested) || task.as_ref().is_some_and(|t|t.cancel_requested);
        let mut op=Operation::new(&r.instance_id,"mod_local",&r.source_task_id,"mod_local_install",&format!("{:020}",r.started_ms));
        op.owner_sub=Some(r.actor.clone());
        op.context=json!({"flow":"local_upload","batch_id":null,"source_task_id":r.source_task_id,"task_id":execution.unwrap_or(&r.source_task_id),"plan_id":plan_id,"execution_task_id":execution,"staging_task_ids":[r.source_task_id],"instance_identity":{"created_at":r.created_at,"dev":r.dev,"ino":r.ino}});
        op.logs=r.logs.iter().map(|id|OperationLog{kind:"scan".into(),id:id.clone(),owned:true}).collect();
        let progress=writer.as_ref().or(task.as_ref()).or(original.as_ref());
        op.progress=progress.map(|t|Progress{completed:t.completed as u64,total:Some(t.total.max(t.completed) as u64),unit:"files".into()});
        if let Some(writer)=writer {
            op.phase=writer.phase.clone();
            local_resolve(&mut op,execution.unwrap_or(&r.source_task_id),false);
            if !cancel && !matches!(writer.phase.as_str(),"publishing"|"saving"|"finalizing") { local_cancel(&mut op,execution.unwrap_or(&r.source_task_id)); }
            return Ok(op);
        }
        if matching_journal.is_some_and(|j|j.in_progress) {
            op.status=OperationStatus::Blocked; op.phase="recovery_required".into();
            op.blockers=vec![Issue{code:"publication_recovery_required".into(),payload:json!({"changed_files":changed})}];
            local_resolve(&mut op,execution.unwrap_or(&r.source_task_id),true); return Ok(op);
        }
        if execution.is_some() || plan.as_ref().is_some_and(|p|p.committed) {
            let code=match task.as_ref().map(|t|t.status) {
                Some(TaskStatus::Succeeded)=>"succeeded",Some(TaskStatus::Cancelled)=>"cancelled",
                Some(TaskStatus::Failed) if !changed.is_empty()=>"partial_failure",Some(TaskStatus::Failed)=>"failed",_=>"outcome_unknown",
            };
            if code=="outcome_unknown" {
                op.status=OperationStatus::Blocked; op.phase="publication_state_unknown".into();
                op.blockers=vec![Issue{code:"publication_state_unknown".into(),payload:json!({"changed_files":changed,"automatic_retry":false})}];
                local_resolve(&mut op,execution.unwrap_or(&r.source_task_id),true); return Ok(op);
            }
            local_finish(&mut op,r,task.as_ref(),code,changed,cancel); return Ok(op);
        }
        let expired=plan.as_ref().is_some_and(|p|p.plan.expires_at_ms<=now_ms());
        if cancel || expired {
            if self.local_has_lease(r) { op.phase="releasing_staging".into(); return Ok(op); }
            local_finish(&mut op,r,original.as_ref(),if cancel { "cancelled" } else { "expired" },changed,cancel); return Ok(op);
        }
        if let Some(public)=original.as_ref().and_then(|t|t.plan.as_ref()) {
            op.status=OperationStatus::Blocked; op.phase="final_review".into();
            op.blockers=vec![Issue{code:if public.blockers.is_empty(){"confirmation_required"}else{"plan_blocked"}.into(),payload:json!({"blocker_count":public.blockers.len(),"risk_codes":public.risks.iter().map(|r|&r.code).collect::<Vec<_>>()})}];
            local_resolve(&mut op,&r.source_task_id,false); local_cancel(&mut op,&r.source_task_id); return Ok(op);
        }
        if self.local_has_lease(r) {
            op.status=OperationStatus::Blocked; op.phase="plan_unavailable".into();
            op.blockers=vec![Issue{code:"plan_unavailable".into(),payload:json!({})}];
            local_resolve(&mut op,&r.source_task_id,false); local_cancel(&mut op,&r.source_task_id); return Ok(op);
        }
        let code=match original.as_ref().map(|t|t.status) { Some(TaskStatus::Cancelled)=>"cancelled",Some(TaskStatus::Failed)=>"failed",Some(TaskStatus::Succeeded)=>"unavailable",_=>"interrupted" };
        local_finish(&mut op,r,original.as_ref(),code,changed,cancel); Ok(op)
    }
}
fn local_resolve(op:&mut Operation,task:&str,recovery:bool) {
    let url=if recovery { format!("/api/instances/{}/mods/additions/recovery",op.instance_id) } else { format!("/api/instances/{}/mods/additions/tasks/{task}",op.instance_id) };
    op.capabilities.resolve_url=Some(url.clone()); op.capabilities.resolve_action=Some(OperationAction{method:"GET".into(),url,body_schema:Value::Null,identity:"operation_owner".into()});
}
fn local_cancel(op:&mut Operation,task:&str) {
    let url=format!("/api/instances/{}/mods/additions/tasks/{task}/cancel",op.instance_id);
    op.capabilities.cancel_url=Some(url.clone()); op.capabilities.cancel_action=Some(OperationAction{method:"POST".into(),url,body_schema:Value::Null,identity:"operation_owner".into()});
}
pub(super) fn local_finish(op:&mut Operation,r:&Record,task:Option<&Task>,code:&str,changed:Vec<String>,cancel:bool) {
    let ended=task.and_then(|t|t.finished_ms).unwrap_or_else(now_ms);
    op.finish(code,json!({"source_task_id":r.source_task_id,"execution_task_id":op.context["execution_task_id"],"changed_files":changed,"cancel_requested":cancel,"cancelled":code=="cancelled"}),&format!("{ended:020}"));
    let result=op.result.as_mut().unwrap();
    result.item_results=changed.iter().map(|file|json!({"file":file,"changed":true})).collect();
    if !changed.is_empty() && code!="succeeded" { result.issues.push(Issue{code:"partial_publication".into(),payload:json!({"changed_files":changed})}); }
    if code=="outcome_unknown" { result.payload["changes_may_have_committed"]=json!(true); result.issues.push(Issue{code:"verify_state".into(),payload:json!({"automatic_retry":false})}); }
    if task.is_some_and(|t|t.refresh_error.is_some()) { result.issues.push(Issue{code:"refresh_failed".into(),payload:json!({"severity":"warning"})}); }
}
