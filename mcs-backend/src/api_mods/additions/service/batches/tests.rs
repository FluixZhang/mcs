//! Offline fixtures only; Catalog misses are stopped by fixture cooldown.
mod squaremap;
use super::{types::*, planner::Graph};
use crate::{api_mods::additions::{self as additions, resolver::PREPARE_CATALOG_FIXTURE, service::Service},
    application::Application, catalog::{Catalog, Provider}, modpack::ModLoaderType};
use serde_json::{json, Value};
use std::sync::Arc;
use sha2::Digest;
use axum::{body::{Body, to_bytes}, http::{Request, StatusCode}, Extension};
use tower::ServiceExt;
fn nonce() -> String { additions::types::secure_random_token() }
pub(super) fn jar(id: &str, depends: Value) -> Vec<u8> {
    additions::tests::jar_fixture(&[("fabric.mod.json", &serde_json::to_vec(&json!({"schemaVersion":1,"id":id,"version":"1","depends":depends})).unwrap())])
}
fn request() -> CreateBatchRequest {
    CreateBatchRequest { install_intent: None, provider: Platform::Modrinth, project_id: "Root".into(), version_id: "RootV".into(), client_request_id: nonce() }
}
fn version(project: &str, bytes: &[u8], dependencies: Value) -> Value {
    json!({"id":format!("{project}V"),"project_id":project,"game_versions":["1.20.1"],"loaders":["fabric"],"dependencies":dependencies,
        "files":[{"filename":format!("{}.jar",project.to_lowercase()),"primary":true,"size":bytes.len(),
            "hashes":{"sha1":format!("{:x}",sha1::Sha1::digest(bytes)),"sha512":format!("{:x}",sha2::Sha512::digest(bytes))}}]})
}
fn reference(project: &str, relation: &str) -> Value {
    json!({"project_id":project,"version_id":format!("{project}V"),"dependency_type":relation})
}
pub(super) fn catalog(rows: &[(&str, &[u8], Value)]) -> Catalog {
    let mut paths = Vec::new();
    for (project, bytes, deps) in rows {
        paths.push((format!("/project/{project}"), json!({"id":project,"project_type":"mod","title":project})));
        paths.push((format!("/version/{project}V"), version(project, bytes, deps.clone())));
    }
    Catalog::acquisition_fixture(&paths.iter().map(|(p,v)| (p.as_str(),v.clone())).collect::<Vec<_>>())
}
pub(super) async fn wait(svc: &Service, app: &Application, id: &str) -> BatchView {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            let instance = app.get("instance").await.unwrap();
            let view = svc.batch_view(&instance, id, "owner").unwrap();
            if !svc.busy("instance") { return view; }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.expect("owned stage must drain")
}
pub(super) async fn preview(app: &Arc<Application>, catalog: Catalog) -> (CreateBatchRequest, OperationResponse, BatchView) {
    let request = request();
    let svc = app.mod_operations().additions.clone();
    let operation = PREPARE_CATALOG_FIXTURE.scope(catalog, svc.create_batch("instance", request.clone(), "owner")).await.unwrap();
    let view = wait(&svc, app, &operation.request.batch_id).await;
    (request, operation, view)
}
pub(super) async fn start(app: &Arc<Application>, view: &BatchView) -> BatchView {
    let svc = &app.mod_operations().additions;
    let response = svc.acquire_batch("instance", &view.batch_id, AcquireBatchRequest::Start { expected_revision: view.revision,
        selection_token: view.selection_token.clone().expect("ready token"), client_request_id: nonce() }, "owner").await.unwrap();
    wait(svc, app, &response.request.batch_id).await
}
pub(super) fn router(app: Arc<Application>) -> axum::Router {
    additions::routes().with_state(Arc::new(crate::api_mods::ModsState { app }))
        .layer(Extension(crate::auth::Actor { sub:"owner".into(), username:"owner".into() }))
}
fn multipart(request: &str, revision: u64, bytes: &[u8]) -> Body {
    let mut body = format!("--b\r\nContent-Disposition: form-data; name=\"client_request_id\"\r\n\r\n{request}\r\n--b\r\nContent-Disposition: form-data; name=\"expected_revision\"\r\n\r\n{revision}\r\n--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"not-an-identity.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n").into_bytes();
    body.extend_from_slice(bytes); body.extend_from_slice(b"\r\n--b--\r\n"); Body::from(body)
}
pub(super) async fn upload(routes: &axum::Router, view: &BatchView, id: &str, bytes: &[u8]) -> (StatusCode, Value) {
    let response = routes.clone().oneshot(Request::builder().method("POST")
        .uri(format!("/api/instances/instance/mods/additions/batches/{}/files",view.batch_id))
        .header("content-type","multipart/form-data; boundary=b").body(multipart(id,view.revision,bytes)).unwrap()).await.unwrap();
    let status = response.status(); let body = to_bytes(response.into_body(),1024*1024).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}
#[tokio::test]
async fn selection_is_metadata_only_and_optional_intent_survives_becoming_required() {
    let bytes = b"metadata-only-not-a-jar";
    let root_deps = json!([reference("Req","required"), reference("Opt","optional"), reference("Parent","optional")]);
    let initial = catalog(&[("Root",bytes,root_deps.clone()),("Req",bytes,json!([]))]);
    let full = catalog(&[("Root",bytes,root_deps),("Req",bytes,json!([])),("Opt",bytes,json!([reference("Leaf","required")])),
        ("Parent",bytes,json!([reference("Opt","required")])),("Leaf",bytes,json!([]))]);
    let mut graph = Graph::new(&request()).unwrap(); let (_tx, rx) = tokio::sync::watch::channel(false);
    graph.rebuild(&initial,&[],"1.20.1",Some(ModLoaderType::Fabric),&[],false,&rx).await.unwrap();
    assert!(graph.complete); assert_eq!(graph.files().len(),2);
    assert!(graph.nodes[0].item.locked && graph.nodes[0].item.selected && !graph.nodes[0].item.user_selected);
    let opt = graph.nodes.iter().find(|n| n.item.project_id.as_deref()==Some("Opt")).unwrap().item.item_id.clone();
    let parent = graph.nodes.iter().find(|n| n.item.project_id.as_deref()==Some("Parent")).unwrap().item.item_id.clone();
    graph.rebuild(&full,&[opt.clone(),parent.clone()],"1.20.1",Some(ModLoaderType::Fabric),&[],false,&rx).await.unwrap();
    let selected = graph.nodes.iter().find(|n|n.item.item_id==opt).unwrap();
    assert_eq!(selected.item.role,Role::Required); assert!(selected.item.locked && selected.item.user_selected);
    graph.rebuild(&full,std::slice::from_ref(&opt),"1.20.1",Some(ModLoaderType::Fabric),&[],false,&rx).await.unwrap();
    let selected = graph.nodes.iter().find(|n|n.item.item_id==opt).unwrap();
    assert_eq!(selected.item.role,Role::Optional); assert!(!selected.item.locked && selected.item.user_selected);
    assert_eq!(graph.files().len(),4); assert!(!graph.nodes.iter().find(|n|n.item.item_id==parent).unwrap().item.selected);
    assert!(graph.validate_intent(&[graph.nodes[0].item.item_id.clone()]).is_err());
    let leaf = graph.nodes.iter().find(|n|n.item.project_id.as_deref()==Some("Leaf")).unwrap().item.item_id.clone();
    graph.rebuild(&full,&[],"1.20.1",Some(ModLoaderType::Fabric),&[],false,&rx).await.unwrap();
    assert!(!graph.items().iter().any(|i|i.item_id==leaf), "historical required node must not masquerade as an optional offer");
    assert!(graph.validate_intent(std::slice::from_ref(&leaf)).is_err());
    graph.rebuild(&full,&[opt],"1.20.1",Some(ModLoaderType::Fabric),&[],false,&rx).await.unwrap();
    assert!(graph.items().iter().any(|i|i.item_id==leaf && i.locked));
}
#[tokio::test]
async fn failed_metadata_check_finishes_log_without_echoing_platform_input() {
    let (app, _temp) = additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let mut bad = version("Root", b"fixture", json!([]));
    bad["files"][0]["filename"] = json!("https://private.example/secret.jar");
    let catalog = Catalog::acquisition_fixture(&[("/project/Root", json!({"id":"Root","project_type":"mod"})), ("/version/RootV", bad)]);
    let (_, op, view) = preview(&app, catalog).await;
    assert!(!view.capabilities.can_acquire);
    let root = app.get("instance").await.unwrap().metadata.instance_dir;
    let log = std::fs::read_to_string(root.join(format!(".mcs/operations/add/{}.log", op.request.task_id))).unwrap();
    assert!(log.contains("未能完成模组和依赖检查，未下载文件"));
    assert!(!log.contains("private.example") && !log.contains("secret.jar") && !log.contains("预计需要获取"));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_compatible_dependency_is_named_and_explained_in_the_log() {
    let (app, _temp) = additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let fixture = Catalog::acquisition_fixture(&[
        ("/project/Root", json!({"id":"Root","project_type":"mod"})),
        ("/version/RootV", version("Root", b"fixture", json!([{ "dependency_type":"required", "project_id":"Req" }]))),
        ("/project/Req", json!({"id":"Req","project_type":"mod","title":"Required Library"})),
        ("/project/Req/version?game_versions=%5B%221.20.1%22%5D&loaders=%5B%22fabric%22%5D", json!([])),
    ]);
    let (_, op, view) = preview(&app, fixture).await;
    assert!(!view.capabilities.can_acquire && view.selection_token.is_none());
    let req = view.items.iter().find(|i| i.role == Role::Required).unwrap();
    assert_eq!(req.metadata_state, MetadataState::Failed);
    assert_eq!(req.name.as_deref(), Some("Required Library"));
    let reason = &view.issues.iter().find(|i| i.code == "metadata_unavailable").unwrap().message;
    assert!(reason.contains("项目 Req") && reason.contains("Minecraft 1.20.1 / fabric") && reason.contains("不能跳过"), "{reason}");
    let root = app.get("instance").await.unwrap().metadata.instance_dir;
    let log = std::fs::read_to_string(root.join(format!(".mcs/operations/add/{}.log", op.request.task_id))).unwrap();
    assert!(log.contains(reason) && log.contains("未下载文件"));
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn preview_replay_passive_get_and_history_reopening_do_not_create_artifacts_or_scan() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({})); let fixture=catalog(&[("Root",&bytes,json!([]))]);
    let (request, operation,view)=preview(&app,fixture).await;
    assert_eq!(view.phase,BatchPhase::SelectionReady,"{:?}",view.issues); assert!(view.capabilities.can_acquire);
    let instance=app.get("instance").await.unwrap(); let svc=&app.mod_operations().additions;
    assert!(!instance.metadata.instance_dir.join(".mcs/mod-additions/staging").exists());
    let log = std::fs::read_to_string(instance.metadata.instance_dir.join(format!(".mcs/operations/add/{}.log", operation.request.task_id))).unwrap();
    assert!(log.contains("已检查 1 个所选模组，预计需要获取 1 个文件；尚未下载"));
    assert!(!app.mod_operations().native.has_sync_revision(&super::runtime::metadata_context(&instance)).await.unwrap());
    let before=std::fs::read(instance.metadata.instance_dir.join(format!(".mcs/mod-additions/batch-{}.json",view.batch_id))).unwrap();
    for _ in 0..3 { assert_eq!(svc.batch_view(&instance,&view.batch_id,"owner").unwrap().revision,view.revision); }
    assert_eq!(before,std::fs::read(instance.metadata.instance_dir.join(format!(".mcs/mod-additions/batch-{}.json",view.batch_id))).unwrap());
    let replay=svc.create_batch("instance",request.clone(),"owner").await.unwrap(); assert_eq!(replay.request.task_id,operation.request.task_id);
    let mut changed=request; changed.version_id="OtherV".into(); assert_eq!(svc.create_batch("instance",changed,"owner").await.unwrap_err(),"request_id_conflict");
    assert!(svc.batch_view(&instance,&view.batch_id,"other").is_err());
    assert!(svc.list_tasks_for_actor(&instance,"owner").iter().any(|t|t.batch_id.as_deref()==Some(&view.batch_id)));
    let public=serde_json::to_string(&view).unwrap(); assert!(!public.contains("download_url") && !public.contains("cdn.modrinth.com") && !public.contains("/proc/self/fd"));
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn cold_acquire_coordinates_readiness_then_manual_exact_upload_and_separate_commit() {
    let _validation=additions::community::lock_validation_fixture().await;
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    for provider in ["mods_modrinth_enabled", "mods_curseforge_enabled"] {
        app.config_store().set("fetcher",provider,crate::config::ConfigValue::Boolean(false)).await.unwrap();
    }
    let root=app.get("instance").await.unwrap().metadata.instance_dir;
    std::fs::create_dir(root.join("mods")).unwrap(); std::fs::write(root.join("mods/base.jar"),jar("base",json!({}))).unwrap();
    let bytes=jar("selection_root",json!({}));
    let (_,_,view)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let waiting=start(&app,&view).await;
    assert_eq!(waiting.phase,BatchPhase::AwaitingFiles,"{:?}",waiting.issues);
    assert!(waiting.capabilities.can_upload && waiting.capabilities.can_sync_modrinth);
    let instance=app.get("instance").await.unwrap();
    let mut temporarily_running=instance.clone();temporarily_running.metadata.state=crate::instance::InstanceState::Running;
    let paused=app.mod_operations().additions.batch_view(&temporarily_running,&view.batch_id,"owner").unwrap();
    assert!(!paused.capabilities.can_upload && !paused.capabilities.can_sync_modrinth && !paused.capabilities.can_retry);
    assert!(paused.capabilities.can_cancel);assert_eq!(paused.expires_at_ms,waiting.expires_at_ms);
    assert!(app.mod_operations().native.has_sync_revision(&crate::api_mods::context_from_instance(instance.clone())).await.unwrap());
    assert!(!instance.metadata.instance_dir.join("mods/root.jar").exists());
    let routes=router(app.clone()); let request_id=nonce();
    let (status,response)=upload(&routes,&waiting,&request_id,&bytes).await;
    assert_eq!(status,StatusCode::ACCEPTED,"{response}");
    let ready=wait(&app.mod_operations().additions,&app,&view.batch_id).await;
    assert_eq!(ready.phase,BatchPhase::FinalReview,"{:?}",ready.issues);
    let plan=ready.plan.clone().unwrap(); assert!(plan.blockers.is_empty(),"{:?}",plan.blockers);
    let paused=app.mod_operations().additions.batch_view(&temporarily_running,&view.batch_id,"owner").unwrap();
    assert!(!paused.capabilities.can_commit);assert!(paused.capabilities.can_cancel);
    assert_eq!(paused.plan.unwrap().confirmation_token,plan.confirmation_token);assert_eq!(paused.expires_at_ms,ready.expires_at_ms);
    assert!(!instance.metadata.instance_dir.join("mods/root.jar").exists());
    assert!(app.mod_operations().additions.select_plan("instance",&plan.plan_id,false,Some("owner".into())).await.unwrap_err().contains("已冻结"));
    let (status,replay)=upload(&routes,&waiting,&request_id,b"different bytes").await;
    assert_eq!(status,StatusCode::CONFLICT); assert_eq!(replay["error"],"upload_request_already_received");
    let receipt=app.mod_operations().additions.batch_request(&instance,&request_id,"owner").unwrap();
    assert_eq!(receipt.request.status,RequestStatus::Succeeded); assert_eq!(receipt.request.matched_file_ids.len(),1);
    let exec=app.mod_operations().additions.commit_plan("instance",additions::types::CommitRequest { plan_id:plan.plan_id,
        confirmation_token:plan.confirmation_token,acknowledge_risks:plan.risks.iter().map(|r|r.code.clone()).collect() },Some("owner".into())).await.unwrap();
    assert_eq!(exec.batch_id.as_deref(),Some(view.batch_id.as_str()));
    let completed=wait(&app.mod_operations().additions,&app,&view.batch_id).await;
    assert_eq!(completed.phase,BatchPhase::Completed,"{:?}",completed.issues);
    let mut changed=instance.clone();changed.metadata.mc_version="changed-after-consumption".into();
    assert_eq!(app.mod_operations().additions.batch_view(&changed,&view.batch_id,"owner").unwrap().phase,BatchPhase::Completed);
    let pinned=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).unwrap();
    let dir=additions::storage::StorageDir::open_with_root(&pinned,false).unwrap().unwrap();
    let mut record=dir.read_json::<super::runtime::Record>(&format!("batch-{}.json",view.batch_id),512*1024).unwrap().unwrap();
    record.phase=BatchPhase::Submitted;record.worker_active=true;record.expires_at_ms=0;record.save(&pinned).unwrap();
    let task=app.mod_operations().additions.get_task_for_actor(&instance,&exec.id,"owner").unwrap();
    app.mod_operations().additions.batch_execution_finished(&task,&pinned);
    let finished=dir.read_json::<super::runtime::Record>(&format!("batch-{}.json",view.batch_id),512*1024).unwrap().unwrap();
    assert!(!finished.worker_active);assert_eq!(finished.phase,BatchPhase::Completed);
    let plan_name=format!("plan-{}.json",finished.plan_id.unwrap());dir.delete_file(&plan_name).unwrap();
    assert_eq!(app.mod_operations().additions.batch_view(&changed,&view.batch_id,"owner").unwrap().phase,BatchPhase::Completed,"consumption survives plan-history retirement and expiry");
    assert_eq!(std::fs::read(instance.metadata.instance_dir.join("mods/root.jar")).unwrap(),bytes);
    assert!(app.mod_operations().additions.cancel_batch("instance",&view.batch_id,CancelBatchRequest {client_request_id:nonce()},"owner").await.is_err());
    assert!(instance.metadata.instance_dir.join("mods/root.jar").exists());
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn explicit_cf_restriction_forbids_direct_download_but_allows_explicit_exact_mr_sync() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({}));
    let fixture=Catalog::acquisition_fixture_for(Provider::Cf,&[("/mods/1042",json!({"data":{"id":1042,"classId":6,"gameId":432,"allowModDistribution":false,"name":"Restricted"}})),
        ("/mods/1042/files/2042",json!({"data":{"id":2042,"modId":1042,"fileName":"root.jar","fileLength":bytes.len(),"downloadUrl":"https://edge.forgecdn.net/files/2042/root.jar",
            "hashes":[{"algo":1,"value":format!("{:x}",sha1::Sha1::digest(&bytes))}],"gameVersions":["1.20.1","Fabric"],"dependencies":[]}}))]);
    let svc=app.mod_operations().additions.clone();
    let response=PREPARE_CATALOG_FIXTURE.scope(fixture,svc.create_batch("instance",CreateBatchRequest {install_intent: None, provider:Platform::Curseforge,project_id:"1042".into(),version_id:"2042".into(),client_request_id:nonce()},"owner")).await.unwrap();
    let preview=wait(&svc,&app,&response.request.batch_id).await;
    assert_eq!(preview.files[0].allowed_methods,vec![AcquisitionMethod::UploadExact, AcquisitionMethod::ModrinthExact]);
    let waiting=start(&app,&preview).await;
    assert_eq!(waiting.phase,BatchPhase::AwaitingFiles);
    assert!(waiting.capabilities.can_sync_modrinth && !waiting.capabilities.can_retry);
    let ids = vec![waiting.files[0].file_id.clone()];
    let retry = AcquireBatchRequest::Retry { expected_revision: waiting.revision, file_ids: ids.clone(), client_request_id: nonce() };
    assert_eq!(svc.acquire_batch("instance", &waiting.batch_id, retry, "owner").await.unwrap_err(), "method_not_allowed");
    let request = FileActionRequest { expected_revision: waiting.revision, file_ids: ids, client_request_id: nonce() };
    PREPARE_CATALOG_FIXTURE.scope(Catalog::acquisition_fixture(&[]), svc.sync_batch("instance", &waiting.batch_id, request, "owner")).await.unwrap();
    let result = wait(&svc, &app, &waiting.batch_id).await;
    assert_eq!(result.phase, BatchPhase::AwaitingFiles);
    assert!(result.capabilities.can_upload && result.capabilities.can_sync_modrinth);
    assert_eq!(result.files[0].reason_code.as_deref(), Some("distribution_restricted"));
    assert!(result.files[0].acquired_via.is_none());
    let task = result.current_task_id.as_deref().unwrap();
    let root = app.get("instance").await.unwrap().metadata.instance_dir;
    let log = std::fs::read_to_string(root.join(format!(".mcs/operations/add/{task}.log"))).unwrap();
    assert!(log.contains("开始获取：root.jar") && log.contains("获取或校验失败，未安装；请查看文件状态：root.jar"));
    assert!(log.contains("部分文件仍需补齐，未安装文件"));
    assert!(!log.contains(" MB") && !log.contains("https://") && !log.contains("已校验并暂存"));
    assert!(result.progress.current_file_received_bytes.is_none() && result.progress.current_file_total_bytes.is_none());
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn old_prepare_http_rejected_before_task_or_staging_even_for_valid_input() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let response=router(app.clone()).oneshot(Request::builder().method("POST").uri("/api/instances/instance/mods/additions/prepare")
        .header("content-type","application/json").body(Body::from(json!({"provider":"modrinth","project_id":"Root","version_id":"RootV","include_dependencies":true}).to_string())).unwrap()).await.unwrap();
    assert_eq!(response.status(),StatusCode::CONFLICT);
    let value:Value=serde_json::from_slice(&to_bytes(response.into_body(),4096).await.unwrap()).unwrap();
    assert_eq!(value["error"],"community_flow_upgrade_required");
    let instance=app.get("instance").await.unwrap(); assert!(!app.mod_operations().additions.busy("instance"));
    assert!(app.mod_operations().additions.list_tasks_for_actor(&instance,"owner").is_empty());
    assert!(!instance.metadata.instance_dir.join(".mcs/mod-additions").exists());
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn restart_has_no_lease_and_passive_get_never_restores_one() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({})); let (_,_,view)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let replacement=Service::new(Arc::downgrade(&app)); let instance=app.get("instance").await.unwrap();
    let historical=replacement.batch_view(&instance,&view.batch_id,"owner").unwrap();
    assert_eq!(historical.phase,BatchPhase::Unavailable); assert!(!historical.capabilities.can_acquire && historical.selection_token.is_none());
    assert!(replacement.batches.live.lock().unwrap().is_empty());
    app.shutdown().await.unwrap();
}

fn installed(project: &str, version_id: &str, bytes: &[u8]) -> crate::mod_scanner::CachedFile {
    use crate::{mod_scanner::{CachedFile, ModHashes, Enrichment}, mod_enrichment::{Provider, ProviderMatch}, mod_platform::ExactFileMetadata};
    let sha1=format!("{:x}",sha1::Sha1::digest(bytes)); let sha512=format!("{:x}",sha2::Sha512::digest(bytes));
    CachedFile { file:format!("{project}.jar"), enabled_name:format!("{project}.jar"),enabled:true,platform:false,
        size:bytes.len() as u64,mtime_ns:0,ctime_ns:None,inode:None,hashes:ModHashes {sha1:sha1.clone(),sha512:sha512.clone(),..Default::default()},
        metadata:Default::default(),provided:vec![], enrichment:Enrichment {file_metadata:vec![ProviderMatch {provider:Provider::Modrinth,
            project_id:project.into(),version_id:Some(version_id.into()),exact_file:Some(ExactFileMetadata {sha1:Some(sha1),sha512:Some(sha512),
                size:Some(bytes.len() as u64),game_versions:Some(vec!["1.20.1".into()]),loaders:Some(vec!["fabric".into()]),dependencies:Some(vec![]),..Default::default()}),..Default::default()}],..Default::default()},
        is_bridge:false,missing_ms:None,first_seen_ms:0,last_seen_ms:0,parser_version:crate::mod_scanner::PARSER_VERSION,last_generation:1 }
}
#[tokio::test]
async fn root_install_can_add_another_version_without_changing_the_installed_file() {
    let fixture = catalog(&[("Root", b"new", json!([]))]);
    let mut old = installed("Root", "OldV", b"old");
    old.file = "old-version.jar".into();
    let (_tx, rx) = tokio::sync::watch::channel(false);
    let mut graph = Graph::new(&request()).unwrap();
    graph.rebuild(&fixture, &[], "1.20.1", Some(ModLoaderType::Fabric), &[old], true, &rx).await.unwrap();
    assert_eq!(graph.files().len(), 1);
    assert_eq!(graph.files()[0].filename, "root.jar");
    let mut renamed = installed("Root", "RootV", b"new");
    renamed.file = "renamed.jar".into(); renamed.enabled_name = renamed.file.clone();
    let mut graph = Graph::new(&request()).unwrap();
    graph.rebuild(&fixture, &[], "1.20.1", Some(ModLoaderType::Fabric), &[renamed], true, &rx).await.unwrap();
    assert_eq!(graph.files().len(), 1, "a differently named byte-identical copy is not the selected root file");
}

#[tokio::test]
async fn unversioned_dependency_prefers_unique_installed_version_and_never_implicitly_upgrades() {
    let bytes=b"exact-installed-fixture";
    let unpinned=json!({"project_id":"Req","dependency_type":"required"});
    let mut old=version("Req",bytes,json!([])); old["id"]=json!("OldV");
    let fixture=Catalog::acquisition_fixture(&[
        ("/project/Root",json!({"id":"Root","project_type":"mod"})),
        ("/version/RootV",version("Root",bytes,json!([unpinned]))),
        ("/project/Req",json!({"id":"Req","project_type":"mod"})),
        ("/version/OldV",old)]);
    // Deliberately no latest/compatible lookup fixture: choosing latest fails.
    let old=installed("Req","OldV",bytes); let (_tx,rx)=tokio::sync::watch::channel(false);
    let mut graph=Graph::new(&request()).unwrap();
    graph.rebuild(&fixture,&[],"1.20.1",Some(ModLoaderType::Fabric),std::slice::from_ref(&old),true,&rx).await.unwrap();
    let req=graph.items().into_iter().find(|i|i.project_id.as_deref()==Some("Req")).unwrap();
    assert_eq!(req.identity.unwrap().version_id,"OldV"); assert_eq!(req.needs_acquisition,Some(false)); assert_eq!(graph.files().len(),1);
    let mut spare = old.clone(); spare.enabled = false; spare.file = "spare.jar.disabled".into();
    let mut coexist = Graph::new(&request()).unwrap();
    coexist.rebuild(&fixture,&[],"1.20.1",Some(ModLoaderType::Fabric),&[old.clone(), spare],true,&rx).await.unwrap();
    assert_eq!(coexist.files().len(), 1, "disabled spare is neither a provider nor an obstacle");
    for rows in [ {let mut disabled=old.clone(); disabled.enabled=false; vec![disabled]},
        {let mut duplicate=old.clone(); duplicate.file="duplicate.jar".into();vec![old.clone(),duplicate]},
        {let mut different=old.clone(); different.file="different.jar".into(); different.enrichment.file_metadata[0].version_id=Some("NewV".into());vec![old.clone(),different]} ] {
        let mut graph=Graph::new(&request()).unwrap();
        assert!(graph.rebuild(&fixture,&[],"1.20.1",Some(ModLoaderType::Fabric),&rows,true,&rx).await.is_err());
        assert!(!graph.complete);
    }
    let pinned=catalog(&[("Root",bytes,json!([reference("Req","required")])),("Req",bytes,json!([]))]);
    let mut graph=Graph::new(&request()).unwrap();
    assert!(graph.rebuild(&pinned,&[],"1.20.1",Some(ModLoaderType::Fabric),std::slice::from_ref(&old),true,&rx).await.unwrap_err().contains("不同精确版本"));
    let mut graph=Graph::new(&request()).unwrap();
    graph.rebuild(&fixture,&[],"1.20.1",Some(ModLoaderType::Fabric),&[installed("Root","RootV",bytes),old],true,&rx).await.unwrap();
    assert!(graph.complete && graph.files().is_empty());
    assert!(graph.items().iter().all(|i|i.needs_acquisition==Some(false)));
}
#[tokio::test]
async fn cached_installed_version_still_needs_explicit_canonical_environment_compatibility() {
    let bytes=b"exact-installed-fixture"; let mut incompatible=version("Req",bytes,json!([])); incompatible["game_versions"]=json!(["1.21.1"]);
    let fixture=Catalog::acquisition_fixture(&[("/project/Root",json!({"id":"Root","project_type":"mod"})),
        ("/version/RootV",version("Root",bytes,json!([{"project_id":"Req","dependency_type":"required"}]))),
        ("/project/Req",json!({"id":"Req","project_type":"mod"})),
        ("/version/ReqV",incompatible)]);
    let mut graph=Graph::new(&request()).unwrap(); let (_tx,rx)=tokio::sync::watch::channel(false);
    assert!(graph.rebuild(&fixture,&[],"1.20.1",Some(ModLoaderType::Fabric),&[installed("Req","ReqV",bytes)],true,&rx).await.unwrap_err().contains("Minecraft/Loader"));
}
#[tokio::test]
async fn environment_spec_change_projects_stale_without_writing_or_issuing_token() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({})); let (_,_,view)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let mut instance=app.get("instance").await.unwrap();
    let path=instance.metadata.instance_dir.join(format!(".mcs/mod-additions/batch-{}.json",view.batch_id));
    let before=std::fs::read(&path).unwrap(); instance.metadata.launch_spec.jvm_args.push("-Dselection.fixture=changed".into());
    let stale=app.mod_operations().additions.batch_view(&instance,&view.batch_id,"owner").unwrap();
    assert_eq!(stale.phase,BatchPhase::Stale); assert!(stale.selection_token.is_none());
    assert!(!stale.capabilities.can_acquire && !stale.capabilities.can_commit); assert_eq!(before,std::fs::read(&path).unwrap());
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn optional_names_use_direct_metadata_without_resolving_unselected_closure_and_failure_is_soft() {
    let bytes=b"metadata-only";
    let fixture=Catalog::acquisition_fixture(&[("/project/Root",json!({"id":"Root","project_type":"mod"})),
        ("/version/RootV",version("Root",bytes,json!([reference("Opt","optional"),reference("Unknown","optional")]))),
        ("/project/Opt",json!({"id":"Opt","project_type":"mod","title":"Readable optional name"}))]);
    let budget=crate::catalog::budget::BatchBudget::default(); let fixture=fixture.with_acquisition_budget(&budget);
    let mut graph=Graph::new(&request()).unwrap();let (_tx,rx)=tokio::sync::watch::channel(false);
    graph.rebuild(&fixture,&[],"1.20.1",Some(ModLoaderType::Fabric),&[],false,&rx).await.unwrap();
    graph.supplement_names(&fixture,&[]).await;
    assert!(graph.complete); assert_eq!(graph.files().len(),1);
    let opt=graph.nodes.iter().find(|n|n.item.project_id.as_deref()==Some("Opt")).unwrap();
    assert_eq!(opt.item.name.as_deref(),Some("Readable optional name")); assert!(opt.candidate.is_none());
    assert!(graph.nodes.iter().find(|n|n.item.project_id.as_deref()==Some("Unknown")).unwrap().item.name.is_none());
}
#[tokio::test]
async fn waiting_previews_release_workers_but_instance_live_limit_is_enforced() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({})); let mut views=Vec::new();
    for _ in 0..4 { let (_,_,view)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await; assert_eq!(view.phase,BatchPhase::SelectionReady); views.push(view); }
    let svc=&app.mod_operations().additions;
    assert!(!svc.busy("instance")); assert_eq!(svc.semaphore.available_permits(),4);
    assert!(svc.create_batch("instance",request(),"owner").await.unwrap_err().contains("批次"));
    svc.cancel_batch("instance",&views[0].batch_id,CancelBatchRequest {client_request_id:nonce()},"owner").await.unwrap();
    let (_,_,next)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await; assert_eq!(next.phase,BatchPhase::SelectionReady);
    assert!(!app.get("instance").await.unwrap().metadata.instance_dir.join(".mcs/mod-additions/staging").exists());
    app.shutdown().await.unwrap();
}
#[test]
fn json_receipt_fingerprint_normalizes_sets_without_accepting_duplicates_or_payload_changes() {
    let a=json!({"expected_revision":1,"optional_ids":["a","b"],"client_request_id":"id"});
    let b=json!({"expected_revision":1,"optional_ids":["b","a"],"client_request_id":"id"});
    let c=json!({"expected_revision":1,"optional_ids":["a","a"],"client_request_id":"id"});
    assert_eq!(super::coordinator::payload("select",Some("batch"),&a).unwrap(),super::coordinator::payload("select",Some("batch"),&b).unwrap());
    assert_ne!(super::coordinator::payload("select",Some("batch"),&a).unwrap(),super::coordinator::payload("select",Some("batch"),&c).unwrap());
}

#[tokio::test]
async fn orphaned_stage_tasks_and_receipts_are_passively_unavailable_not_permanently_running() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({})); let (request,operation,view)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let svc=&app.mod_operations().additions; let instance=app.get("instance").await.unwrap();
    let root=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).unwrap();
    let dir=additions::storage::StorageDir::open_with_root(&root,false).unwrap().unwrap();
    let mut task=svc.get_task_for_actor(&instance,&operation.request.task_id,"owner").unwrap();
    task.status=additions::types::TaskStatus::Running; task.finished_ms=None;
    dir.write_json(&format!("{}.json",task.id),&task,128*1024).unwrap(); dir.write_json("latest-task.json",&task,128*1024).unwrap();
    let mut receipt=svc.read_receipt(&instance,&root,&request.client_request_id,"owner").unwrap().unwrap();
    receipt.view.status=RequestStatus::Accepted; receipt.save(&root).unwrap();
    let before=std::fs::read(dir.path().join(format!("{}.json",task.id))).unwrap();
    let replacement=Service::new(Arc::downgrade(&app));
    let projected=replacement.get_task_for_actor(&instance,&task.id,"owner").unwrap();
    assert_eq!(projected.status,additions::types::TaskStatus::Failed); assert_eq!(projected.phase,"batch_unavailable");
    assert!(replacement.list_tasks_for_actor(&instance,"owner").iter().all(|t|!t.status.active()));
    assert_eq!(replacement.batch_request(&instance,&request.client_request_id,"owner").unwrap().request.status,RequestStatus::Unavailable);
    assert_eq!(replacement.batch_view(&instance,&view.batch_id,"owner").unwrap().phase,BatchPhase::Unavailable);
    assert_eq!(before,std::fs::read(dir.path().join(format!("{}.json",task.id))).unwrap());
    // Publication uncertainty is terminal for UI work tracking, never success;
    // its raw history remains untouched and the gate still requires evidence.
    task.kind=additions::types::TaskKind::Install; dir.write_json(&format!("{}.json",task.id),&task,128*1024).unwrap();
    let unknown=replacement.get_task_for_actor(&instance,&task.id,"owner").unwrap();
    assert_eq!(unknown.status,additions::types::TaskStatus::Failed);assert_eq!(unknown.phase,"execution_unavailable");
    assert_eq!(dir.read_json::<additions::types::Task>(&format!("{}.json",task.id),128*1024).unwrap().unwrap().status,additions::types::TaskStatus::Running);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_interrupts_pending_multipart_body_and_drains_the_receiving_worker() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({})); let (_,_,preview)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let waiting=start(&app,&preview).await; let request_id=nonce();
    let (tx,rx)=tokio::sync::mpsc::channel::<Result<axum::body::Bytes,std::io::Error>>(2);
    let prefix=format!("--b\r\nContent-Disposition: form-data; name=\"client_request_id\"\r\n\r\n{request_id}\r\n--b\r\nContent-Disposition: form-data; name=\"expected_revision\"\r\n\r\n{}\r\n--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"root.jar\"\r\n\r\n",waiting.revision);
    tx.send(Ok(prefix.into())).await.unwrap();
    let body=Body::from_stream(futures_util::stream::unfold(rx,|mut rx|async {rx.recv().await.map(|chunk|(chunk,rx))}));
    let request=Request::builder().method("POST").uri(format!("/api/instances/instance/mods/additions/batches/{}/files",waiting.batch_id))
        .header("content-type","multipart/form-data; boundary=b").body(body).unwrap();
    let routes=router(app.clone()); let uploading=tokio::spawn(async move { routes.oneshot(request).await.unwrap() });
    let svc=&app.mod_operations().additions;let instance=app.get("instance").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3),async {
        loop { if svc.list_tasks_for_actor(&instance,"owner").iter().any(|t|t.phase=="receiving_upload") {break;} tokio::time::sleep(std::time::Duration::from_millis(5)).await; }
    }).await.unwrap();
    svc.cancel_batch("instance",&waiting.batch_id,CancelBatchRequest {client_request_id:nonce()},"owner").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3),uploading).await.expect("body read must be interruptible").unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1),tx.closed()).await.unwrap();
    assert!(!svc.busy("instance")); assert_eq!(svc.semaphore.available_permits(),4);
    assert_eq!(svc.batch_view(&instance,&waiting.batch_id,"owner").unwrap().phase,BatchPhase::Cancelled);
    assert_eq!(svc.batch_request(&instance,&request_id,"owner").unwrap().request.status,RequestStatus::Cancelled);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn mismatched_upload_preserves_previously_verified_slots_and_receipt_binds_actual_bytes() {
    let _validation=additions::community::lock_validation_fixture().await;
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let root=jar("selection_root",json!({}));let dependency=jar("selection_dependency",json!({}));
    let (_,_,preview)=preview(&app,catalog(&[("Root",&root,json!([reference("Req","required")])),("Req",&dependency,json!([]))])).await;
    let waiting=start(&app,&preview).await;let routes=router(app.clone()); let svc=&app.mod_operations().additions;
    let id=nonce();let(status,value)=upload(&routes,&waiting,&id,&dependency).await;assert_eq!(status,StatusCode::ACCEPTED,"{value}");
    let partially=wait(svc,&app,&waiting.batch_id).await;assert_eq!(partially.phase,BatchPhase::AwaitingFiles);
    assert_eq!(partially.files.iter().filter(|f|f.state==FileState::Verified).count(),1);
    let instance=app.get("instance").await.unwrap();let pinned=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).unwrap();
    let receipt=svc.read_receipt(&instance,&pinned,&id,"owner").unwrap().unwrap();
    let log = |task: &str| std::fs::read_to_string(instance.metadata.instance_dir.join(format!(".mcs/operations/add/{task}.log"))).unwrap();
    let verified = partially.files.iter().find(|f| f.state == FileState::Verified).unwrap();
    assert!(log(&receipt.view.task_id).contains(&format!("已校验并暂存：{}", verified.filename)));
    assert_eq!(receipt.upload_size,Some(dependency.len() as u64));assert_eq!(receipt.upload_sha512,Some(format!("{:x}",sha2::Sha512::digest(&dependency))));
    let invalid=nonce();let(status,value)=upload(&routes,&partially,&invalid,b"not the selected bytes").await;
    assert_eq!(status,StatusCode::ACCEPTED,"{value}");assert_eq!(value["request"]["error_code"],"artifact_unmatched");
    assert!(log(value["request"]["task_id"].as_str().unwrap()).contains("上传文件与所需文件不匹配"));
    let still_waiting=wait(svc,&app,&waiting.batch_id).await;assert_eq!(still_waiting.files.iter().filter(|f|f.state==FileState::Verified).count(),1);
    let(status,_)=upload(&routes,&still_waiting,&nonce(),&root).await;assert_eq!(status,StatusCode::ACCEPTED);
    let ready=wait(svc,&app,&waiting.batch_id).await;assert_eq!(ready.phase,BatchPhase::FinalReview,"{:?}",ready.issues);
    assert!(log(ready.current_task_id.as_ref().unwrap()).contains("已生成安装计划，请查看后确认；尚未安装"));
    assert!(!instance.metadata.instance_dir.join("mods/root.jar").exists());
    let cancel = svc.cancel_batch("instance",&ready.batch_id,CancelBatchRequest {client_request_id:nonce()},"owner").await.unwrap();
    assert!(log(&cancel.request.task_id).contains("已取消添加模组，未安装文件"));
    assert_eq!(svc.batch_view(&instance,&ready.batch_id,"owner").unwrap().phase,BatchPhase::Cancelled);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn waiting_batch_reference_survives_recent_task_ring_eviction() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({}));let (_,_,first)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let (_,_,second)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let svc=&app.mod_operations().additions;
    svc.instances.lock().unwrap().get_mut("instance").unwrap().recent.clear();
    let tasks=svc.list_tasks_for_actor(&app.get("instance").await.unwrap(),"owner");
    for id in [&first.batch_id,&second.batch_id] { assert!(tasks.iter().any(|t|t.batch_id.as_ref()==Some(id))); }
    assert!(tasks.len() <= 4); app.shutdown().await.unwrap();
}
#[tokio::test]
async fn global_live_reservations_block_admission_before_metadata_or_artifact_storage() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let svc=&app.mod_operations().additions;
    for index in 0..super::retention::MAX_LIVE { svc.batches.live_limits.lock().unwrap().insert(nonce(),format!("other-{index}")); }
    assert!(svc.create_batch("instance",request(),"owner").await.is_err());
    assert!(!app.get("instance").await.unwrap().metadata.instance_dir.join(".mcs/mod-additions").exists());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn expired_get_is_passive_and_background_expiry_releases_live_reservation() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({}));let (_,_,view)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let svc=&app.mod_operations().additions;let instance=app.get("instance").await.unwrap();
    {
        let live=svc.batches.live.lock().unwrap();let batch=live.get(&view.batch_id).unwrap();let mut record=batch.record.lock().unwrap();
        record.expires_at_ms=0;record.save(&batch.root).unwrap();
    }
    let expired=svc.batch_view(&instance,&view.batch_id,"owner").unwrap();assert_eq!(expired.phase,BatchPhase::Expired);assert!(expired.selection_token.is_none());
    assert!(svc.batches.live.lock().unwrap().contains_key(&view.batch_id),"GET must not clean up");
    assert!(svc.expire_batch(&view.batch_id));assert!(!svc.batches.live_limits.lock().unwrap().contains_key(&view.batch_id));
    assert_eq!(svc.batch_view(&instance,&view.batch_id,"owner").unwrap().phase,BatchPhase::Expired);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn spawned_operation_response_keeps_durable_acceptance_when_views_and_receipt_path_are_unreadable() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({}));let (_,_,view)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let svc=app.mod_operations().additions.clone();let instance=app.get("instance").await.unwrap();
    let lock=svc.plan_lock("instance");let guard=lock.lock().await;
    let root=app.pin_mod_write_instance("instance").await.unwrap();let batch=svc.owned_batch(&instance,&root,&view.batch_id,"owner").unwrap();
    let request=SelectBatchRequest {expected_revision:view.revision,optional_ids:vec![],client_request_id:nonce()};
    let digest=super::coordinator::payload("select",Some(&view.batch_id),&request).unwrap();
    let work=svc.reserve_batch(&instance,root,batch,"owner",&request.client_request_id,digest,BatchPhase::ResolvingMetadata).unwrap();
    let accepted=work.receipt.view.clone();
    tokio::spawn(super::workers::metadata(work,app.clone(),instance.clone(),vec![],catalog(&[("Root",&bytes,json!([]))])));
    // No await between spawn and injection: the operation is admitted, and its
    // original receipt exists, but response-time path reads cannot succeed.
    let original=&instance.metadata.instance_dir;let moved=original.with_file_name("temporarily-unreadable");
    std::fs::rename(original,&moved).unwrap();
    assert!(svc.batch_request(&instance,&request.client_request_id,"owner").unwrap_err().starts_with("outcome_unknown:"));
    let response=svc.accepted_response(&instance,accepted,"owner");
    assert_eq!(response.request.status,RequestStatus::Accepted);assert_eq!(response.request.client_request_id,request.client_request_id);assert!(response.batch.is_none());
    std::fs::rename(&moved,original).unwrap();drop(guard);
    assert_eq!(wait(&svc,&app,&view.batch_id).await.phase,BatchPhase::SelectionReady);
    assert_eq!(svc.batch_request(&instance,&request.client_request_id,"owner").unwrap().request.status,RequestStatus::Succeeded);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn receipt_decode_failure_on_json_replay_is_http_outcome_unknown_not_a_new_rejection() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({}));let (request,_,view)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let instance=app.get("instance").await.unwrap();
    std::fs::write(instance.metadata.instance_dir.join(format!(".mcs/mod-additions/request-{}.json",request.client_request_id)),b"{broken").unwrap();
    let response=router(app.clone()).oneshot(Request::builder().method("POST").uri("/api/instances/instance/mods/additions/batches")
        .header("content-type","application/json").body(Body::from(serde_json::to_vec(&request).unwrap())).unwrap()).await.unwrap();
    assert_eq!(response.status(),StatusCode::SERVICE_UNAVAILABLE);
    let body:Value=serde_json::from_slice(&to_bytes(response.into_body(),8192).await.unwrap()).unwrap();assert_eq!(body["error"],"outcome_unknown");
    assert_eq!(app.mod_operations().additions.batch_view(&instance,&view.batch_id,"owner").unwrap().revision,view.revision);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn second_record_write_failure_after_receipt_acceptance_is_http_outcome_unknown() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({}));let (_,_,view)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let instance=app.get("instance").await.unwrap();let path=instance.metadata.instance_dir.join(format!(".mcs/mod-additions/batch-{}.json",view.batch_id));
    std::fs::remove_file(&path).unwrap();std::fs::create_dir(&path).unwrap();
    let request_id=nonce();let request=SelectBatchRequest {expected_revision:view.revision,optional_ids:vec![],client_request_id:request_id.clone()};
    let response=router(app.clone()).oneshot(Request::builder().method("POST").uri(format!("/api/instances/instance/mods/additions/batches/{}/select",view.batch_id))
        .header("content-type","application/json").body(Body::from(serde_json::to_vec(&request).unwrap())).unwrap()).await.unwrap();
    assert_eq!(response.status(),StatusCode::SERVICE_UNAVAILABLE);
    let body:Value=serde_json::from_slice(&to_bytes(response.into_body(),8192).await.unwrap()).unwrap();assert_eq!(body["error"],"outcome_unknown");
    let svc=&app.mod_operations().additions;
    assert!(instance.metadata.instance_dir.join(format!(".mcs/mod-additions/request-{request_id}.json")).exists());
    assert!(!svc.busy("instance"));assert!(!svc.batches.live.lock().unwrap().contains_key(&view.batch_id));
    assert_eq!(svc.batch_request(&instance,&request_id,"owner").unwrap().request.status,RequestStatus::Failed);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn late_cancellation_after_worker_resource_transfer_revokes_lease_before_admission_drains() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({}));let (_,_,view)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let waiting=start(&app,&view).await;let svc=&app.mod_operations().additions;
    let mut work=svc.admit_batch_upload("instance",&view.batch_id,waiting.revision,&nonce(),"owner").await.unwrap();
    work.finish(BatchPhase::AwaitingFiles,None);
    // Model the narrow Work::drop -> Admission::drop window: all artifact work
    // ended and its lease was transferred, but the slot is still draining.
    *work.batch.staging.lock().unwrap()=work.admission.staging.take();work.batch.record.lock().unwrap().worker_active=false;
    let response=svc.cancel_batch("instance",&view.batch_id,CancelBatchRequest {client_request_id:nonce()},"owner").await.unwrap();
    assert_eq!(response.batch.unwrap().phase,BatchPhase::Cancelled);
    assert!(work.batch.staging.lock().unwrap().is_none());assert!(svc.busy("instance"));
    drop(work);assert!(!svc.busy("instance"));app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancellation_second_record_failure_is_unknown_http_but_still_interrupts_and_drains_owned_work() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({}));let (_,_,view)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let waiting=start(&app,&view).await;let svc=&app.mod_operations().additions;
    let work=svc.admit_batch_upload("instance",&view.batch_id,waiting.revision,&nonce(),"owner").await.unwrap();
    let instance=app.get("instance").await.unwrap();let path=instance.metadata.instance_dir.join(format!(".mcs/mod-additions/batch-{}.json",view.batch_id));
    std::fs::remove_file(&path).unwrap();std::fs::create_dir(&path).unwrap();
    let request_id=nonce();let response=router(app.clone()).oneshot(Request::builder().method("POST")
        .uri(format!("/api/instances/instance/mods/additions/batches/{}/cancel",view.batch_id)).header("content-type","application/json")
        .body(Body::from(json!({"client_request_id":request_id}).to_string())).unwrap()).await.unwrap();
    assert_eq!(response.status(),StatusCode::SERVICE_UNAVAILABLE);
    let body:Value=serde_json::from_slice(&to_bytes(response.into_body(),8192).await.unwrap()).unwrap();assert_eq!(body["error"],"outcome_unknown");
    assert!(*work.admission.job.cancel_rx().borrow(),"accepted cancellation must not depend on second-record persistence");
    drop(work);assert!(!svc.busy("instance"));
    assert_eq!(svc.batch_request(&instance,&request_id,"owner").unwrap().request.status,RequestStatus::Cancelled);
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn canonical_cached_optional_label_precedes_network_and_never_becomes_identity() {
    let bytes=b"exact cached root";let fixture=catalog(&[("Root",bytes,json!([reference("Opt","optional")]))]);
    let mut row=installed("Root","RootV",bytes);
    row.enrichment.file_metadata[0].exact_file.as_mut().unwrap().dependencies=Some(vec![crate::mod_platform::PlatformDependency {
        project_id:Some("Opt".into()),version_id:Some("OptV".into()),kind:crate::mod_platform::DependencyKind::Optional }]);
    row.enrichment.file_metadata[0].dependency_names=vec![crate::mod_enrichment::ProjectName {provider:crate::mod_enrichment::Provider::Modrinth,
        project_id:"Opt".into(),name:Some("Cached optional label".into()),checked_ms:1,retry_after_ms:0}];
    let mut graph=Graph::new(&request()).unwrap();let (_tx,rx)=tokio::sync::watch::channel(false);
    graph.rebuild(&fixture,&[],"1.20.1",Some(ModLoaderType::Fabric),&[row.clone()],true,&rx).await.unwrap();
    graph.supplement_names(&fixture,&[row]).await;
    let opt=graph.items().into_iter().find(|i|i.project_id.as_deref()==Some("Opt")).unwrap();
    assert_eq!(opt.name.as_deref(),Some("Cached optional label"));assert!(opt.identity.is_none() && opt.needs_acquisition.is_none());
    assert_eq!(opt.installed_state,InstalledState::Unknown);
}

#[tokio::test]
async fn platform_client_only_risk_survives_selection_and_is_required_in_actual_review() {
    let _validation=additions::community::lock_validation_fixture().await;
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({}));
    let fixture=Catalog::acquisition_fixture(&[("/project/Root",json!({"id":"Root","project_type":"mod","title":"Root","server_side":"unsupported"})),
        ("/version/RootV",version("Root",&bytes,json!([])))]);
    let (_,_,view)=preview(&app,fixture).await;
    assert!(view.issues.iter().any(|i|i.code=="client_only_environment" && i.requires_acknowledgement));
    let waiting=start(&app,&view).await;let(status,body)=upload(&router(app.clone()),&waiting,&nonce(),&bytes).await;
    assert_eq!(status,StatusCode::ACCEPTED,"{body}");let ready=wait(&app.mod_operations().additions,&app,&view.batch_id).await;
    assert!(ready.plan.unwrap().risks.iter().any(|risk|risk.code=="client_only_environment"));
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn installed_conflict_is_checked_in_preview_and_again_when_readiness_establishes_evidence() {
    let bytes=b"exact fixture";let fixture=catalog(&[("Root",bytes,json!([reference("Req","incompatible")]))]);
    let row=installed("Req","ReqV",bytes);let (_tx,rx)=tokio::sync::watch::channel(false);
    let mut graph=Graph::new(&request()).unwrap();
    assert!(graph.rebuild(&fixture,&[],"1.20.1",Some(ModLoaderType::Fabric),std::slice::from_ref(&row),true,&rx).await.unwrap_err().contains("冲突对象已启用"));
    let mut graph=Graph::new(&request()).unwrap();graph.rebuild(&fixture,&[],"1.20.1",Some(ModLoaderType::Fabric),&[],false,&rx).await.unwrap();
    assert!(graph.check_conflicts(std::slice::from_ref(&row),true).is_err());
    let mut disabled=row;disabled.enabled=false;assert!(graph.check_conflicts(&[disabled],true).is_ok());
}
#[tokio::test]
async fn modrinth_exact_discovery_requires_canonical_member_hash_size_identity_and_origin() {
    let bytes=b"exact fixture";let hash=format!("{:x}",sha1::Sha1::digest(bytes));
    let path=format!("/version_file/{hash}?algorithm=sha1");
    let mut canonical=version("Root",bytes,json!([]));canonical["files"][0]["url"]=json!("https://cdn.modrinth.com/data/Root/versions/RootV/root.jar");
    for case in 0..5 {
        let mut value=canonical.clone();
        match case {1=>value["files"][0]["hashes"]["sha1"]=json!("0".repeat(40)),2=>value["files"][0]["size"]=json!(bytes.len()+1),
            3=>value["project_id"]=json!("Other"),4=>value["files"][0]["url"]=json!("https://cdn.modrinth.com.attacker.invalid/file.jar"),_=>()}
        let fixture=Catalog::acquisition_fixture(&[(&path,json!({"id":"RootV","project_id":"Root"})),
            ("/project/Root",json!({"id":"Root","project_type":"mod"})),("/version/RootV",value)]);
        let result=fixture.raw_modrinth_exact_file(&hash,bytes.len() as u64).await;
        assert_eq!(result.is_ok(),case==0,"case {case}: {result:?}");
    }
}

#[tokio::test]
async fn shortened_final_review_deadline_wakes_expiry_and_releases_the_plan_lease() {
    let _validation=additions::community::lock_validation_fixture().await;
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({}));let (_,_,view)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let waiting=start(&app,&view).await;upload(&router(app.clone()),&waiting,&nonce(),&bytes).await;
    let svc=&app.mod_operations().additions;let ready=wait(svc,&app,&view.batch_id).await;let plan=ready.plan.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    {
        let live=svc.batches.live.lock().unwrap();let batch=live.get(&view.batch_id).unwrap();let mut record=batch.record.lock().unwrap();
        record.expires_at_ms=super::super::now_ms()+50;record.save(&batch.root).unwrap();
    }
    tokio::time::timeout(std::time::Duration::from_secs(3),async {
        loop { if !svc.batches.live.lock().unwrap().contains_key(&view.batch_id) {break;} tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
    }).await.expect("shortened deadline must not sleep until previous 15-minute/one-hour deadline");
    assert!(!svc.instances.lock().unwrap().get("instance").unwrap().plan_staging.contains_key(&plan.plan_id));
    assert!(!svc.batches.live_limits.lock().unwrap().contains_key(&view.batch_id));app.shutdown().await.unwrap();
}
#[tokio::test]
async fn orphaned_install_projection_uses_only_its_matching_journal_and_never_rewrites_history() {
    use additions::types::{TaskKind,TaskStatus,CommitJournal,Task};
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({}));let (_,operation,view)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let instance=app.get("instance").await.unwrap();let svc=&app.mod_operations().additions;
    let root=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).unwrap();
    let dir=additions::storage::StorageDir::open_with_root(&root,false).unwrap().unwrap();
    let mut task=svc.get_task_for_actor(&instance,&operation.request.task_id,"owner").unwrap();
    task.kind=TaskKind::Install;task.status=TaskStatus::Running;task.plan_id=Some("fixture-plan".into());task.changed_files=Some(vec!["known.jar".into()]);
    dir.write_json(&format!("{}.json",task.id),&task,128*1024).unwrap();dir.write_json("latest-task.json",&task,128*1024).unwrap();
    let mut record=dir.read_json::<super::runtime::Record>(&format!("batch-{}.json",view.batch_id),512*1024).unwrap().unwrap();
    record.phase=BatchPhase::Submitted;record.execution_task_id=Some(task.id.clone());record.plan_id=task.plan_id.clone();record.expires_at_ms=0;record.save(&root).unwrap();
    let replacement=Service::new(Arc::downgrade(&app));
    let mut journal=CommitJournal { includes_squaremap_config: false,task_id:"other-task".into(),plan_id:"other-plan".into(),started_ms:0,finished_ms:None,in_progress:true,
        planned_files:vec!["other.jar".into()],changed_files:vec!["other.jar".into()],failed_files:vec![],refresh_error:None};
    additions::storage::save_commit_journal_with_root(&root,&journal).unwrap();
    let unknown=replacement.get_task_for_actor(&instance,&task.id,"owner").unwrap();
    assert_eq!(unknown.phase,"execution_unavailable");assert_eq!(unknown.changed_files,Some(vec!["known.jar".into()]));
    assert!(replacement.list_tasks_for_actor(&instance,"owner").iter().all(|t| !t.status.active()));
    assert_eq!(replacement.batch_view(&instance,&view.batch_id,"owner").unwrap().phase,BatchPhase::Unavailable);
    // An unrelated pending journal does not relabel this task's proven completion.
    task.status=TaskStatus::Succeeded;dir.write_json(&format!("{}.json",task.id),&task,128*1024).unwrap();
    assert_eq!(replacement.batch_view(&instance,&view.batch_id,"owner").unwrap().phase,BatchPhase::Completed);
    journal.task_id=task.id.clone();journal.plan_id="fixture-plan".into();journal.changed_files=vec!["partial.jar".into()];
    additions::storage::save_commit_journal_with_root(&root,&journal).unwrap();
    assert_eq!(replacement.batch_view(&instance,&view.batch_id,"owner").unwrap().phase,BatchPhase::RecoveryRequired);
    task.status=TaskStatus::Running;dir.write_json(&format!("{}.json",task.id),&task,128*1024).unwrap();
    let recovered=replacement.get_task_for_actor(&instance,&task.id,"owner").unwrap();assert_eq!(recovered.phase,"recovery_required");
    assert!(recovered.changed_files.unwrap().contains(&"partial.jar".into()));
    assert_eq!(dir.read_json::<Task>(&format!("{}.json",task.id),128*1024).unwrap().unwrap().status,TaskStatus::Running);
    additions::storage::clear_commit_journal_with_root(&root).unwrap();app.shutdown().await.unwrap();
}

#[tokio::test]
async fn known_instance_state_gates_acquisition_capabilities_without_revoking_selection_or_safe_cancel() {
    let (app,_temp)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("selection_root",json!({}));let (_,_,view)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let svc=&app.mod_operations().additions;let mut instance=app.get("instance").await.unwrap();
    instance.metadata.state=crate::instance::InstanceState::Running;instance.metadata.pid=Some(123);
    let blocked=svc.batch_view(&instance,&view.batch_id,"owner").unwrap();
    assert!(!blocked.capabilities.can_acquire);assert!(blocked.capabilities.can_select && blocked.capabilities.can_cancel);
    assert!(blocked.issues.iter().any(|i|i.code=="instance_not_stopped"));assert_eq!(blocked.phase,BatchPhase::SelectionReady);
    assert_eq!(blocked.expires_at_ms,view.expires_at_ms);
    instance.metadata.state=crate::instance::InstanceState::Stopped;instance.metadata.pid=None;instance.recovery_required=true;
    let blocked=svc.batch_view(&instance,&view.batch_id,"owner").unwrap();assert!(!blocked.capabilities.can_acquire);
    assert!(blocked.issues.iter().any(|i|i.code=="recovery_required"));assert!(blocked.capabilities.can_cancel);
    instance.recovery_required=false;
    let restored=svc.batch_view(&instance,&view.batch_id,"owner").unwrap();
    assert!(restored.capabilities.can_acquire);assert_eq!(restored.selection_token,view.selection_token);assert_eq!(restored.revision,view.revision);
    instance.metadata.state=crate::instance::InstanceState::Crashed;
    assert!(svc.batch_view(&instance,&view.batch_id,"owner").unwrap().capabilities.can_acquire);
    assert_eq!(restored.expires_at_ms,view.expires_at_ms);app.shutdown().await.unwrap();
}

#[tokio::test]
async fn mods_status_batch_tracks_live_bytes_without_durable_record_changes() {
    let (app, _dir)=additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let bytes=jar("sample_root",json!({}));
    let (_,_,view)=preview(&app,catalog(&[("Root",&bytes,json!([]))])).await;
    let instance=app.get("instance").await.unwrap();
    let svc=app.mod_operations().additions.clone();
    let batch=svc.batches.live.lock().unwrap().get(&view.batch_id).unwrap().clone();
    let transfer=batch.transfer.begin("one.jar");
    let sample=|actor|svc.batch_status_stamp(&instance,actor).unwrap();
    let before=sample("owner");let other=sample("peer");let rev=batch.record.lock().unwrap().revision;
    transfer.update(17,200);
    assert_ne!(before,sample("owner"));assert_eq!(other,sample("peer"));assert_eq!(rev,batch.record.lock().unwrap().revision);
    // A concurrent writer may hold this lock while persisting. A reader must
    // neither block the registry nor mistake contention for a dropped batch.
    { let _locked=batch.record.lock().unwrap();assert!(svc.batch_status_stamp(&instance,"owner").is_none()); }
    drop(batch);app.shutdown().await.unwrap();
}
