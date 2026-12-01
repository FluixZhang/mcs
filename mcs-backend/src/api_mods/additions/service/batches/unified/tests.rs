use super::*;
use super::super::tests as flow;
use crate::{api_mods::additions::{self as additions,types::{CommitRequest,TaskKind,TaskStatus,CommitJournal}},modpack::ModLoaderType};

async fn operation(app:&Application,batch:&str,status:OperationStatus,phase:Option<&str>)->Operation {
    let id=Operation::new("instance","mod_batch",batch,"mod_install_batch","").id;
    tokio::time::timeout(Duration::from_secs(15),async { loop {
        if let Ok(detail)=app.operation("instance",&id).await {
            if detail.operation.status==status && phase.is_none_or(|p|p==detail.operation.phase) { return detail.operation; }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }}).await.expect("unified batch projection must catch up")
}
async fn fixture()->(Arc<Application>,tempfile::TempDir) {
    let (app,temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    for provider in ["mods_modrinth_enabled","mods_curseforge_enabled"] {
        app.config_store().set("fetcher",provider,crate::config::ConfigValue::Boolean(false)).await.unwrap();
    }
    (app,temp)
}

async fn delete_http(app:Arc<Application>,id:&str)->axum::http::StatusCode {
    use crate::auth::{Actor,Authenticator,AuthError};
    use axum::{body::Body,http::Request}; use tower::ServiceExt;
    struct Auth;
    #[async_trait::async_trait]
    impl Authenticator for Auth { async fn authenticate(&self,_:&str)->Result<Actor,AuthError> { Ok(Actor{sub:"owner".into(),username:"owner".into()}) } }
    crate::api::router(app,Arc::new(Auth),"http://operation-test".into()).oneshot(
        Request::builder().method("DELETE").uri(format!("/api/instances/instance/operations/{id}"))
        .header("Cookie","mcs_session=test").header("Origin","http://operation-test").header("X-MCS-Request","1")
        .body(Body::empty()).unwrap()).await.unwrap().status()
}

#[tokio::test]
async fn unified_batch_all_steps_are_one_owner_scoped_row_and_delete_keeps_installed_files_and_journal() {
    let _validation=additions::community::lock_validation_fixture().await;
    let (app,_temp)=fixture().await;
    let root=app.get("instance").await.unwrap().metadata.instance_dir;
    std::fs::create_dir(root.join("mods")).unwrap(); std::fs::write(root.join("mods/base.jar"),flow::jar("base",json!({}))).unwrap();
    let bytes=flow::jar("selection_root",json!({}));
    let (request,_,view)=flow::preview(&app,flow::catalog(&[("Root",&bytes,json!([]))])).await;
    let selected=operation(&app,&view.batch_id,OperationStatus::Blocked,Some("selection_ready")).await;
    assert_eq!(selected.source_id,view.batch_id); assert_eq!(selected.context["batch_id"],view.batch_id);
    assert_eq!(selected.capabilities.resolve_action.as_ref().unwrap().method,"GET");
    assert!(selected.capabilities.cancel_action.as_ref().unwrap().body_schema.to_string().contains("client_request_id"));
    let other=app.operations(OperationQuery{actor_sub:Some("other".into()),..Default::default()}).await.unwrap(); assert!(other.items.is_empty());
    assert!(app.operation_for_actor("instance",&selected.id,"other").await.is_err());
    let serialized=serde_json::to_string(&selected).unwrap(); assert!(!serialized.contains("owner_sub")); assert!(!serialized.contains("selection_token"));
    let waiting=flow::start(&app,&view).await;
    let missing=operation(&app,&view.batch_id,OperationStatus::Blocked,Some("awaiting_files")).await;
    assert_eq!(selected.id,missing.id); assert_eq!(missing.blockers[0].code,"missing_files");
    assert_eq!(app.operations(OperationQuery::default()).await.unwrap().items.len(),1,"owned native scans must not become duplicate top-level operations");
    let (status,_)=flow::upload(&flow::router(app.clone()),&waiting,&additions::types::secure_random_token(),&bytes).await; assert_eq!(status,axum::http::StatusCode::ACCEPTED);
    let ready=flow::wait(&app.mod_operations().additions,&app,&view.batch_id).await;
    let review=operation(&app,&view.batch_id,OperationStatus::Blocked,Some("final_review")).await; assert!(!review.context["plan_id"].is_null());
    let plan=ready.plan.unwrap();
    let req=CommitRequest{plan_id:plan.plan_id,confirmation_token:plan.confirmation_token,acknowledge_risks:plan.risks.iter().map(|r|r.code.clone()).collect()};
    let execution=app.mod_operations().additions.commit_plan("instance",req.clone(),Some("owner".into())).await.unwrap();
    let repeated=app.mod_operations().additions.commit_plan("instance",req,Some("owner".into())).await.unwrap(); assert_eq!(execution.id,repeated.id);
    flow::wait(&app.mod_operations().additions,&app,&view.batch_id).await;
    let finished=operation(&app,&view.batch_id,OperationStatus::Finished,None).await;
    assert_eq!(finished.id,selected.id); assert_eq!(finished.result.as_ref().unwrap().code,"succeeded");
    assert_eq!(finished.context["execution_task_id"],execution.id);
    app.mod_operations().tasks.wait_idle().await;
    let finished=operation(&app,&view.batch_id,OperationStatus::Finished,None).await;
    assert_eq!(app.operations(OperationQuery::default()).await.unwrap().items.len(),1);
    let detail=app.operation("instance",&finished.id).await.unwrap();
    assert!(detail.events.iter().any(|e|e.kind=="mod_install_success")); assert!(finished.logs.len()>=3);
    let pinned=crate::instance::manager::open_directory_nofollow(&root).unwrap();
    let before=serde_json::to_value(additions::storage::load_commit_journal_with_root(&pinned).unwrap()).unwrap();
    let staging=root.join(".mcs/mod-additions/staging");
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(),0,"successful executor must drain its actual staging before Finished");
    // Simulate a previous RAII cleanup failure at this exact admitted stage,
    // plus a bounded file-index spool. An unrelated task remains untouched.
    let owned=staging.join(waiting.current_task_id.as_deref().unwrap());
    let spool=staging.join(format!("{}-0",waiting.current_task_id.as_deref().unwrap()));
    for path in [&owned,&spool] { std::fs::create_dir(path).unwrap(); std::fs::write(path.join("leftover.jar"),b"scratch").unwrap(); }
    let unrelated=staging.join("another-task"); std::fs::create_dir(&unrelated).unwrap(); std::fs::write(unrelated.join("keep"),b"other owner").unwrap();
    assert_eq!(delete_http(app.clone(),&finished.id).await,204);
    assert!(!owned.exists() && !spool.exists()); assert!(unrelated.join("keep").exists());
    for log in finished.logs.iter().filter(|log|log.owned) { let sub = crate::application::model::operation_log_subdir(&log.id); assert!(!root.join(format!(".mcs/operations/{sub}/{}.log",log.id)).exists()); }
    assert_eq!(std::fs::read(root.join("mods/root.jar")).unwrap(),bytes);
    assert_eq!(serde_json::to_value(additions::storage::load_commit_journal_with_root(&pinned).unwrap()).unwrap(),before,"DELETE must neither create nor remove a journal");
    let dir=additions::storage::StorageDir::open_with_root(&pinned,false).unwrap().unwrap();
    assert!(dir.path().join(format!("batch-{}.json",view.batch_id)).exists());
    let instance=app.get("instance").await.unwrap();
    app.mod_operations().additions.batch_request(&instance,&request.client_request_id,"owner").unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(app.operation("instance",&finished.id).await.is_err(),"receipt replay must not resurrect a deleted Operation");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn unified_batch_cancel_uses_real_nonce_body_and_other_actor_cannot_cancel_task() {
    use axum::{body::Body,http::Request,Extension}; use tower::ServiceExt;
    let (app,_temp)=fixture().await; let bytes=flow::jar("selection_root",json!({}));
    let (_,_,view)=flow::preview(&app,flow::catalog(&[("Root",&bytes,json!([]))])).await;
    let row=operation(&app,&view.batch_id,OperationStatus::Blocked,Some("selection_ready")).await;
    let other=additions::routes().with_state(Arc::new(crate::api_mods::ModsState{app:app.clone()}))
        .layer(Extension(crate::auth::Actor{sub:"other".into(),username:"other".into()}));
    let response=other.oneshot(Request::builder().method("POST").uri(format!("/api/instances/instance/mods/additions/tasks/{}/cancel",view.current_task_id.unwrap())).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(),404);
    let action=row.capabilities.cancel_action.unwrap();
    let body=json!({"client_request_id":additions::types::secure_random_token()});
    let response=flow::router(app.clone()).oneshot(Request::builder().method(action.method.as_str()).uri(action.url).header("content-type","application/json").body(Body::from(body.to_string())).unwrap()).await.unwrap();
    assert_eq!(response.status(),202);
    let cancelled=operation(&app,&view.batch_id,OperationStatus::Finished,None).await;
    assert_eq!(cancelled.result.as_ref().unwrap().code,"cancelled"); assert!(cancelled.capabilities.cancel_action.is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn unified_batch_restart_reports_real_unavailable_lease_without_restoring_authority() {
    use crate::application::{ApplicationConfig,SqliteStore,ProcessInspector}; use std::path::Path;
    struct Inspector; impl ProcessInspector for Inspector { fn ensure_stopped(&self,_:&Path)->Result<(),AppError>{Ok(())} fn identity(&self,_:u32)->Option<String>{None} }
    let (app,_temp)=fixture().await; let bytes=flow::jar("selection_root",json!({}));
    let (_,_,view)=flow::preview(&app,flow::catalog(&[("Root",&bytes,json!([]))])).await;
    let initial=operation(&app,&view.batch_id,OperationStatus::Blocked,Some("selection_ready")).await;
    let config:ApplicationConfig=app.config().clone();
    app.shutdown().await.unwrap(); drop(app); tokio::time::sleep(Duration::from_millis(200)).await;
    let db=Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let app=Application::initialize_with_inspector(config,db,Arc::new(Inspector)).await.unwrap();
    let historical=operation(&app,&view.batch_id,OperationStatus::Finished,None).await;
    assert_eq!(historical.id,initial.id); assert_eq!(historical.result.unwrap().code,"unavailable");
    assert!(historical.capabilities.resolve_action.is_none());
    let source=app.mod_operations().additions.batch_view(&app.get("instance").await.unwrap(),&view.batch_id,"owner").unwrap();
    assert!(!source.capabilities.can_acquire && source.selection_token.is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn unified_batch_warning_result_is_succeeded_and_never_copies_raw_refresh_error() {
    let (app,_temp)=fixture().await; let bytes=flow::jar("selection_root",json!({}));
    let (_,_,mut view)=flow::preview(&app,flow::catalog(&[("Root",&bytes,json!([]))])).await;
    view.phase=BatchPhase::Completed; view.refresh_error=Some("private-refresh-error-sentinel".into());
    let op=project(&view,None,"owner");
    assert_eq!(op.result.as_ref().unwrap().code,"succeeded"); assert!(op.result.as_ref().unwrap().issues.iter().any(|i|i.code=="refresh_failed"));
    assert!(!serde_json::to_string(&op).unwrap().contains("private-refresh-error-sentinel"));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn unified_batch_delete_retries_symlink_failure_and_preserves_completed_journal() {
    use std::os::unix::fs::symlink;
    let (app,_temp)=fixture().await; let bytes=flow::jar("selection_root",json!({}));
    let (_,_,view)=flow::preview(&app,flow::catalog(&[("Root",&bytes,json!([]))])).await;
    let waiting=flow::start(&app,&view).await;
    let root=app.get("instance").await.unwrap().metadata.instance_dir;
    let staging=root.join(".mcs/mod-additions/staging");
    assert!(std::fs::read_dir(&staging).unwrap().count()>0);
    app.mod_operations().additions.cancel_batch("instance",&view.batch_id,super::super::types::CancelBatchRequest{client_request_id:additions::types::secure_random_token()},"owner").await.unwrap();
    let ended=operation(&app,&view.batch_id,OperationStatus::Finished,None).await;
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(),0,"cancel must drain staging before terminal publication");
    let owned=staging.join(waiting.current_task_id.as_deref().unwrap());
    let outside=tempfile::tempdir().unwrap(); std::fs::write(outside.path().join("keep"),b"outside").unwrap();
    symlink(outside.path(),&owned).unwrap();
    let pinned=crate::instance::manager::open_directory_nofollow(&root).unwrap();
    // A retained completed journal is not a cleanup resource. Pending ones are
    // covered by publication recovery and must block deletion entirely.
    let journal=CommitJournal { includes_squaremap_config: false,task_id:waiting.current_task_id.clone().unwrap(),plan_id:"retained-completed-fixture".into(),started_ms:1,finished_ms:Some(2),in_progress:false,planned_files:vec![],changed_files:vec![],failed_files:vec![],refresh_error:None};
    additions::storage::save_commit_journal_with_root(&pinned,&journal).unwrap();
    let before=serde_json::to_value(&journal).unwrap();
    assert_eq!(delete_http(app.clone(),&ended.id).await,409);
    assert_eq!(app.operation("instance",&ended.id).await.unwrap().operation.cleanup,crate::application::Cleanup::Failed);
    assert_eq!(std::fs::read(outside.path().join("keep")).unwrap(),b"outside");
    std::fs::remove_file(&owned).unwrap(); std::fs::create_dir(&owned).unwrap(); std::fs::write(owned.join("leftover"),b"scratch").unwrap();
    assert_eq!(delete_http(app.clone(),&ended.id).await,204); assert!(!owned.exists());
    assert_eq!(serde_json::to_value(additions::storage::load_commit_journal_with_root(&pinned).unwrap().unwrap()).unwrap(),before);
    assert_eq!(std::fs::read(outside.path().join("keep")).unwrap(),b"outside");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn unified_batch_retries_audit_persistence_from_durable_executor_state() {
    let (app,_temp)=fixture().await; let bytes=flow::jar("selection_root",json!({}));
    let (_,_,view)=flow::preview(&app,flow::catalog(&[("Root",&bytes,json!([]))])).await;
    let initial=operation(&app,&view.batch_id,OperationStatus::Blocked,Some("selection_ready")).await;
    let db=rusqlite::Connection::open(&app.config().database_path).unwrap();
    db.execute_batch("CREATE TRIGGER fail_operation_snapshot BEFORE UPDATE OF status ON operations BEGIN SELECT RAISE(ABORT,'fixture audit unavailable'); END;").unwrap();
    let waiting=flow::start(&app,&view).await; assert_eq!(waiting.phase,BatchPhase::AwaitingFiles);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(app.operation("instance",&initial.id).await.unwrap().operation.phase,"selection_ready");
    db.execute_batch("DROP TRIGGER fail_operation_snapshot;").unwrap(); drop(db);
    let caught_up=operation(&app,&view.batch_id,OperationStatus::Blocked,Some("awaiting_files")).await; assert_eq!(caught_up.id,initial.id);
    app.mod_operations().additions.cancel_batch("instance",&view.batch_id,super::super::types::CancelBatchRequest{client_request_id:additions::types::secure_random_token()},"owner").await.unwrap();
    operation(&app,&view.batch_id,OperationStatus::Finished,None).await;
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn unified_batch_pending_publication_survives_restart_and_requires_explicit_recovery() {
    use crate::application::{ApplicationConfig,SqliteStore,ProcessInspector}; use std::path::Path;
    struct Inspector; impl ProcessInspector for Inspector { fn ensure_stopped(&self,_:&Path)->Result<(),AppError>{Ok(())} fn identity(&self,_:u32)->Option<String>{None} }
    let _validation=additions::community::lock_validation_fixture().await;
    let (app,_temp)=fixture().await; let bytes=flow::jar("selection_root",json!({}));
    let (_,_,view)=flow::preview(&app,flow::catalog(&[("Root",&bytes,json!([]))])).await;
    let waiting=flow::start(&app,&view).await;
    let (status,_)=flow::upload(&flow::router(app.clone()),&waiting,&additions::types::secure_random_token(),&bytes).await; assert_eq!(status,202);
    let ready=flow::wait(&app.mod_operations().additions,&app,&view.batch_id).await;
    operation(&app,&view.batch_id,OperationStatus::Blocked,Some("final_review")).await;
    let instance=app.get("instance").await.unwrap(); let root=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).unwrap();
    let svc=app.mod_operations().additions.clone();
    let mut task=svc.get_task_for_actor(&instance,ready.current_task_id.as_deref().unwrap(),"owner").unwrap();
    let plan_id=ready.plan.unwrap().plan_id;
    // Reproduce the durable state left by an interrupted publisher: exact task,
    // batch, plan, inode and journal bindings, not an inferred timestamp group.
    task.kind=TaskKind::Install; task.status=TaskStatus::Failed; task.plan_id=Some(plan_id.clone()); task.changed_files=Some(vec!["root.jar".into()]); task.plan=None;
    let dir=additions::storage::StorageDir::open_with_root(&root,false).unwrap().unwrap(); dir.write_json(&format!("{}.json",task.id),&task,128*1024).unwrap();
    {
        let live=svc.batches.live.lock().unwrap(); let batch=live.get(&view.batch_id).unwrap(); let mut record=batch.record.lock().unwrap();
        record.phase=BatchPhase::Submitted; record.execution_task_id=Some(task.id.clone()); record.current_task_id=Some(task.id.clone()); record.worker_active=false; record.save(&root).unwrap();
    }
    std::fs::create_dir_all(instance.metadata.instance_dir.join("mods")).unwrap(); std::fs::write(instance.metadata.instance_dir.join("mods/root.jar"),&bytes).unwrap();
    let journal=CommitJournal { includes_squaremap_config: false,task_id:task.id.clone(),plan_id,started_ms:1,finished_ms:None,in_progress:true,planned_files:vec!["root.jar".into()],changed_files:vec!["root.jar".into()],failed_files:vec![],refresh_error:None};
    additions::storage::save_commit_journal_with_root(&root,&journal).unwrap();
    let blocked=operation(&app,&view.batch_id,OperationStatus::Blocked,Some("recovery_required")).await;
    assert_eq!(blocked.blockers[0].code,"publication_recovery_required"); assert!(blocked.result.is_none());
    assert!(blocked.capabilities.resolve_url.as_ref().unwrap().ends_with("/mods/additions/recovery"));
    let config:ApplicationConfig=app.config().clone(); app.shutdown().await.unwrap(); drop(svc); drop(app); tokio::time::sleep(Duration::from_millis(200)).await;
    let db=Arc::new(SqliteStore::open(&config.database_path).await.unwrap()); let app=Application::initialize_with_inspector(config,db,Arc::new(Inspector)).await.unwrap();
    let after_restart=operation(&app,&view.batch_id,OperationStatus::Blocked,Some("recovery_required")).await; assert_eq!(after_restart.id,blocked.id);
    assert_eq!(delete_http(app.clone(),&blocked.id).await,409);
    assert!(additions::storage::load_commit_journal_with_root(&root).unwrap().unwrap().in_progress);
    let svc=app.mod_operations().additions.clone(); let recovery=svc.get_recovery_status("instance",Some("owner")).await.unwrap();
    assert!(recovery.has_pending && recovery.can_accept && !recovery.can_rollback);
    let accepted=svc.confirm_recovery("instance",additions::types::RecoveryConfirmRequest{action:"accept".into(),confirm_token:recovery.confirm_token.unwrap(),expires_at_ms:recovery.expires_at_ms.unwrap()},Some("owner".into())).await.unwrap();
    assert!(accepted.cleared_journal);
    let finished=operation(&app,&view.batch_id,OperationStatus::Finished,None).await;
    assert_eq!(finished.id,blocked.id); assert_eq!(finished.result.as_ref().unwrap().code,"partial_failure");
    assert!(finished.result.as_ref().unwrap().issues.iter().any(|i|i.code=="partial_publication"));
    assert_eq!(std::fs::read(instance.metadata.instance_dir.join("mods/root.jar")).unwrap(),bytes);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn unified_cancelled_publication_keeps_cancellation_and_partial_effects() {
    let (app,_temp)=fixture().await; let bytes=flow::jar("selection_root",json!({}));
    let (_,_,mut view)=flow::preview(&app,flow::catalog(&[("Root",&bytes,json!([]))])).await;
    let root=crate::instance::manager::open_directory_nofollow(&app.get("instance").await.unwrap().metadata.instance_dir).unwrap();
    let changed=vec!["retained.jar".into()];
    let execution=super::super::execution_views::project(&root,"cancelled-task",Some("cancelled-plan"),Some(TaskStatus::Cancelled),false,Some(&changed));
    assert_eq!(execution.phase,BatchPhase::Cancelled); assert_eq!(execution.task_phase(),"cancelled"); assert_eq!(execution.changed_files,changed);
    view.phase=execution.phase; view.changed_files=execution.changed_files; view.cancel_requested=true;
    let op=project(&view,None,"owner"); let result=op.result.unwrap();
    assert_eq!(result.code,"cancelled"); assert_eq!(result.payload["cancelled"],true); assert_eq!(result.payload["cancel_requested"],true);
    assert!(result.issues.iter().any(|i|i.code=="partial_publication"));
    app.shutdown().await.unwrap();
}
