use super::*;
use crate::application::{Operation, OperationQuery, OperationStatus};
use reqwest::{Method, StatusCode};
use std::time::Duration;

async fn fixture() -> (String, Arc<Application>, tempfile::TempDir, ModsContext) {
    let (base, app, _store, temp) = crate::api_mods::tests::http_fixture().await;
    impact::install_test_transport(&app).await;
    let ctx = load_context(&app, "inst").await.unwrap();
    (base, app, temp, ctx)
}
async fn idle(app: &Arc<Application>) {
    tokio::time::timeout(Duration::from_secs(20), app.mod_operations().tasks.wait_idle()).await.unwrap();
}
async fn diagnose(app: &Arc<Application>) {
    app.request_mod_operation("inst", Kind::Diagnose, "small-mod-test").await.unwrap();
    idle(app).await;
    assert_eq!(app.mod_operations().tasks.current("inst", Kind::Diagnose).unwrap().status, crate::mod_operations::Status::Succeeded);
}
async fn call(base: &str, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
    let response = reqwest::Client::builder().timeout(Duration::from_secs(20)).build().unwrap()
        .request(method, format!("{base}/api/instances/inst/mods{path}"))
        .header("Cookie", "mcs_session=test").header("Origin", "http://localhost:3000").header("X-MCS-Request", "1")
        .json(&body).send().await.unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(json!({"text":text})))
}
async fn rows(app: &Application, kind: &str) -> Vec<Operation> {
    app.operations(OperationQuery { instance_id: Some("inst".into()), ..Default::default() }).await.unwrap().items.into_iter().filter(|op| op.kind == kind).collect()
}
fn jar(ctx: &ModsContext, name: &str, descriptor: Value) {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(std::fs::File::create(ctx.mods_dir().join(name)).unwrap());
    zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
    zip.write_all(descriptor.to_string().as_bytes()).unwrap();
    zip.finish().unwrap();
}
async fn assert_owned_cleanup(app: &Arc<Application>, ctx: &ModsContext, operation: &Operation) {
    assert_eq!(operation.status, OperationStatus::Finished);
    assert_eq!(operation.logs.len(), 1);
    assert!(operation.logs[0].owned);
    let log_id = &operation.logs[0].id;
    let log = ctx.dir.join(".mcs/operations").join(crate::application::model::operation_log_subdir(log_id)).join(format!("{log_id}.log"));
    assert!(log.is_file());
    let detail = app.operation("inst", &operation.id).await.unwrap();
    assert!(!detail.events.is_empty());
    assert!(detail.events.iter().all(|event| event.details["unified_operation_id"] == operation.id));
    idle(app).await;
    app.delete_operation("inst", &operation.id).await.unwrap();
    assert!(!log.exists());
    assert!(ctx.mods_dir().join(BRIDGE_COMPANION).exists());
}

#[tokio::test]
async fn small_mod_scan_collision_never_claims_appends_or_deletes_an_existing_log() {
    let _lock = impact::lock_impact_http_fixture().await;
    let (_base, app, _temp, ctx) = fixture().await;
    let mut audit = audit::Audit::begin(&app, "inst", "mod_enable").await.unwrap();
    let operation_id = audit.id().to_owned();
    let running = app.operation("inst", &operation_id).await.unwrap();
    assert!(running.operation.logs.is_empty(), "a planned ID is not an owned log");
    // Another creator already owns exactly the ID this action will attempt.
    app.begin_scan_log("inst", &audit.log, "foreign creator's complete log\n").await.unwrap();
    let path = ctx.dir.join(".mcs/operations").join(crate::application::model::operation_log_subdir(&audit.log)).join(format!("{}.log", audit.log));
    let original = std::fs::read(&path).unwrap();
    let error = audit.start_log(&app, "inst", "must never overwrite\n").await.unwrap_err();
    audit.rejected(&ApiError::App(error));
    audit.close_log(&app, "inst").await;
    assert_eq!(std::fs::read(&path).unwrap(), original, "failed creation must not append a footer");
    audit.finish(&app).await;
    let detail = app.operation("inst", &operation_id).await.unwrap();
    assert_eq!(detail.operation.result.as_ref().unwrap().code, "failed");
    assert!(detail.operation.logs.is_empty());
    assert!(detail.events.is_empty());
    app.delete_operation("inst", &operation_id).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), original, "history deletion must not remove another creator's log");
    assert!(ctx.mods_dir().join("client.jar.client-only-disabled").is_file());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn small_mod_enable_metadata_warning_is_committed_and_owned_log_only_is_deleted() {
    let _lock = impact::lock_impact_http_fixture().await;
    let (base, app, _temp, ctx) = fixture().await;
    // Force the post-rename state-file publication to fail, not the rename itself.
    std::fs::create_dir_all(ctx.dir.join(".mcs/mods-state.json")).unwrap();
    let (status, body) = call(&base, Method::POST, "/client.jar.client-only-disabled/enable", json!({"force":true})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(ctx.mods_dir().join("client.jar").is_file());
    assert!(!ctx.mods_dir().join("client.jar.client-only-disabled").exists());
    let operations = rows(&app, "mod_enable").await;
    assert_eq!(operations.len(), 1);
    let result = operations[0].result.as_ref().unwrap();
    assert_eq!(result.code, "succeeded");
    assert_eq!(result.payload["changed_count"], 1);
    assert_eq!(result.item_results.len(), 1);
    assert!(result.issues.iter().any(|issue| issue.code == "mod_state_write_failed"));
    assert_owned_cleanup(&app, &ctx, &operations[0]).await;
    assert!(ctx.mods_dir().join("client.jar").is_file());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn small_mod_bulk_partial_records_changed_failed_skipped_once_without_confirmation_token() {
    let _lock = impact::lock_impact_http_fixture().await;
    let (base, app, _temp, ctx) = fixture().await;
    for suffix in ["a", "b", "c"] {
        jar(&ctx, &format!("client-{suffix}.jar"), json!({"schemaVersion":1,"id":format!("client{suffix}"),"version":"1","environment":"client"}));
    }
    crate::api_mods::operations::tests::install_platform_transport(&app, &ctx, json!({
        "client-a.jar":{"environment":"client_only"},
        "client-b.jar":{"environment":"client_only"},
        "client-c.jar":{"environment":"client_only"}
    })).await;
    diagnose(&app).await;
    let (status, preview) = call(&base, Method::GET, "/disable-clients/preview", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let token = preview["confirmation_token"].as_str().unwrap();
    *FAIL_CHANGE.lock().unwrap() = Some((ctx.dir.clone(), "client-b.jar".into()));
    let (status, body) = call(&base, Method::POST, "/disable-clients", json!({"confirmation_token":token})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["partial"], true);
    assert_eq!(body["disabled"], json!(["client-a.jar.disabled"]));
    assert!(ctx.mods_dir().join("client-b.jar").is_file());
    assert!(ctx.mods_dir().join("client-c.jar").is_file());
    let operations = rows(&app, "mod_disable_clients").await;
    assert_eq!(operations.len(), 1);
    let result = operations[0].result.as_ref().unwrap();
    assert_eq!(result.payload["changed_count"], 1);
    assert_eq!(result.payload["failed_count"], 1);
    assert_eq!(result.payload["skipped_count"], 1);
    assert_eq!(result.payload["partial"], true);
    assert_eq!(result.item_results.len(), 3);
    assert!(!serde_json::to_string(&operations).unwrap().contains(token));
    let log_id = &operations[0].logs[0].id;
    let log = ctx.dir.join(".mcs/operations").join(crate::application::model::operation_log_subdir(log_id)).join(format!("{log_id}.log"));
    assert!(!std::fs::read_to_string(&log).unwrap().contains(token));
    assert_owned_cleanup(&app, &ctx, &operations[0]).await;
    assert!(ctx.mods_dir().join("client-a.jar.disabled").is_file());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn small_mod_impact_single_disable_then_delete_each_has_one_exact_result() {
    let _lock = impact::lock_impact_http_fixture().await;
    let (base, app, _temp, ctx) = fixture().await;
    for (action, file) in [("disable", "plain.jar"), ("delete", "plain.jar.disabled")] {
        diagnose(&app).await;
        let (status, plan) = call(&base, Method::POST, "/impact/preview", json!({"action":action,"file":file,"cascade_files":[]})).await;
        assert_eq!(status, StatusCode::OK, "{plan}");
        let body = json!({"action":action,"file":file,"cascade_files":[],"confirmation_token":plan["confirmation_token"],"acknowledge_risks":true});
        let (status, response) = if action == "delete" { call(&base, Method::DELETE, &format!("/{file}"), body).await }
            else { call(&base, Method::POST, &format!("/{file}/disable"), body).await };
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["partial"], false);
        let operations = rows(&app, &format!("mod_impact_{action}")).await;
        assert_eq!(operations.len(), 1);
        let result = operations[0].result.as_ref().unwrap();
        assert_eq!(result.code, "succeeded");
        assert_eq!(result.payload["changed_count"], 1);
        assert_eq!(result.item_results.len(), 1);
        assert_owned_cleanup(&app, &ctx, &operations[0]).await;
    }
    assert!(!ctx.mods_dir().join("plain.jar").exists());
    assert!(!ctx.mods_dir().join("plain.jar.disabled").exists());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn small_mod_impact_cascade_is_one_operation_and_stale_confirmation_is_terminal_failure() {
    let _lock = impact::lock_impact_http_fixture().await;
    let (base, app, _temp, ctx) = fixture().await;
    jar(&ctx, "library-extra.jar", json!({"schemaVersion":1,"id":"libraryextra","version":"1","environment":"*"}));
    jar(&ctx, "dependent-extra.jar", json!({"schemaVersion":1,"id":"dependentextra","version":"1","environment":"*","depends":{"libraryextra":"*"}}));
    crate::api_mods::operations::tests::install_platform_transport(&app, &ctx, json!({
        "dependent-extra.jar":{"dependencies":[{"project_id":"library-extra","dependency_type":"required"}]}
    })).await;
    diagnose(&app).await;
    let request = json!({"action":"disable","file":"library-extra.jar","cascade_files":["dependent-extra.jar"]});
    let (status, preview) = call(&base, Method::POST, "/impact/preview", request.clone()).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let mut body = request;
    body["confirmation_token"] = json!("private-invalid-confirmation");
    body["acknowledge_risks"] = json!(true);
    let (status, _) = call(&base, Method::POST, "/impact/commit", body.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let rejected = rows(&app, "mod_impact_disable").await;
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].result.as_ref().unwrap().code, "failed");
    assert_eq!(rejected[0].result.as_ref().unwrap().payload["changed_count"], 0);
    assert!(!serde_json::to_string(&rejected).unwrap().contains("private-invalid-confirmation"));
    body["confirmation_token"] = preview["confirmation_token"].clone();
    let (status, response) = call(&base, Method::POST, "/impact/commit", body).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let operations = rows(&app, "mod_impact_disable").await;
    assert_eq!(operations.len(), 2);
    let committed = operations.iter().find(|op| op.result.as_ref().unwrap().code == "succeeded").unwrap();
    assert_eq!(committed.result.as_ref().unwrap().payload["changed_count"], 2);
    assert_eq!(committed.result.as_ref().unwrap().item_results.len(), 2);
    assert_owned_cleanup(&app, &ctx, committed).await;
    assert!(ctx.mods_dir().join("library-extra.jar.disabled").is_file());
    assert!(ctx.mods_dir().join("dependent-extra.jar.disabled").is_file());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn small_mod_metadata_clear_has_owned_log_and_never_owns_mod_files() {
    let _lock = impact::lock_impact_http_fixture().await;
    let (base, app, _temp, ctx) = fixture().await;
    diagnose(&app).await;
    let before = std::fs::read(ctx.mods_dir().join("plain.jar")).unwrap();
    let (status, body) = call(&base, Method::DELETE, "/metadata", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mod_files_changed"], false);
    let operations = rows(&app, "mod_metadata_clear").await;
    assert_eq!(operations.len(), 1);
    assert_eq!(operations[0].result.as_ref().unwrap().code, "succeeded");
    assert_eq!(operations[0].result.as_ref().unwrap().payload["changed_count"], 2);
    assert_owned_cleanup(&app, &ctx, &operations[0]).await;
    assert_eq!(std::fs::read(ctx.mods_dir().join("plain.jar")).unwrap(), before);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn small_mod_failed_followup_diagnosis_never_rewrites_successful_enable() {
    use crate::mod_enrichment::{HttpTransport, HttpResponse, TransportError};
    struct FailedProvider;
    #[async_trait::async_trait]
    impl HttpTransport for FailedProvider {
        async fn post_json(&self, _: &str, _: &[(String, String)], _: &Value) -> Result<HttpResponse, TransportError> {
            Err(TransportError::Network("offline provider failure".into()))
        }
        async fn get(&self, _: &str, _: &[(String, String)], _: u64) -> Result<HttpResponse, TransportError> {
            Err(TransportError::Network("offline provider failure".into()))
        }
    }
    let _lock = impact::lock_impact_http_fixture().await;
    let (base, app, _temp, ctx) = fixture().await;
    let ops = app.mod_operations();
    let old = ops.native.cache(&ctx, false).await.unwrap().unwrap();
    let mut config = EnrichmentConfig::new(old.directory.path());
    config.cache_dir = old.directory.path().join("provider-cache");
    config.assets_dir = old.directory.path().join("assets");
    config.max_retries = 0;
    let enrichment = Arc::new(EnrichmentService::new(config).unwrap().with_transport(Arc::new(FailedProvider)).with_api_keys(old.keys.clone()));
    ops.native.handles.lock().await.insert("inst".into(), Arc::new(Cache {
        scanner: old.scanner.clone(), enrichment, keys: old.keys.clone(), directory: old.directory.clone(),
    }));
    let (status, body) = call(&base, Method::POST, "/client.jar.client-only-disabled/enable", json!({"force":true})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    idle(&app).await;
    let diagnosis = ops.tasks.current("inst", Kind::Diagnose).unwrap();
    assert_eq!(diagnosis.status, crate::mod_operations::Status::Failed);
    assert_eq!(body["refresh_task"]["id"], diagnosis.id);
    let operations = rows(&app, "mod_enable").await;
    assert_eq!(operations.len(), 1);
    let result = operations[0].result.as_ref().unwrap();
    assert_eq!(result.code, "succeeded");
    assert_eq!(result.payload["changed_count"], 1);
    assert_eq!(result.payload["diagnosis_task_id"], diagnosis.id);
    assert!(ctx.mods_dir().join("client.jar").is_file());
    app.shutdown().await.unwrap();
}
