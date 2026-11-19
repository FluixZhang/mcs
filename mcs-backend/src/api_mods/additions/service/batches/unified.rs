//! Explicit batch-ID adapter. Passive source projections confer no mutation lease.
use super::{types::*,runtime::*};
use super::super::Service;
use crate::application::{Application,AppError,OperationQuery,StoredInstance};
use crate::application::operation::{Operation,OperationStatus,OperationAction,OperationResult,Issue,Progress};
use std::{sync::{Arc,Weak},fs::File,time::Duration};
use serde_json::{json,Value};

impl Service {
    pub(crate) fn refresh_batch_operation_capabilities(&self,op:&mut Operation,instance:&StoredInstance) {
        if op.kind!="mod_install_batch" || op.status==OperationStatus::Finished { return; }
        let projected=op.owner_sub.as_deref().and_then(|actor|self.batch_view(instance,&op.source_id,actor).ok()
            .map(|view| { let task=view.current_task_id.as_ref().and_then(|id|self.get_task_for_actor(instance,id,actor)); project(&view,task.as_ref(),actor) }));
        op.capabilities=projected.map(|op|op.capabilities).unwrap_or_default();
        op.capabilities.delete=false;
    }
    /// Exact current task ownership only; never infer a parent from a prefix/time.
    pub(crate) fn operation_batch_for_task(&self,instance:&str,source:&str)->Option<String> {
        let instances=self.instances.lock().unwrap();
        if let Some(job)=instances.get(instance).and_then(|s|s.active_job.as_ref()) {
            let task=job.view();
            if task.id==source { return task.batch_id; }
        }
        None
    }

    pub(super) async fn initialize_batch_operation(&self,app:&Application,instance:&StoredInstance,root:&File,batch:&str,actor:&str)->Result<(),AppError> {
        self.update_batch_operation(app,instance,root,batch,actor).await.map(|_|())
    }

    /// Bounded by admitted batches; a single monitor per reliable ID. Monitor
    /// writes are incarnation-bound and all source work remains in old executors.
    pub(super) fn track_batch_operation(self:&Arc<Self>,instance:StoredInstance,root:File,batch:String,actor:String) {
        if !self.batches.operation_monitors.lock().unwrap().insert(batch.clone()) { return; }
        let weak=Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(svc)=weak.upgrade() else { break; };
                let Some(app)=svc.app.upgrade() else { break; };
                if svc.closing.load(std::sync::atomic::Ordering::Acquire) || app.is_closing() { break; }
                match svc.update_batch_operation(&app,&instance,&root,&batch,&actor).await {
                    Ok(true)=>break,
                    Err(AppError::NotFound)=>break,
                    Err(AppError::Conflict(_))=>{
                        // Retry a concurrent log-attachment write, but never
                        // recreate a deleted row or cross a replaced incarnation.
                        use std::os::unix::fs::MetadataExt;
                        let id=Operation::new(&instance.metadata.id,"mod_batch",&batch,"mod_install_batch","").id;
                        let retained=app.operation_snapshot(&instance.metadata.id,&id).await.is_ok_and(|d|d.operation.status!=OperationStatus::Finished && d.operation.cleanup==crate::application::Cleanup::Retained);
                        let same=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).and_then(|f|f.metadata()).ok()
                            .zip(root.metadata().ok()).is_some_and(|(a,b)|(a.dev(),a.ino())==(b.dev(),b.ino()));
                        if !retained || !same { break; }
                    }
                    Err(_)=>tracing::warn!(batch_id=%batch,"Unified batch persistence temporarily unavailable; source receipts retained"),
                    Ok(false)=>(),
                }
                drop(app); drop(svc);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if let Some(svc)=weak.upgrade() { svc.batches.operation_monitors.lock().unwrap().remove(&batch); }
        });
    }

    async fn update_batch_operation(&self,app:&Application,expected:&StoredInstance,root:&File,batch:&str,actor:&str)->Result<bool,AppError> {
        app.mod_task_admission(&expected.metadata.id,root,|current|async move {
            if current.metadata.created_at!=expected.metadata.created_at { return Err(AppError::NotFound); }
            let id=Operation::new(&current.metadata.id,"mod_batch",batch,"mod_install_batch","").id;
            let old=match app.operation_snapshot(&current.metadata.id,&id).await {
                Ok(detail)=>Some(detail.operation), Err(AppError::NotFound)=>None, Err(e)=>return Err(e),
            };
            if old.as_ref().is_some_and(|op|op.status==OperationStatus::Finished) { return Ok(true); }
            let mut op=match self.batch_view(&current,batch,actor) {
                Ok(view)=>{
                    let task=view.current_task_id.as_ref().and_then(|id|self.get_task_for_actor(&current,id,actor));
                    project(&view,task.as_ref(),actor)
                }
                Err(_)=>{
                    let Some(mut op)=old.clone() else { return Err(AppError::Unavailable); };
                    op.status=OperationStatus::Blocked; op.phase="batch_state_unavailable".into();
                    op.blockers=vec![Issue{code:"batch_state_unavailable".into(),payload:json!({"batch_id":batch})}];
                    op.capabilities=Default::default(); op
                }
            };
            use std::os::unix::fs::MetadataExt;
            let meta=root.metadata().map_err(|_|AppError::Unavailable)?;
            op.context["instance_identity"]=json!({"created_at":current.metadata.created_at,"dev":meta.dev(),"ino":meta.ino()});
            let resources=self.batch_operation_resource_ids(&current,root,batch,actor).map_err(|_|AppError::Unavailable)?;
            op.context["staging_task_ids"]=json!(resources);
            if let Some(previous)=old {
                op.logs=previous.logs.clone(); op.sequence=previous.sequence; op.updated_at=previous.updated_at.clone();
                if op==previous { return Ok(false); }
            }
            op.updated_at=crate::application::now();
            let finished=op.status==OperationStatus::Finished;
            app.persist_operation(op).await?;
            Ok(finished)
        }).await
    }

    /// On restart only rows already admitted by this adapter are rechecked. No
    /// historical event re-projection, no lease/token restoration, no tombstone replay.
    pub(in crate::api_mods::additions::service) fn recover_batch_operations(self:&Arc<Self>) {
        let weak=Arc::downgrade(self);
        tokio::spawn(async move { recover(weak).await; });
    }
}

async fn recover(weak:Weak<Service>) {
    let mut before=None;
    loop {
        let Some(svc)=weak.upgrade() else { return; };
        let Some(app)=svc.app.upgrade() else { return; };
        if !Arc::ptr_eq(&app.mod_operations().additions,&svc) { return; }
        let page=match app.operations(OperationQuery{before,limit:Some(500),..Default::default()}).await {
            Ok(page)=>page,Err(_)=>return,
        };
        for op in page.items.into_iter().filter(|op|op.kind=="mod_install_batch" && op.status!=OperationStatus::Finished) {
            let Some(actor)=op.owner_sub else { continue; };
            let Ok(instance)=app.get(&op.instance_id).await else { continue; };
            let Ok(root)=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir) else { continue; };
            svc.track_batch_operation(instance,root,op.source_id,actor);
        }
        let Some(next)=page.next_before else { return; }; before=Some(next);
    }
}

fn action(method:&str,url:String,body_schema:Value)->OperationAction {
    OperationAction{method:method.into(),url,body_schema,identity:"operation_owner".into()}
}

fn project(view:&BatchView,task:Option<&crate::api_mods::additions::types::Task>,actor:&str)->Operation {
    let mut op=Operation::new(&view.instance_id,"mod_batch",&view.batch_id,"mod_install_batch",&format!("{:020}",view.created_at_ms));
    op.owner_sub=Some(actor.into()); op.phase=phase_name(view.phase);
    op.context=json!({"batch_id":view.batch_id,"task_id":view.current_task_id,"execution_task_id":view.execution_task_id,"plan_id":view.plan.as_ref().map(|p|p.plan_id.clone()).or_else(||task.and_then(|t|t.plan_id.clone()))});
    let total=view.files.len().max(view.progress.total);
    let completed=view.files.iter().filter(|f|f.state==FileState::Verified).count().max(view.progress.completed).min(total);
    op.progress=Some(Progress{completed:completed as u64,total:Some(total as u64),unit:"files".into()});
    let owned_writer=task.is_some_and(|t|t.batch_id.as_ref()==Some(&view.batch_id) && t.status.active());
    let recovery=matches!(view.phase,BatchPhase::RecoveryRequired) || (view.phase==BatchPhase::Unavailable && view.execution_task_id.is_some());
    let blocked=matches!(view.phase,BatchPhase::SelectionReady|BatchPhase::AwaitingFiles|BatchPhase::FinalReview) || recovery;
    if owned_writer {
        // public_view keeps a worker Running until its Admission/logs fully drain.
        op.phase=task.map(|t|t.phase.clone()).unwrap_or(op.phase);
    } else if blocked {
        op.status=OperationStatus::Blocked;
        let code=match view.phase { BatchPhase::SelectionReady=>"selection_required",BatchPhase::AwaitingFiles=>"missing_files",BatchPhase::FinalReview=>"confirmation_required",BatchPhase::RecoveryRequired=>"publication_recovery_required",_=>"publication_state_unknown" };
        op.blockers.push(Issue{code:code.into(),payload:json!({"batch_id":view.batch_id,"file_ids":view.files.iter().filter(|f|f.state!=FileState::Verified).map(|f|f.file_id.clone()).collect::<Vec<_>>()})});
        for issue in view.issues.iter().filter(|issue|issue.severity==Severity::Blocker) {
            op.blockers.push(Issue{code:issue.code.clone(),payload:json!({"item_ids":issue.item_ids})});
        }
        let url=if recovery { format!("/api/instances/{}/mods/additions/recovery",view.instance_id) }
            else { format!("/api/instances/{}/mods/additions/batches/{}",view.instance_id,view.batch_id) };
        // RecoveryRequired is a verified journal. Unavailable publication is
        // inspect-only: same recovery GET must not manufacture a recovery token.
        op.capabilities.resolve_url=Some(url.clone());
        op.capabilities.resolve_action=Some(action("GET",url,Value::Null));
    } else if matches!(view.phase,BatchPhase::Completed|BatchPhase::Cancelled|BatchPhase::Failed|BatchPhase::Expired|BatchPhase::Stale|BatchPhase::Unavailable) {
        let code=match view.phase { BatchPhase::Completed=>"succeeded",BatchPhase::Cancelled=>"cancelled",BatchPhase::Expired=>"expired",BatchPhase::Stale=>"stale",BatchPhase::Unavailable=>"unavailable",_ if !view.changed_files.is_empty()=>"partial_failure",_=>"failed" };
        let ended=task.and_then(|t|t.finished_ms).unwrap_or_else(super::super::now_ms);
        op.finish(code,json!({"batch_id":view.batch_id,"task_id":view.current_task_id,"execution_task_id":view.execution_task_id,"changed_files":view.changed_files,"cancelled":view.phase==BatchPhase::Cancelled,"cancel_requested":view.cancel_requested || task.is_some_and(|t|t.cancel_requested)}),&format!("{ended:020}"));
        let result: &mut OperationResult=op.result.as_mut().unwrap();
        result.item_results=view.files.iter().map(|f|json!({"file_id":f.file_id,"filename":f.filename,"state":f.state,"changed":view.changed_files.contains(&f.filename)})).collect();
        result.issues=view.issues.iter().map(|i|Issue{code:i.code.clone(),payload:json!({"severity":i.severity,"item_ids":i.item_ids})}).collect();
        if view.refresh_error.is_some() || task.is_some_and(|t|t.refresh_error.is_some()) {
            result.issues.push(Issue{code:"refresh_failed".into(),payload:json!({"severity":"warning"})});
        }
        if code!="succeeded" && !view.changed_files.is_empty() { result.issues.push(Issue{code:"partial_publication".into(),payload:json!({"changed_files":view.changed_files})}); }
    }
    if op.status!=OperationStatus::Finished && view.capabilities.can_cancel && !view.cancel_requested {
        let url=format!("/api/instances/{}/mods/additions/batches/{}/cancel",view.instance_id,view.batch_id);
        op.capabilities.cancel_url=Some(url.clone());
        op.capabilities.cancel_action=Some(action("POST",url,json!({"type":"object","required":["client_request_id"],"properties":{"client_request_id":{"type":"string","minLength":16,"maxLength":64,"pattern":"^[A-Za-z0-9_-]+$"}}})));
    }
    if op.status==OperationStatus::Running {
        let url=format!("/api/instances/{}/mods/additions/batches/{}",view.instance_id,view.batch_id);
        op.capabilities.resolve_url=Some(url.clone());
        op.capabilities.resolve_action=Some(action("GET",url,Value::Null));
        if view.execution_task_id.is_some() {
            if let Some(task)=task.filter(|t|t.status.active() && !t.cancel_requested && !matches!(t.phase.as_str(),"publishing"|"saving"|"finalizing")) {
                let url=format!("/api/instances/{}/mods/additions/tasks/{}/cancel",view.instance_id,task.id);
                op.capabilities.cancel_url=Some(url.clone());
                op.capabilities.cancel_action=Some(action("POST",url,Value::Null));
            }
        }
    }
    op
}

#[cfg(test)]
mod tests;
