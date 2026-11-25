//! One actor-bound Operation for local upload -> inspection -> plan -> publication.
//! Durable source markers are identities, never replacement execution leases.
use super::*;
use crate::application::{StoredInstance,Operation,OperationQuery,OperationStatus};
use crate::application::operation::{OperationLog,OperationAction,Issue,Progress};
use super::super::types::InternalPlan;
use serde::{Deserialize,Serialize};
use serde_json::Value;
use std::{fs::File,collections::{HashSet,BTreeSet},os::unix::fs::MetadataExt,io,time::Duration};
mod projection;
#[cfg(test)] mod tests;
const CAP:u64=64*1024;

#[derive(Clone,Serialize,Deserialize)]
struct Record {
    source_task_id:String,instance_id:String,created_at:String,dev:u64,ino:u64,actor:String,started_ms:u64,
    plan_id:Option<String>,execution_task_id:Option<String>,cancel_requested:bool,logs:Vec<String>,
}
impl Record {
    fn id(&self)->String { Operation::new(&self.instance_id,"mod_local",&self.source_task_id,"mod_local_install","").id }
    fn matches(&self,instance:&StoredInstance,root:&File,actor:&str)->bool {
        self.instance_id==instance.metadata.id && self.created_at==instance.metadata.created_at && self.actor==actor
            && root.metadata().is_ok_and(|m|(m.dev(),m.ino())==(self.dev,self.ino))
    }
    fn save(&self,root:&File)->io::Result<()> {
        storage::StorageDir::open_with_root(root,true)?.ok_or_else(||io::Error::other("local source directory unavailable"))?
            .write_json(&format!("local-install-{}.json",self.source_task_id),self,CAP as usize)
    }
}
pub(super) struct Binding { record:Mutex<Record>,root:File,instance:StoredInstance }
#[derive(Default)]
pub(super) struct Registry {
    links:HashMap<String,String>, roots:HashMap<String,String>, live:HashMap<String,Arc<Binding>>, monitors:HashSet<String>,
}
fn read(root:&File,id:&str)->io::Result<Option<Record>> {
    if !crate::application::model::valid_scan_log_id(id) { return Ok(None); }
    let Some(dir)=storage::StorageDir::open_with_root(root,false)? else { return Ok(None); };
    let record:Option<Record>=dir.read_json(&format!("local-install-{id}.json"),CAP)?;
    if record.as_ref().is_some_and(|r|r.source_task_id!=id) { return Err(io::Error::other("local source ID mismatch")); }
    Ok(record)
}

impl Service {
    pub(crate) fn operation_for_task(&self,instance:&str,task:&str)->Option<String> {
        self.operation_batch_for_task(instance,task).map(|batch|Operation::new(instance,"mod_batch",&batch,"mod_install_batch","").id)
            .or_else(||{let registry=self.local_operations.lock().unwrap(); let source=registry.roots.get(task)?; let binding=registry.live.get(source)?;
                if binding.instance.metadata.id!=instance { return None; } registry.links.get(task).cloned() })
    }
    pub(super) fn local_binding(&self,task:&str)->Option<Arc<Binding>> {
        let registry=self.local_operations.lock().unwrap();
        registry.roots.get(task).and_then(|root|registry.live.get(root)).cloned()
    }
    fn bind_local(&self,instance:StoredInstance,root:File,record:Record)->Arc<Binding> {
        let mut registry=self.local_operations.lock().unwrap(); let source=record.source_task_id.clone();
        let id=record.id(); registry.links.insert(source.clone(),id.clone()); registry.roots.insert(source.clone(),source.clone());
        if let Some(execution)=&record.execution_task_id { registry.links.insert(execution.clone(),id); registry.roots.insert(execution.clone(),source.clone()); }
        registry.live.entry(source).or_insert_with(||Arc::new(Binding{record:Mutex::new(record),root,instance})).clone()
    }
    pub(crate) async fn ensure_local_operation(self:&Arc<Self>,admission:&Admission,actor:&str)->Result<(),String> {
        admission.job.status_owner(actor);
        let task=admission.job.view(); if task.kind!=TaskKind::UploadInspect { return Ok(()); }
        if let Some(binding)=self.local_binding(&task.id) {
            if binding.record.lock().unwrap().actor!=actor { return Err("上传任务身份不匹配".into()); }
            return self.update_local(&binding).await.map(|_|()).map_err(|e|e.to_string());
        }
        let app=self.app()?; let instance=app.get(&task.instance_id).await.map_err(|e|e.to_string())?;
        let root=admission.root.try_clone().map_err(|e|e.to_string())?; let meta=root.metadata().map_err(|e|e.to_string())?;
        let record=read(&root,&task.id).map_err(|e|e.to_string())?.unwrap_or_else(||Record{source_task_id:task.id.clone(),instance_id:task.instance_id.clone(),created_at:instance.metadata.created_at.clone(),dev:meta.dev(),ino:meta.ino(),actor:actor.into(),started_ms:task.started_ms,plan_id:None,execution_task_id:None,cancel_requested:false,logs:vec![]});
        if record.source_task_id!=task.id || !record.matches(&instance,&root,actor) { return Err("上传任务身份不匹配".into()); }
        record.save(&root).map_err(|e|e.to_string())?;
        let binding=self.bind_local(instance,root,record);
        let initial=self.update_local(&binding).await.map(|_|()).map_err(|e|e.to_string());
        self.track_local(binding); initial
    }
    pub(crate) fn note_local_log_created(&self,task:&str,log:&str)->Result<(),String> {
        let Some(binding)=self.local_binding(task) else { return Ok(()); };
        let mut record=binding.record.lock().unwrap();
        if !record.logs.iter().any(|id|id==log) { record.logs.push(log.into()); record.save(&binding.root).map_err(|e|e.to_string())?; }
        Ok(())
    }
    pub(super) fn note_local_cancel(&self,task:&str) {
        let Some(binding)=self.local_binding(task) else { return; };
        let mut record=binding.record.lock().unwrap(); record.cancel_requested=true;
        if record.save(&binding.root).is_err() { tracing::warn!(task_id=%task,"Local cancellation source persistence unavailable; real executor cancellation retained"); }
    }
    pub(super) fn local_submitted(&self,plan:&InternalPlan,root:&File)->Result<Option<String>,String> {
        let Some(source)=plan.source_task_id.as_deref().filter(|_|plan.source_batch_id.is_none()) else { return Ok(None); };
        let Some(binding)=self.local_binding(source) else { return Ok(None); };
        let mut record=binding.record.lock().unwrap();
        if record.source_task_id!=source || record.actor.as_str()!=plan.actor_sub.as_deref().unwrap_or("")
            || record.instance_id!=plan.instance_id || record.created_at!=plan.instance_created_at
            || (record.dev,record.ino)!=(plan.instance_dev,plan.instance_ino) { return Err("本地计划来源身份不匹配".into()); }
        record.plan_id=Some(plan.plan.plan_id.clone()); record.execution_task_id=plan.execution_task_id.clone(); record.save(root).map_err(|e|e.to_string())?;
        let source=record.source_task_id.clone(); let op=record.id(); let execution=record.execution_task_id.clone(); drop(record);
        if let Some(execution)=execution {
            storage::StorageDir::open_with_root(root,true).map_err(|e|e.to_string())?.ok_or("本地安装索引不可用")?
                .write_json(&format!("local-task-{execution}.json"),&json!({"source_task_id":source}),4096).map_err(|e|e.to_string())?;
            let mut registry=self.local_operations.lock().unwrap(); registry.links.insert(execution.clone(),op); registry.roots.insert(execution,source.clone());
        }
        Ok(Some(source))
    }
    fn track_local(self:&Arc<Self>,binding:Arc<Binding>) {
        let source=binding.record.lock().unwrap().source_task_id.clone();
        if !self.local_operations.lock().unwrap().monitors.insert(source.clone()) { return; }
        let weak=Arc::downgrade(self); tokio::spawn(async move {
            loop {
                let Some(svc)=weak.upgrade() else { break; }; let Some(app)=svc.app.upgrade() else { break; };
                if app.is_closing() || svc.closing.load(std::sync::atomic::Ordering::Acquire) { break; }
                svc.expire_plans();
                match svc.update_local(&binding).await {
                    Ok(true)|Err(AppError::NotFound)=>break,
                    Err(AppError::Conflict(_))=>{
                        let id=binding.record.lock().unwrap().id();
                        let retained=app.operation_snapshot(&binding.instance.metadata.id,&id).await.is_ok_and(|d|d.operation.status!=OperationStatus::Finished && d.operation.cleanup==crate::application::Cleanup::Retained);
                        let same=crate::instance::manager::open_directory_nofollow(&binding.instance.metadata.instance_dir).and_then(|f|f.metadata()).ok().zip(binding.root.metadata().ok()).is_some_and(|(a,b)|(a.dev(),a.ino())==(b.dev(),b.ino()));
                        if !retained || !same { break; }
                    }
                    Err(_)=>tracing::warn!(source_task_id=%source,"Local Operation persistence unavailable; durable source retained"),
                    Ok(false)=>(),
                }
                drop(app); drop(svc); tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if let Some(svc)=weak.upgrade() { let mut registry=svc.local_operations.lock().unwrap();
                let id=binding.record.lock().unwrap().id(); registry.monitors.remove(&source); registry.live.remove(&source); registry.links.retain(|_,op|op!=&id); registry.roots.retain(|_,root|root!=&source); }
        });
    }
    pub(super) async fn update_local(&self,binding:&Binding)->Result<bool,AppError> {
        let application=self.app().map_err(|_|AppError::Unavailable)?; let app=application.as_ref();
        app.mod_task_admission(&binding.instance.metadata.id,&binding.root,|instance|async move {
            let record=binding.record.lock().unwrap().clone(); if !record.matches(&instance,&binding.root,&record.actor) { return Err(AppError::NotFound); }
            let previous=match app.operation_snapshot(&instance.metadata.id,&record.id()).await { Ok(d)=>Some(d.operation),Err(AppError::NotFound)=>None,Err(e)=>return Err(e) };
            if previous.as_ref().is_some_and(|op|op.status==OperationStatus::Finished) { return Ok(true); }
            let mut op=match self.project_local(&instance,&binding.root,&record) {
                Ok(op)=>op,Err(_)=>{ let mut op=previous.clone().ok_or(AppError::Unavailable)?; op.status=OperationStatus::Blocked; op.phase="local_state_unavailable".into(); op.blockers=vec![Issue{code:"local_state_unavailable".into(),payload:json!({})}]; op.capabilities=Default::default(); op },
            };
            {
                let mut source=binding.record.lock().unwrap(); let mut changed=false;
                if let Some(plan)=op.context["plan_id"].as_str() { if source.plan_id.as_deref()!=Some(plan) { source.plan_id=Some(plan.into()); changed=true; } }
                if let Some(execution)=op.context["execution_task_id"].as_str() { if source.execution_task_id.as_deref()!=Some(execution) { source.execution_task_id=Some(execution.into()); changed=true; } }
                if changed { source.save(&binding.root).map_err(|_|AppError::Unavailable)?; }
            }
            if let Some(previous)=previous {
                for log in previous.logs.iter().cloned() { if !op.logs.contains(&log) { op.logs.push(log); } }
                op.sequence=previous.sequence; op.updated_at=previous.updated_at.clone(); if op==previous { return Ok(false); }
            }
            op.updated_at=crate::application::now(); let finished=op.status==OperationStatus::Finished; app.persist_operation(op).await?; Ok(finished)
        }).await
    }
    pub(crate) fn refresh_local_operation_capabilities(&self,op:&mut Operation,instance:&StoredInstance) {
        if op.kind!="mod_local_install" || op.status==OperationStatus::Finished { return; }
        let projected=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).ok().and_then(|root|read(&root,&op.source_id).ok().flatten().filter(|r|r.matches(instance,&root,op.owner_sub.as_deref().unwrap_or(""))).and_then(|r|self.project_local(instance,&root,&r).ok()));
        op.capabilities=projected.map(|p|p.capabilities).unwrap_or_default(); op.capabilities.delete=false;
    }
    pub(super) fn recover_local_operations(self:&Arc<Self>) {
        let weak=Arc::downgrade(self); tokio::spawn(async move { let mut before=None; loop {
            let Some(svc)=weak.upgrade() else { return; }; let Some(app)=svc.app.upgrade() else { return; };
            if !Arc::ptr_eq(&app.mod_operations().additions,&svc) { return; }
            let Ok(page)=app.operations(OperationQuery{before,limit:Some(500),..Default::default()}).await else { return; };
            for op in page.items.into_iter().filter(|o|o.kind=="mod_local_install" && o.status!=OperationStatus::Finished) {
                let Some(actor)=op.owner_sub.as_deref() else { continue; }; let Ok(instance)=app.get(&op.instance_id).await else { continue; };
                let Ok(root)=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir) else { continue; };
                let Ok(Some(record))=read(&root,&op.source_id) else { continue; }; if !record.matches(&instance,&root,actor) { continue; }
                let binding=svc.bind_local(instance,root,record); svc.track_local(binding);
            }
            let Some(next)=page.next_before else { return; }; before=Some(next);
        }});
    }
    /// Same-owner protection for both the original task and its exact plan/execution
    /// aliases. Missing/invalid new markers fail closed; old unbound tasks are not guessed.
    pub(super) fn local_task_allowed(&self,root:Option<&File>,instance:&str,task:&TaskSummary,identity:Option<(&str,&str)>)->bool {
        let Some((created,actor))=identity else { return true; }; let Some(root)=root else { return false; };
        let read_source=||->io::Result<Option<Record>> {
            if let Some(record)=read(root,&task.id)? { return Ok(Some(record)); }
            let Some(dir)=storage::StorageDir::open_with_root(root,false)? else { return Ok(None); };
            let alias=dir.read_json::<Value>(&format!("local-task-{}.json",task.id),4096)?;
            if let Some(source)=alias.as_ref().and_then(|v|v["source_task_id"].as_str()) { return read(root,source).and_then(|r|r.ok_or_else(||io::Error::other("local source missing")).map(Some)); }
            if let Some(plan)=task.plan_id.as_ref().map(|id|dir.read_json::<InternalPlan>(&format!("plan-{id}.json"),512*1024)).transpose()?.flatten() {
                if let Some(source)=&plan.source_task_id { return read(root,source).and_then(|r|r.ok_or_else(||io::Error::other("local source missing")).map(Some)); }
            }
            Ok(None)
        };
        match read_source() {
            Ok(None)=>true,Err(_)=>false,Ok(Some(r))=>r.instance_id==instance && r.created_at==created && r.actor==actor && root.metadata().is_ok_and(|m|(m.dev(),m.ino())==(r.dev,r.ino))
                && (task.id==r.source_task_id || task.plan_id.as_ref().is_some_and(|id|r.plan_id.as_ref()==Some(id)) || r.execution_task_id.as_ref()==Some(&task.id)),
        }
    }
    pub(crate) fn cleanup_local_operation(&self,instance:&StoredInstance,op:&Operation)->io::Result<()> {
        if op.kind!="mod_local_install" { return Ok(()); }
        if op.status!=OperationStatus::Finished || self.busy(&op.instance_id) { return Err(io::Error::other("local executor still active")); }
        let lock=self.plan_lock(&op.instance_id); let _guard=lock.try_lock().map_err(|_|io::Error::other("local admission in progress"))?;
        let root=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir)?;
        let record=read(&root,&op.source_id)?.ok_or_else(||io::Error::other("local source ownership unavailable"))?;
        if !record.matches(instance,&root,op.owner_sub.as_deref().unwrap_or("")) || record.id()!=op.id { return Err(io::Error::other("local source identity mismatch")); }
        if self.local_has_lease(&record) { return Err(io::Error::other("local staging still leased")); }
        if storage::load_commit_journal_with_root(&root).map_err(io::Error::other)?.is_some_and(|j|j.in_progress) { return Err(io::Error::other("publication recovery pending")); }
        super::super::staging::cleanup_exact_operation_tasks(&root,&BTreeSet::from([record.source_task_id]))
    }
}
