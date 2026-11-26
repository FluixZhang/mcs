//! Focused Operation contract/persistence/safety tests. All fixtures use tempdirs.
use super::*;
use super::tests::{instance,run,event};
use crate::application::operation::*;
use serde_json::json;

use axum::{body::{Body,to_bytes},http::Request};
use tower::ServiceExt;

async fn http_fixture() -> (tempfile::TempDir, Arc<SqliteStore>, Arc<crate::application::Application>, axum::Router) {
    use crate::{application::{Application,ApplicationConfig,ProcessInspector,AppError},auth::{Actor,Authenticator,AuthError}};
    struct Inspector;
    impl ProcessInspector for Inspector {
        fn ensure_stopped(&self,_:&Path)->Result<(),AppError>{Ok(())}
        fn identity(&self,_:u32)->Option<String>{None}
    }
    struct Auth;
    #[async_trait]
    impl Authenticator for Auth {
        async fn authenticate(&self,_:&str)->Result<Actor,AuthError>{Ok(Actor{sub:"test".into(),username:"test".into()})}
    }
    let (temp,db,_)=fixture().await;
    let db=Arc::new(db);
    let app=Application::initialize_with_inspector(ApplicationConfig{database_path:temp.path().join("state/db.sqlite"),instances_root:temp.path().join("instances"),java_roots:vec![]},db.clone(),Arc::new(Inspector)).await.unwrap();
    let router=crate::api::router(app.clone(),Arc::new(Auth),"http://test".into());
    (temp, db, app, router)
}

fn make(method:&str,path:&str,auth:bool,csrf:bool) -> Request<Body> {
    let mut request=Request::builder().method(method).uri(path);
    if auth { request=request.header("Cookie","mcs_session=test"); }
    if csrf { request=request.header("Origin","http://test").header("X-MCS-Request","1"); }
    request.body(Body::empty()).unwrap()
}

async fn fixture() -> (tempfile::TempDir,SqliteStore,StoredInstance) {
    let temp=tempfile::tempdir().unwrap();
    let db=SqliteStore::open(temp.path().join("state/db.sqlite")).await.unwrap();
    let instance=instance(&temp.path().join("instances"),"one");
    db.insert_instance(instance.clone()).await.unwrap();
    (temp,db,instance)
}

#[tokio::test]
async fn operation_run_is_one_row_and_deleted_replays_do_not_resurrect() {
    let (_temp,db,instance)=fixture().await;
    let mut run=run("reliable-run-id","one");
    db.begin_run(&instance,&run).await.unwrap();
    let op=Operation::from_run(&run);
    assert!(db.prepare_operation_delete("one",&op.id).await.is_err());
    db.append_event(event("one","start",Some("12345-0"),json!({"unified_operation_id":op.id,"operation_log_reliable":true}))).await.unwrap();
    // Log IDs and run IDs differ. A timestamp-looking unrelated event is NOT grouped.
    db.append_event(event("one","start",Some("12345-99"),json!({}))).await.unwrap();
    run.outcome="stopped".into(); run.ended_at=Some("2".into()); run.exit_code=Some(0);
    db.save_state(&instance,&run).await.unwrap();
    db.append_event(event("one","stop",Some("12345-0"),json!({"unified_operation_id":op.id}))).await.unwrap();
    let detail=db.operation_detail("one",&op.id).await.unwrap();
    assert_eq!(detail.operation.status,OperationStatus::Finished);
    assert_eq!(detail.operation.result.unwrap().code,"stopped");
    assert_eq!(detail.operation.logs[0].id,"12345-0");
    assert_eq!(detail.events.len(),2);
    assert_eq!(db.list_operations(OperationQuery::default()).await.unwrap().items.len(),1);
    db.prepare_operation_delete("one",&op.id).await.unwrap();
    db.complete_operation_delete("one",&op.id,true).await.unwrap();
    db.save_state(&instance,&run).await.unwrap();
    db.append_event(event("one","stop",Some("12345-0"),json!({"unified_operation_id":op.id}))).await.unwrap();
    assert!(matches!(db.save_operation(op).await,Err(StoreError::Conflict(_))));
    assert!(db.list_operations(OperationQuery::default()).await.unwrap().items.is_empty());
    assert_eq!(db.list_runs("one",10).await.unwrap().len(),1);
}

#[tokio::test]
async fn operation_three_states_cursor_summary_and_identity() {
    let (_temp,db,_)=fixture().await;
    let mut first=Operation::new("one","test","a","install_mods","1");
    db.save_operation(first.clone()).await.unwrap();
    let mut blocked=Operation::new("one","test","b","install_mods","1");
    blocked.status=OperationStatus::Blocked;
    assert!(db.save_operation(blocked.clone()).await.is_err());
    blocked.blockers.push(Issue{code:"review_required".into(),payload:json!({"items":2})});
    db.save_operation(blocked.clone()).await.unwrap();
    let summary=db.activity_summary().await.unwrap();
    assert_eq!((summary.running,summary.blocked),(1,1));
    let page=db.list_operations(OperationQuery{limit:Some(1),..Default::default()}).await.unwrap();
    assert_eq!(page.items[0].id,blocked.id);
    let next=db.list_operations(OperationQuery{before:page.next_before,limit:Some(1),..Default::default()}).await.unwrap();
    assert_eq!(next.items[0].id,first.id); assert!(next.next_before.is_none());
    let mut wrong=first.clone(); wrong.kind="another".into();
    assert!(db.save_operation(wrong).await.is_err());
    first.finish("succeeded",json!({"installed":2}),"3");
    first.result.as_mut().unwrap().issues.push(Issue{code:"refresh_failed".into(),payload:json!({})});
    db.save_operation(first.clone()).await.unwrap();
    let result=db.operation_detail("one",&first.id).await.unwrap().operation.result.unwrap();
    assert_eq!(result.code,"succeeded"); assert_eq!(result.issues[0].code,"refresh_failed");
    assert!(matches!(db.operation_detail("another-instance",&first.id).await,Err(StoreError::NotFound(_))));
    first.status=OperationStatus::Running; first.result=None; first.finished_at=None; first.capabilities.delete=false;
    assert!(db.save_operation(first).await.is_err());
}

#[tokio::test]
async fn operation_delete_failure_is_retryable_and_excludes_late_writers() {
    let (temp,db,_)=fixture().await;
    let mut op=Operation::new("one","test","a","sync","1");
    op.finish("succeeded",json!({}),"2");
    db.save_operation(op.clone()).await.unwrap();
    db.prepare_operation_delete("one",&op.id).await.unwrap();
    assert!(db.save_operation(op.clone()).await.is_err());
    assert!(db.append_event(event("one","mod_sync",None,json!({"unified_operation_id":op.id}))).await.is_err());
    db.complete_operation_delete("one",&op.id,false).await.unwrap();
    let reopened=SqliteStore::open(temp.path().join("state/db.sqlite")).await.unwrap();
    assert_eq!(reopened.operation_detail("one",&op.id).await.unwrap().operation.cleanup,Cleanup::Failed);
    assert_eq!(reopened.activity_summary().await.unwrap().cleanup_pending,1);
    reopened.prepare_operation_delete("one",&op.id).await.unwrap();
    reopened.complete_operation_delete("one",&op.id,true).await.unwrap();
    assert!(reopened.operation_detail("one",&op.id).await.is_err());
}

#[tokio::test]
async fn operation_shared_log_is_preserved_and_ownership_cannot_be_dropped() {
    let (_temp,db,_)=fixture().await;
    let mut owner=Operation::new("one","test","a","sync","1");
    owner.logs.push(OperationLog{kind:"scan".into(),id:"modsync-1-1".into(),owned:true});
    db.save_operation(owner.clone()).await.unwrap();
    let mut lost=owner.clone(); lost.logs.clear(); assert!(db.save_operation(lost).await.is_err());
    let mut shared=Operation::new("one","test","b","diagnose","1");
    shared.logs=owner.logs.clone(); assert!(db.save_operation(shared.clone()).await.is_err());
    shared.logs[0].owned=false; db.save_operation(shared).await.unwrap();
    owner.finish("succeeded",json!({}),"2"); db.save_operation(owner.clone()).await.unwrap();
    let cleanup=db.prepare_operation_delete("one",&owner.id).await.unwrap();
    assert!(!cleanup.logs[0].owned);
}

#[tokio::test]
async fn legacy_sweep_keeps_live_log_and_events_appended_after_admission() {
    let (_temp, db, _) = fixture().await;
    db.append_event(event("one", "retired", None, json!({}))).await.unwrap();
    let watermark = db.append_event(event("one", "current_log", Some("17"), json!({}))).await.unwrap().id;
    db.append_event(event("one", "later", None, json!({}))).await.unwrap();
    assert_eq!(db.clear_legacy_events("one", watermark, Some("17".into())).await.unwrap(), 1);
    assert_eq!(db.clear_legacy_events("one", watermark, Some("17".into())).await.unwrap(), 0);
    let remaining = db.list_events("one", 10).await.unwrap();
    assert_eq!(remaining.iter().map(|e|e.kind.as_str()).collect::<Vec<_>>(), ["later", "current_log"]);
}

#[tokio::test]
async fn operation_recovery_never_invents_crash_and_keeps_finished_result() {
    let (_temp,db,instance)=fixture().await;
    let run=run("known-run","one"); db.begin_run(&instance,&run).await.unwrap();
    let mut op=Operation::new("one","test","a","mod_sync","1");
    db.save_operation(op.clone()).await.unwrap();
    op=Operation::new("one","test","b","sync","1");
    op.finish("succeeded",json!({}),"2"); db.save_operation(op.clone()).await.unwrap();
    db.recover_operations().await.unwrap();
    let all=db.list_operations(OperationQuery::default()).await.unwrap();
    assert_eq!(all.items.len(),3);
    assert_eq!(all.items.iter().filter(|op|op.result.as_ref().unwrap().code=="interrupted").count(),2);
    assert_eq!(db.operation_detail("one",&op.id).await.unwrap().operation.result.unwrap().code,"succeeded");
    assert_eq!(db.list_runs("one",10).await.unwrap()[0].pid,Some(u32::MAX));
}

#[tokio::test]
async fn operation_v2_migration_groups_only_exact_run_evidence() {
    let (temp,db,instance)=fixture().await;
    let mut run=run("run-id","one"); run.outcome="stopped".into(); run.ended_at=Some("2".into());
    db.begin_run(&instance,&run).await.unwrap();
    db.append_event(event("one","start",Some("12345"),json!({}))).await.unwrap();
    db.append_event(event("one","stop",Some("12345"),json!({"run_id":"run-id"}))).await.unwrap();
    db.append_event(event("one","delete_failed",None,json!({}))).await.unwrap();
    db.execute(|db| { db.execute_batch("DROP TABLE login_sessions; DROP TABLE users; DROP TABLE backup_settings; DROP TABLE daily_restart_settings; DROP TABLE operation_owners; DROP TABLE operation_events; DROP TABLE operation_logs; DROP TABLE operations; DROP TABLE operation_tombstones; PRAGMA user_version=2;").map_err(database_error) }).await.unwrap();
    drop(db);
    let db=SqliteStore::open(temp.path().join("state/db.sqlite")).await.unwrap();
    let all=db.list_operations(OperationQuery::default()).await.unwrap(); assert_eq!(all.items.len(),1);
    let detail=db.operation_detail("one",&all.items[0].id).await.unwrap();
    assert_eq!(detail.events.len(),1); assert_eq!(detail.events[0].kind,"stop");
    assert!(detail.operation.logs.is_empty());
}

#[tokio::test]
async fn operation_run_write_rollback_keeps_lifecycle_atomic() {
    let (_temp,db,instance)=fixture().await;
    db.execute(|db|db.execute_batch("CREATE TRIGGER reject_operations BEFORE INSERT ON operations BEGIN SELECT RAISE(ABORT,'fixture'); END;").map_err(database_error)).await.unwrap();
    let mut changed=instance.clone(); changed.metadata.state=crate::instance::InstanceState::Starting;
    assert!(db.begin_run(&changed,&run("new-run","one")).await.is_err());
    assert!(db.list_runs("one",10).await.unwrap().is_empty());
    assert_eq!(db.get_instance("one").await.unwrap().metadata.state,instance.metadata.state);
}

#[tokio::test]
async fn bulk_clear_preserves_live_work_and_runtime_logs() {
    let (temp, db, app, router) = http_fixture().await;
    let one = db.get_instance("one").await.unwrap();
    let two = instance(&temp.path().join("instances"), "two");
    db.insert_instance(two).await.unwrap();
    let root = &one.metadata.instance_dir;
    std::fs::create_dir_all(root.join(".mcs/runs")).unwrap();
    std::fs::create_dir_all(root.join(".mcs/operations/sync")).unwrap();
    let runtime = root.join(".mcs/runs/1.log");
    let scan = root.join(".mcs/operations/sync/modsync-1-1.log");
    for path in [&runtime, &scan] { std::fs::write(path, b"contents").unwrap(); }
    let mut historical = Operation::new("one", "run", "1", "run", "1");
    historical.logs.push(OperationLog { kind:"run".into(), id:"1".into(), owned:true });
    historical.finish("stopped", json!({}), "2");
    db.save_operation(historical.clone()).await.unwrap();
    db.append_event(event("one", "stop", Some("1"), json!({"unified_operation_id": historical.id}))).await.unwrap();
    db.append_event(event("one", "legacy", None, json!({}))).await.unwrap();
    for n in 0..102 {
        let mut op = Operation::new("one", "test", &n.to_string(), "sync", "1");
        if n == 0 { op.logs.push(OperationLog { kind:"scan".into(), id:"modsync-1-1".into(), owned:true }); }
        op.finish("succeeded", json!({}), "2");
        db.save_operation(op).await.unwrap();
    }
    for (id, instance, owner) in [("other", "two", None), ("private", "one", Some("another-user"))] {
        let mut op = Operation::new(instance, "test", id, "sync", "1");
        op.owner_sub = owner.map(str::to_owned); op.finish("succeeded", json!({}), "2");
        db.save_operation(op).await.unwrap();
    }
    let live = Operation::new("one", "test", "live", "sync", "1");
    db.save_operation(live.clone()).await.unwrap();
    db.append_event(event("one", "old_format", None, json!({"operation_id":live.source_id}))).await.unwrap();
    db.append_event(event("two", "other_instance_legacy", None, json!({}))).await.unwrap();
    db.append_event(event("one", "sync", None, json!({"unified_operation_id":live.id}))).await.unwrap();
    let mut blocked = Operation::new("one", "test", "blocked", "sync", "1");
    blocked.status = OperationStatus::Blocked;
    blocked.blockers.push(Issue { code:"review".into(), payload:json!({}) });
    db.save_operation(blocked).await.unwrap();
    let endpoint = "/api/instances/one/operations";
    for (path, auth, csrf, status) in [(endpoint,false,false,401), (endpoint,true,false,403),
        ("/api/instances/one/operations?status=finished",true,true,400), ("/api/operations",true,true,405),
        ("/api/instances/unknown/operations",true,true,404)] {
        assert_eq!(router.clone().oneshot(make("DELETE", path, auth, csrf)).await.unwrap().status(), status);
    }
    let workspace = temp.path().join("state/operation-workspaces").join(&historical.id);
    std::fs::create_dir_all(&workspace).unwrap();
    let response = router.clone().oneshot(make("DELETE", endpoint, true, true)).await.unwrap();
    assert_eq!(response.status(), 200);
    let body: serde_json::Value = serde_json::from_slice(&to_bytes(response.into_body(),4096).await.unwrap()).unwrap();
    assert_eq!(body, json!({"cleared_operations":103,"cleared_events":2,"skipped_operations":0}));
    assert_eq!(std::fs::read(runtime).unwrap(), b"contents");
    assert!(!scan.exists()); assert!(!workspace.exists());
    assert!(app.persist_operation(historical).await.is_err(), "cleared operations cannot be resurrected");
    let remaining = db.list_events("one", 500).await.unwrap();
    assert_eq!(remaining.iter().map(|e|e.kind.as_str()).collect::<Vec<_>>(), ["sync", "old_format"]);
    assert_eq!(db.list_events("two", 500).await.unwrap().len(), 1);
    assert_eq!(db.operation_detail("one", &live.id).await.unwrap().events.len(), 1);
    for expected in [1,0] {
        let response = router.clone().oneshot(make("DELETE", "/api/instances/two/operations", true, true)).await.unwrap();
        assert_eq!(response.status(), 200);
        let body: serde_json::Value = serde_json::from_slice(&to_bytes(response.into_body(),4096).await.unwrap()).unwrap();
        assert_eq!(body["cleared_operations"], expected);
    }
    assert_eq!(db.list_operations(OperationQuery::default()).await.unwrap().items.len(), 3);
}

#[tokio::test]
async fn operation_http_auth_csrf_scope_and_terminal_delete() {
    let (_temp, db, app, router) = http_fixture().await;
    assert_eq!(router.clone().oneshot(make("GET","/api/operations",false,false)).await.unwrap().status(),401);
    let mut op=Operation::new("one","test","a","run","1"); app.persist_operation(op.clone()).await.unwrap();
    let path=format!("/api/instances/one/operations/{}",op.id);
    assert_eq!(router.clone().oneshot(make("DELETE",&path,true,false)).await.unwrap().status(),403);
    assert_eq!(router.clone().oneshot(make("DELETE",&path,true,true)).await.unwrap().status(),409);
    let response=router.clone().oneshot(make("GET","/api/operations/activity",true,false)).await.unwrap();
    assert_eq!(response.status(),200);
    let body:serde_json::Value=serde_json::from_slice(&to_bytes(response.into_body(),4096).await.unwrap()).unwrap();
    assert_eq!(body["running"],0,"activity excludes runs by default");
    let response=router.clone().oneshot(make("GET","/api/operations/activity?instance_id=one&exclude_run=false",true,false)).await.unwrap();
    let body:serde_json::Value=serde_json::from_slice(&to_bytes(response.into_body(),4096).await.unwrap()).unwrap();
    assert_eq!(body["running"],1);
    op.finish("succeeded",json!({}),"2"); app.persist_operation(op.clone()).await.unwrap();
    assert_eq!(router.clone().oneshot(make("GET",&path,true,false)).await.unwrap().status(),200);
    assert_eq!(router.clone().oneshot(make("GET","/api/instances/missing/operations",true,false)).await.unwrap().status(),404);
    assert_eq!(router.clone().oneshot(make("GET","/api/operations?status=crashed",true,false)).await.unwrap().status(),400);
    let mut record=db.get_instance("one").await.unwrap(); record.recovery_required=true; db.save_instance(record.clone()).await.unwrap();
    assert!(!app.operation("one",&op.id).await.unwrap().operation.capabilities.delete);
    assert_eq!(router.clone().oneshot(make("DELETE",&path,true,true)).await.unwrap().status(),409);
    record.recovery_required=false; db.save_instance(record).await.unwrap();
    assert_eq!(router.clone().oneshot(make("DELETE",&path,true,true)).await.unwrap().status(),204);
    assert_eq!(router.clone().oneshot(make("GET",&path,true,false)).await.unwrap().status(),404);
}

#[tokio::test]
async fn operation_activity_exactly_counts_beyond_one_page_excludes_runs_and_scopes_owner_instance() {
    let (temp,db,instance)=fixture().await;
    let other=super::tests::instance(&temp.path().join("instances"),"two"); db.insert_instance(other).await.unwrap();
    for n in 0..501 {
        let op=Operation::new("one","summary",&n.to_string(),"mod_sync","1"); db.save_operation(op).await.unwrap();
    }
    db.begin_run(&instance,&run("summary-run","one")).await.unwrap();
    let mut private=Operation::new("one","summary","private","mod_install_batch","1"); private.owner_sub=Some("owner".into());
    private.status=OperationStatus::Blocked; private.blockers.push(Issue{code:"missing_files".into(),payload:json!({})}); db.save_operation(private).await.unwrap();
    db.save_operation(Operation::new("two","summary","other-instance","mod_sync","1")).await.unwrap();
    let query=ActivityQuery{instance_id:Some("one".into()),actor_sub:Some("other".into()),..Default::default()};
    let summary=db.scoped_activity_summary(query.clone()).await.unwrap(); assert_eq!((summary.running,summary.blocked),(501,0));
    let with_run=db.scoped_activity_summary(ActivityQuery{exclude_run:false,..query.clone()}).await.unwrap(); assert_eq!(with_run.running,502);
    let owned=db.scoped_activity_summary(ActivityQuery{actor_sub:Some("owner".into()),..query}).await.unwrap(); assert_eq!((owned.running,owned.blocked),(501,1));
    assert_eq!(db.scoped_activity_summary(ActivityQuery{instance_id:Some("two".into()),..Default::default()}).await.unwrap().running,1);
    let page=db.list_operations(OperationQuery{limit:Some(500),..Default::default()}).await.unwrap(); assert_eq!(page.items.len(),500); assert!(page.next_before.is_some());
}

#[tokio::test]
async fn operation_recovery_does_not_blindly_finish_future_executor_or_private_batch() {
    let (_temp,db,_)=fixture().await;
    for kind in ["future_executor","mod_install_batch"] {
        let mut op=Operation::new("one","recovery",kind,kind,"1"); op.owner_sub=Some("owner".into());
        op.status=OperationStatus::Blocked; op.blockers.push(Issue{code:"missing_files".into(),payload:json!({})});
        db.save_operation(op).await.unwrap();
    }
    db.recover_operations().await.unwrap();
    for op in db.list_operations(OperationQuery::default()).await.unwrap().items {
        assert_eq!(op.status,OperationStatus::Blocked); assert!(op.result.is_none()); assert_eq!(op.owner_sub.as_deref(),Some("owner"));
        assert_eq!(op.blockers[0].code,"executor_lease_check_required"); assert!(op.capabilities.resolve_url.is_none());
    }
}

#[tokio::test]
async fn operation_recovery_finishes_short_namespace_and_installation_with_verification_and_allows_delete() {
    let (_temp,db,_)=fixture().await;
    for kind in ["file_edit","properties_update","jvm_import","java_runtime","bridge_install","mod_enable"] {
        db.save_operation(Operation::new("one","short",kind,kind,"1")).await.unwrap();
    }
    let mut installation=Operation::new("one","installation","attempt","installation","1"); installation.owner_sub=Some("owner".into()); db.save_operation(installation).await.unwrap();
    db.recover_operations().await.unwrap();
    let rows=db.list_operations(OperationQuery::default()).await.unwrap().items; assert_eq!(rows.len(),7);
    for op in rows {
        assert_eq!(op.status,OperationStatus::Finished); assert!(op.capabilities.delete);
        let result=op.result.as_ref().unwrap(); assert_eq!(result.code,"outcome_unknown"); assert_eq!(result.payload["changes_may_have_committed"],true);
        assert!(result.issues.iter().any(|i|i.code=="verify_state"));
        db.prepare_operation_delete("one",&op.id).await.unwrap(); db.complete_operation_delete("one",&op.id,true).await.unwrap();
    }
}

#[tokio::test]
async fn lifecycle_actions_crash_recovery_terminalizes_each_inflight_phase_without_replay() {
    let (_temp, db, _) = fixture().await;
    for (kind, phase) in [("lifecycle_stop", "countdown"), ("lifecycle_restart", "stopping"), ("lifecycle_restart", "starting")] {
        let mut action = Operation::new("one", "lifecycle", phase, kind, "1");
        action.phase = phase.into();
        db.save_operation(action.clone()).await.unwrap();
        db.recover_operations().await.unwrap();
        let op = db.operation_detail("one", &action.id).await.unwrap().operation;
        assert_eq!(op.status, OperationStatus::Finished);
        assert_eq!(op.result.unwrap().code, "interrupted");
    }
    assert!(db.list_runs("one",10).await.unwrap().is_empty());
}
