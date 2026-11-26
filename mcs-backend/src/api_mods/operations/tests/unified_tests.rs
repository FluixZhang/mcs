use super::*;
use crate::application::{Operation,OperationQuery,OperationStatus};

#[tokio::test]
async fn unified_native_cancel_contract_is_real_and_terminal_log_is_durable() {
    let (base,app,_temp,transport,_ctx)=fixture().await;
    transport.slow.store(true,Ordering::SeqCst);
    let task=app.request_mod_operation("inst",Kind::Sync,"manual").await.unwrap();
    transport.began.acquire().await.unwrap().forget();
    let id=Operation::new("inst","mod_native",&task.id,"mod_sync","").id;
    let detail=app.operation("inst",&id).await.unwrap();
    assert_eq!(detail.operation.status,OperationStatus::Running);
    let action=detail.operation.capabilities.cancel_action.unwrap();
    assert_eq!(action.method,"POST"); assert_eq!(action.identity,"admin"); assert!(action.body_schema.is_null());
    let response=reqwest::Client::new().post(format!("{base}{}",action.url)).header("Cookie","mcs_session=test")
        .header("Origin","http://localhost:3000").header("X-MCS-Request","1").send().await.unwrap();
    assert_eq!(response.status(),reqwest::StatusCode::OK);
    transport.release.add_permits(20); idle(&app).await;
    let finished=app.operation("inst",&id).await.unwrap();
    assert_eq!(finished.operation.result.as_ref().unwrap().code,"cancelled");
    assert!(finished.operation.capabilities.cancel_action.is_none());
    assert_eq!(finished.operation.context["task_id"],task.id);
    assert_eq!(finished.events.len(),1); assert_eq!(finished.operation.logs.len(),1);
    let text=std::fs::read_to_string(app.get("inst").await.unwrap().metadata.instance_dir.join(format!(".mcs/operations/sync/{}.log",task.id))).unwrap();
    assert!(text.contains("操作已取消"));
    assert_eq!(app.operations(OperationQuery::default()).await.unwrap().items.len(),1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn unified_diagnose_uses_executor_ids_and_shared_manual_sync_keeps_identity() {
    let (_base,app,_temp,transport,_ctx)=fixture().await;
    transport.slow.store(true,Ordering::SeqCst);
    let sync=app.request_mod_operation("inst",Kind::Sync,"manual").await.unwrap();
    transport.began.acquire().await.unwrap().forget();
    let diagnosis=app.request_mod_operation("inst",Kind::Diagnose,"manual").await.unwrap();
    assert_eq!(diagnosis.depends_on.as_deref(),Some(sync.id.as_str()));
    transport.release.add_permits(20); idle(&app).await;
    let page=app.operations(OperationQuery::default()).await.unwrap();
    assert_eq!(page.items.len(),2);
    let diag=page.items.iter().find(|op|op.kind=="mod_diagnose").unwrap();
    assert_eq!(diag.source_id,diagnosis.id); assert_eq!(diag.context["depends_on"],sync.id);
    assert_eq!(diag.result.as_ref().unwrap().code,"succeeded");
    assert!(page.items.iter().all(|op|op.status==OperationStatus::Finished));
    app.shutdown().await.unwrap();
}

fn collision_view()->View { View{id:crate::mod_operations::operation_id("modsync"),instance_id:"inst".into(),kind:Kind::Sync,status:Status::Queued,phase:"queued".into(),source:"manual".into(),depends_on:None,started_ms:1,finished_ms:None,current_file:None,total:0,completed:0,hashed:0,failed:0,cancel_requested:false,error:None} }

#[tokio::test]
async fn unified_native_standalone_log_collision_never_claims_writes_or_deletes_existing_log() {
    let (_base,app,_temp,_transport,ctx)=fixture().await;
    let mut task=collision_view(); let native=&app.mod_operations().native;
    app.begin_scan_log("inst",&task.id,"original-not-owned\n").await.unwrap();
    let path=ctx.dir.join(format!(".mcs/operations/sync/{}.log",task.id)); let before=std::fs::read(&path).unwrap();
    assert!(Backend::begin(native.as_ref(),&task).await.is_err());
    assert!(Backend::progress(native.as_ref(),&task,"must-not-append").await.is_err());
    task.status=Status::Failed; task.finished_ms=Some(2); task.phase="finished".into();
    Backend::finish(native.as_ref(),&task).await.unwrap();
    let id=Operation::new("inst","mod_native",&task.id,"mod_sync","").id;
    assert!(app.operation("inst",&id).await.unwrap().operation.logs.is_empty());
    assert_eq!(std::fs::read(&path).unwrap(),before);
    app.delete_operation("inst",&id).await.unwrap(); assert_eq!(std::fs::read(&path).unwrap(),before);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn unified_native_batch_child_log_collision_never_claims_writes_or_deletes_existing_log() {
    use std::os::unix::fs::MetadataExt;
    let (_base,app,_temp,_transport,ctx)=fixture().await;
    let instance=app.get("inst").await.unwrap(); let meta=std::fs::metadata(&ctx.dir).unwrap();
    let mut parent=Operation::new("inst","mod_batch","collision-batch-record","mod_install_batch","1"); parent.owner_sub=Some("owner".into());
    parent.context=json!({"staging_task_ids":[],"instance_identity":{"created_at":instance.metadata.created_at,"dev":meta.dev(),"ino":meta.ino()}});
    app.persist_operation(parent.clone()).await.unwrap();
    let mut task=collision_view(); let native=&app.mod_operations().native;
    native.operation_parents.lock().unwrap().insert(task.id.clone(),Some(parent.id.clone()));
    app.begin_scan_log("inst",&task.id,"original-child-collision\n").await.unwrap();
    let path=ctx.dir.join(format!(".mcs/operations/sync/{}.log",task.id)); let before=std::fs::read(&path).unwrap();
    assert!(Backend::begin(native.as_ref(),&task).await.is_err());
    task.status=Status::Failed; task.finished_ms=Some(2); task.phase="finished".into(); Backend::finish(native.as_ref(),&task).await.unwrap();
    assert!(app.operation("inst",&parent.id).await.unwrap().operation.logs.is_empty());
    assert_eq!(app.operations(OperationQuery::default()).await.unwrap().items.len(),1);
    parent.finish("failed",json!({}),"2"); app.persist_operation(parent.clone()).await.unwrap();
    app.delete_operation_for_actor("inst",&parent.id,"owner").await.unwrap(); assert_eq!(std::fs::read(&path).unwrap(),before);
    app.shutdown().await.unwrap();
}
