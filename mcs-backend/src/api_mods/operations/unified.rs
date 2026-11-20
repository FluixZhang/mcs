//! Native executor adapter; batch-owned native tasks are internal steps only.
use super::*;
use crate::application::operation::{Operation,Progress,OperationLog,OperationAction};

impl Native {
    pub(super) fn unified_id(&self, view:&View)->Result<String,String> {
        let app=self.app()?;
        let mut parents=self.operation_parents.lock().unwrap_or_else(|e|e.into_inner());
        let parent=parents.entry(view.id.clone()).or_insert_with(||
            self.external_operation_parents.lock().unwrap().get(&view.source).cloned().or_else(||
                app.mod_operations().additions.operation_for_task(&view.instance_id,&view.source))).clone();
        Ok(parent.unwrap_or_else(||Operation::new(&view.instance_id,"mod_native",&view.id,native_kind(view.kind),"").id))
    }

    pub(super) async fn save_unified(&self, view:&View)->Result<(),String> {
        let app=self.app()?; let id=self.unified_id(view)?;
        if self.operation_parents.lock().unwrap().get(&view.id).is_some_and(Option::is_some) { return Ok(()); }
        let started=format!("{:020}",view.started_ms);
        let mut op=Operation::new(&view.instance_id,"mod_native",&view.id,native_kind(view.kind),&started);
        if let Ok(old)=app.operation_snapshot(&view.instance_id,&id).await {
            if old.operation.status==crate::application::OperationStatus::Finished { return Ok(()); }
            op.logs=old.operation.logs;
        }
        if self.owned_logs.lock().unwrap().contains_key(&view.id) {
            let log=OperationLog{kind:"scan".into(),id:view.id.clone(),owned:true};
            if !op.logs.contains(&log) { op.logs.push(log); }
        }
        op.context=json!({"task_id":view.id,"depends_on":view.depends_on});
        op.phase=view.phase.clone(); op.updated_at=crate::application::now();
        op.progress=Some(Progress{completed:view.completed as u64,total:Some(view.total.max(view.completed) as u64),unit:"files".into()});
        if view.active() {
            if !view.cancel_requested && !matches!(view.phase.as_str(),"saving"|"publishing") {
                let url=format!("/api/instances/{}/mods/operations/{}/cancel",view.instance_id,view.id);
                op.capabilities.cancel_url=Some(url.clone());
                op.capabilities.cancel_action=Some(OperationAction{method:"POST".into(),url,body_schema:Value::Null,identity:"admin".into()});
            }
        } else {
            let code=match view.status { Status::Succeeded=>"succeeded",Status::Cancelled=>"cancelled",Status::Interrupted=>"interrupted",_=>"failed" };
            op.finish(code,json!({"task_id":view.id,"hashed":view.hashed,"failed":view.failed,"completed":view.completed,"total":view.total}),
                &format!("{:020}",view.finished_ms.unwrap_or(view.started_ms)));
        }
        app.persist_operation(op).await.map_err(|e|e.to_string())
    }
}
fn native_kind(kind:Kind)->&'static str { match kind { Kind::Sync=>"mod_sync",Kind::Diagnose=>"mod_diagnose" } }
