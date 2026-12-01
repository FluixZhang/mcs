use super::*;
use crate::api_mods::additions::{self as additions, types::CommitRequest};
use crate::modpack::ModLoaderType;
use sha2::Digest;

async fn operation(app:&Application,source:&str,status:OperationStatus)->Operation {
    let id=Operation::new("instance","mod_local",source,"mod_local_install","").id;
    tokio::time::timeout(Duration::from_secs(15),async { loop {
        if let Ok(detail)=app.operation("instance",&id).await {
            if detail.operation.status==status { return detail.operation; }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }}).await.expect("local operation must reach expected state")
}
async fn prepared()->(Arc<Application>,tempfile::TempDir,String,Plan) {
    let (app,temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    for provider in ["mods_modrinth_enabled","mods_curseforge_enabled"] {
        app.config_store().set("fetcher",provider,crate::config::ConfigValue::Boolean(false)).await.unwrap();
    }
    let bytes=additions::tests::jar_fixture(&[("fabric.mod.json",br#"{"schemaVersion":1,"id":"fixture","version":"1.0"}"#)]);
    let svc=&app.mod_operations().additions;
    let (task,admission)=svc.reserve_upload_slot("instance").await.unwrap();
    svc.ensure_local_operation(&admission,"owner").await.unwrap();
    let receiving=operation(&app,&task.id,OperationStatus::Running).await;
    assert_eq!(receiving.context["source_task_id"],task.id);
    assert!(receiving.logs.is_empty(),"uncreated logs must never be owned");
    std::fs::write(admission.staging.as_ref().unwrap().file_path("fixture.jar"),&bytes).unwrap();
    svc.launch_upload_inspect(admission,"fixture.jar".into(),bytes.len() as u64,
        format!("{:x}",sha1::Sha1::digest(&bytes)),format!("{:x}",sha2::Sha512::digest(&bytes)),Some("owner".into()));
    let blocked=operation(&app,&task.id,OperationStatus::Blocked).await;
    assert_eq!(blocked.phase,"final_review");
    let instance=app.get("instance").await.unwrap();
    let plan=svc.get_task_for_actor(&instance,&task.id,"owner").unwrap().plan.unwrap();
    (app,temp,task.id,plan)
}

#[tokio::test]
async fn local_operation_one_row_review_commit_and_exact_cleanup() {
    let _fixture=additions::community::lock_validation_fixture().await;
    let (app,_temp,source,plan)=prepared().await;
    let svc=&app.mod_operations().additions;
    let instance=app.get("instance").await.unwrap();
    let review=operation(&app,&source,OperationStatus::Blocked).await;
    assert_eq!(review.kind,"mod_local_install");
    assert_eq!(review.context["flow"],"local_upload");
    assert!(review.context["batch_id"].is_null() && review.context["execution_task_id"].is_null());
    assert_eq!(review.context["plan_id"],plan.plan_id);
    let resolve=review.capabilities.resolve_action.as_ref().unwrap();
    assert_eq!(resolve.method,"GET"); assert!(resolve.url.ends_with(&format!("/tasks/{source}")));
    assert!(resolve.body_schema.is_null());
    assert_eq!(review.capabilities.cancel_action.as_ref().unwrap().method,"POST");
    assert!(!serde_json::to_string(&review).unwrap().contains(&plan.confirmation_token));
    assert!(app.operation_for_actor("instance",&review.id,"other").await.is_err());
    assert!(svc.get_task_for_actor(&instance,&source,"other").is_none());
    assert!(svc.list_tasks_for_actor(&instance,"other").is_empty());
    assert_eq!(app.operations(OperationQuery::default()).await.unwrap().items.len(),1);
    let request=CommitRequest{plan_id:plan.plan_id.clone(),confirmation_token:plan.confirmation_token,acknowledge_risks:plan.risks.iter().map(|r|r.code.clone()).collect()};
    let execution=svc.commit_plan("instance",request.clone(),Some("owner".into())).await.unwrap();
    assert_eq!(svc.commit_plan("instance",request,Some("owner".into())).await.unwrap().id,execution.id);
    let done=operation(&app,&source,OperationStatus::Finished).await;
    assert_eq!(done.id,review.id); assert_eq!(done.result.as_ref().unwrap().code,"succeeded");
    assert_eq!(done.context["execution_task_id"],execution.id);
    assert_eq!(done.context["source_task_id"],source);
    app.mod_operations().tasks.wait_idle().await;
    let done=operation(&app,&source,OperationStatus::Finished).await;
    assert_eq!(app.operations(OperationQuery::default()).await.unwrap().items.len(),1);
    assert!(done.logs.len()>=3);
    assert!(svc.get_task_for_actor(&instance,&execution.id,"other").is_none());
    let root=&instance.metadata.instance_dir;
    let staging=root.join(".mcs/mod-additions/staging");
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(),0);
    let owned=staging.join(&source); let unrelated=staging.join("unrelated-task");
    std::fs::create_dir(&owned).unwrap(); std::fs::write(owned.join("scratch"),b"owned").unwrap();
    std::fs::create_dir(&unrelated).unwrap(); std::fs::write(unrelated.join("keep"),b"unrelated").unwrap();
    app.delete_operation_for_actor("instance",&done.id,"owner").await.unwrap();
    assert!(app.operation("instance",&done.id).await.is_err());
    for log in done.logs.iter().filter(|log|log.owned) {
        let sub = crate::application::model::operation_log_subdir(&log.id);
        assert!(!root.join(format!(".mcs/operations/{sub}/{}.log",log.id)).exists());
    }
    assert!(!owned.exists()); assert!(unrelated.join("keep").exists());
    assert!(root.join("mods/fixture.jar").exists());
    assert!(root.join(format!(".mcs/mod-additions/plan-{}.json",plan.plan_id)).exists());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn local_operation_cancel_review_drains_lease_and_preserves_preparation_fact() {
    let _fixture=additions::community::lock_validation_fixture().await;
    let (app,_temp,source,_plan)=prepared().await;
    let svc=&app.mod_operations().additions;
    let before=operation(&app,&source,OperationStatus::Blocked).await;
    let task=svc.cancel_task("instance",&source).unwrap();
    assert_eq!(task.status,TaskStatus::Succeeded);
    let done=operation(&app,&source,OperationStatus::Finished).await;
    assert_eq!(done.id,before.id); assert_eq!(done.result.as_ref().unwrap().code,"cancelled");
    assert!(done.capabilities.cancel_action.is_none());
    let root=app.get("instance").await.unwrap().metadata.instance_dir;
    assert!(!root.join(".mcs/mod-additions/staging").join(&source).exists());
    assert!(!root.join("mods/fixture.jar").exists());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn local_operation_restart_loses_lease_not_identity_or_confirmation_authority() {
    let _fixture=additions::community::lock_validation_fixture().await;
    let (app,_temp,source,_plan)=prepared().await;
    let svc=&app.mod_operations().additions;
    let instance=app.get("instance").await.unwrap();
    let root=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).unwrap();
    let record=read(&root,&source).unwrap().unwrap();
    let restarted=Service::new(Arc::downgrade(&app));
    let projected=restarted.project_local(&instance,&root,&record).unwrap();
    assert_eq!(projected.id,record.id()); assert_eq!(projected.status,OperationStatus::Finished);
    assert_eq!(projected.result.unwrap().code,"unavailable");
    assert!(projected.capabilities.resolve_action.is_none());
    assert!(!restarted.local_has_lease(&record));
    assert!(svc.local_has_lease(&record),"read-only projection must not remove live original lease");
    app.shutdown().await.unwrap();
    let config=app.config().clone(); drop(app);
    struct Inspector;
    impl crate::application::ProcessInspector for Inspector {
        fn ensure_stopped(&self,_:&std::path::Path)->Result<(),AppError>{Ok(())}
        fn identity(&self,_:u32)->Option<String>{None}
    }
    let db=Arc::new(crate::application::SqliteStore::open(&config.database_path).await.unwrap());
    let reopened=Application::initialize_with_inspector(config,db,Arc::new(Inspector)).await.unwrap();
    let recovered=operation(&reopened,&source,OperationStatus::Finished).await;
    assert_eq!(recovered.id,record.id()); assert_eq!(recovered.result.unwrap().code,"unavailable");
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn local_operation_pending_publication_stays_blocked_and_cancelled_partial_is_explicit() {
    let _fixture=additions::community::lock_validation_fixture().await;
    let (app,_temp,source,plan)=prepared().await;
    let svc=&app.mod_operations().additions;
    let instance=app.get("instance").await.unwrap();
    let root=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).unwrap();
    let mut record=read(&root,&source).unwrap().unwrap();
    record.plan_id=Some(plan.plan_id.clone()); record.execution_task_id=Some("execution-fixture".into());
    let unknown=svc.project_local(&instance,&root,&record).unwrap();
    assert_eq!(unknown.status,OperationStatus::Blocked); assert_eq!(unknown.phase,"publication_state_unknown");
    assert!(unknown.result.is_none() && !unknown.capabilities.delete);
    let journal=additions::types::CommitJournal { includes_squaremap_config: false,task_id:"execution-fixture".into(),plan_id:plan.plan_id,started_ms:1,finished_ms:None,in_progress:true,planned_files:vec!["fixture.jar".into()],changed_files:vec!["fixture.jar".into()],failed_files:vec![],refresh_error:None};
    storage::save_commit_journal_with_root(&root,&journal).unwrap();
    let mut projected=svc.project_local(&instance,&root,&record).unwrap();
    assert_eq!(projected.status,OperationStatus::Blocked); assert_eq!(projected.phase,"recovery_required");
    assert!(projected.capabilities.resolve_url.as_ref().unwrap().ends_with("/recovery"));
    projection::local_finish(&mut projected,&record,None,"cancelled",vec!["fixture.jar".into()],true);
    assert_eq!(projected.result.as_ref().unwrap().code,"cancelled");
    assert!(projected.result.as_ref().unwrap().issues.iter().any(|i|i.code=="partial_publication"));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn local_operation_aborted_receive_has_no_owned_log_and_expiry_releases_staging() {
    let _fixture=additions::community::lock_validation_fixture().await;
    let (app,_temp,source,plan)=prepared().await;
    let svc=&app.mod_operations().additions;
    let instance=app.get("instance").await.unwrap();
    let mut internal=storage::load_plan(&instance.metadata.instance_dir,&plan.plan_id).unwrap().unwrap();
    internal.plan.expires_at_ms=1;
    storage::save_plan(&instance.metadata.instance_dir,&internal).unwrap();
    svc.instances.lock().unwrap().get_mut("instance").unwrap().plan_staging.get_mut(&plan.plan_id).unwrap().0=1;
    let expired=operation(&app,&source,OperationStatus::Finished).await;
    assert_eq!(expired.result.unwrap().code,"expired");
    assert!(!instance.metadata.instance_dir.join(".mcs/mod-additions/staging").join(&source).exists());
    let (task,admission)=svc.reserve_upload_slot("instance").await.unwrap();
    svc.ensure_local_operation(&admission,"owner").await.unwrap();
    drop(admission);
    let failed=operation(&app,&task.id,OperationStatus::Finished).await;
    assert_eq!(failed.result.unwrap().code,"failed"); assert!(failed.logs.is_empty());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn local_operation_unavailable_live_plan_stays_cancellable_until_lease_drains() {
    let _fixture=additions::community::lock_validation_fixture().await;
    let (app,_temp,source,plan)=prepared().await;
    let svc=&app.mod_operations().additions;
    let instance=app.get("instance").await.unwrap();
    let root=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).unwrap();
    let record=read(&root,&source).unwrap().unwrap();
    std::fs::remove_file(instance.metadata.instance_dir.join(format!(".mcs/mod-additions/plan-{}.json",plan.plan_id))).unwrap();
    let unavailable=svc.project_local(&instance,&root,&record).unwrap();
    assert_eq!(unavailable.status,OperationStatus::Blocked); assert_eq!(unavailable.phase,"plan_unavailable");
    assert!(unavailable.capabilities.cancel_action.is_some()); assert!(svc.local_has_lease(&record));
    svc.cancel_task("instance",&source).unwrap();
    let done=operation(&app,&source,OperationStatus::Finished).await;
    assert_eq!(done.result.unwrap().code,"cancelled"); assert!(!svc.local_has_lease(&record));
    app.shutdown().await.unwrap();
}
