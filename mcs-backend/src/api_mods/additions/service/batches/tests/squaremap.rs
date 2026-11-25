use super::*;
use additions::types::{CommitRequest, Plan};
use crate::catalog::SQUAREMAP_PROJECT;

async fn squaremap_plan(app: &Arc<Application>, guided: bool, bytes: &[u8]) -> (String, Plan) {
    let svc = &app.mod_operations().additions;
    let request = CreateBatchRequest {
        install_intent: guided.then_some(InstallIntent::WorldSquaremap),
        project_id: SQUAREMAP_PROJECT.into(), version_id: format!("{SQUAREMAP_PROJECT}V"), ..request()
    };
    let result = PREPARE_CATALOG_FIXTURE.scope(catalog(&[(SQUAREMAP_PROJECT, bytes, json!([{ "project_id": "KOHu7RCS", "dependency_type": "optional" }]))]),
        svc.create_batch("instance", request, "owner")).await.unwrap();
    let id = result.request.batch_id;
    let selection = wait(svc, app, &id).await;
    let missing = start(app, &selection).await;
    assert_eq!(upload(&router(app.clone()), &missing, &nonce(), bytes).await.0, StatusCode::ACCEPTED);
    let review = wait(svc, app, &id).await;
    assert_eq!(review.install_intent.is_some(), guided);
    (id, review.plan.expect("final review"))
}
fn confirm(plan: &Plan) -> CommitRequest {
    CommitRequest { plan_id: plan.plan_id.clone(), confirmation_token: plan.confirmation_token.clone(),
        acknowledge_risks: plan.risks.iter().map(|r|r.code.clone()).collect() }
}

#[tokio::test]
async fn squaremap_world_batch_reconfirms_after_edit_and_installs_config_only_on_commit() {
    let _validator = additions::community::lock_validation_fixture().await;
    let (app, _temp) = additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let root = app.get("instance").await.unwrap().metadata.instance_dir;
    let path = root.join("squaremap/config.yml");
    let svc = &app.mod_operations().additions;
    let bytes = jar("squaremap", json!({}));
    let (id, initial) = squaremap_plan(&app, true, &bytes).await;
    assert_eq!(initial.squaremap_config.as_ref().unwrap()["action"], "create");
    assert!(!path.exists());
    // A stopped preview is not authority to install after the instance starts.
    use crate::application::{ApplicationStore, SqliteStore};
    let store = SqliteStore::open(&app.config().database_path).await.unwrap();
    let stopped = app.get("instance").await.unwrap();
    let mut running = stopped.clone();
    running.metadata.state = crate::instance::InstanceState::Running;
    store.save_instance(running).await.unwrap();
    assert!(svc.commit_plan("instance", confirm(&initial), Some("owner".into())).await.is_err());
    assert!(!path.exists() && !root.join("mods/pfb7zqk6.jar").exists());
    store.save_instance(stopped).await.unwrap();
    std::fs::create_dir(root.join("squaremap")).unwrap();
    let original = "# keep\nsettings:\n  debug-mode: true # toggle\n  unrelated: 42\n";
    std::fs::write(&path, original).unwrap();
    let stale = svc.commit_plan("instance", confirm(&initial), Some("owner".into())).await.unwrap_err();
    assert!(stale.contains("重新确认"), "{stale}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    let current = wait(svc, &app, &id).await.plan.unwrap();
    assert_eq!(current.squaremap_config.as_ref().unwrap()["action"], "update");
    assert_ne!(initial.confirmation_token, current.confirmation_token);
    svc.commit_plan("instance", confirm(&current), Some("owner".into())).await.unwrap();
    let result = wait(svc, &app, &id).await;
    assert_eq!(result.phase, BatchPhase::Completed, "{result:?}");
    assert_eq!(std::fs::read(root.join("mods/pfb7zqk6.jar")).unwrap(), bytes);
    let text = std::fs::read_to_string(path).unwrap();
    assert!(text.contains("debug-mode: false # toggle") && text.contains("unrelated: 42"));
    assert!(text.contains("update-checker: false") && text.contains("enabled: false"));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn squaremap_blocked_or_ordinary_batch_never_writes_unsafe_config() {
    let _validator = additions::community::lock_validation_fixture().await;
    for guided in [true, false] {
        let (app, _temp) = additions::tests::application_fixture(ModLoaderType::Fabric).await;
        let root = app.get("instance").await.unwrap().metadata.instance_dir;
        let path = root.join("squaremap/config.yml");
        std::fs::create_dir(root.join("squaremap")).unwrap();
        std::fs::write(&path, "settings: [\n").unwrap();
        let svc = &app.mod_operations().additions;
        let (id, plan) = squaremap_plan(&app, guided, &jar("squaremap", json!({}))).await;
        let execution = svc.commit_plan("instance", confirm(&plan), Some("owner".into())).await;
        if guided {
            assert_eq!(plan.squaremap_config.as_ref().unwrap()["action"], "blocked");
            assert!(!plan.blockers.is_empty() && execution.is_err());
            assert!(!root.join("mods/pfb7zqk6.jar").exists());
        } else {
            assert!(plan.squaremap_config.is_none());
            execution.unwrap();
            assert_eq!(wait(svc, &app, &id).await.phase, BatchPhase::Completed);
        }
        assert_eq!(std::fs::read_to_string(path).unwrap(), "settings: [\n");
        app.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn squaremap_intent_rejects_wrong_root_or_wrong_artifact() {
    let _validator = additions::community::lock_validation_fixture().await;
    let (app, _temp) = additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let svc = &app.mod_operations().additions;
    let request = CreateBatchRequest { install_intent: Some(InstallIntent::WorldSquaremap), ..request() };
    assert!(svc.create_batch("instance", request, "owner").await.is_err());
    let (_, plan) = squaremap_plan(&app, true, &jar("different", json!({}))).await;
    assert_eq!(plan.squaremap_config.as_ref().unwrap()["action"], "blocked");
    assert!(svc.commit_plan("instance", confirm(&plan), Some("owner".into())).await.is_err());
    app.shutdown().await.unwrap();
}

#[test]
fn squaremap_publication_failure_restores_original_config_or_absence() {
    use crate::{api_mods::additions::terrain, application::AppError};
    for existing in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let fd = std::fs::File::open(tmp.path()).unwrap();
        let path = tmp.path().join("squaremap/config.yml");
        let original = "settings:\n  debug-mode: true # user\n";
        if existing {
            std::fs::create_dir(tmp.path().join("squaremap")).unwrap();
            std::fs::write(&path, original).unwrap();
        }
        let reviewed = terrain::preview(&fd).unwrap();
        let result: Result<(), AppError> = terrain::publish(&fd, Some(&reviewed.revision), || {
            assert!(std::fs::read_to_string(&path).unwrap().contains("debug-mode: false"));
            Err(AppError::Conflict("fixture: JAR publication failed".into()))
        });
        assert!(result.unwrap_err().to_string().contains("fixture"));
        if existing { assert_eq!(std::fs::read_to_string(path).unwrap(), original); }
        else { assert!(!tmp.path().join("squaremap").exists()); }
    }
}

#[tokio::test]
async fn squaremap_review_projects_optional_name_from_legacy_batch_without_writing() {
    let _validator = additions::community::lock_validation_fixture().await;
    let (app, _temp) = additions::tests::application_fixture(ModLoaderType::Fabric).await;
    let (id, plan) = squaremap_plan(&app, true, &jar("squaremap", json!({}))).await;
    let svc = &app.mod_operations().additions;
    let instance = app.get("instance").await.unwrap();
    let dir = instance.metadata.instance_dir.join(".mcs/mod-additions");
    let batch_path = dir.join(format!("batch-{id}.json"));
    let plan_path = dir.join(format!("plan-{}.json", plan.plan_id));
    let batch_json: Value = serde_json::from_slice(&std::fs::read(&batch_path).unwrap()).unwrap();
    assert_eq!(batch_json["graph"]["nodes"][1]["item"]["name"], "Moonrise");
    let mut plan_json: Value = serde_json::from_slice(&std::fs::read(&plan_path).unwrap()).unwrap();
    assert_eq!(plan_json["plan"]["dependencies"][0]["name"], "Moonrise");
    // Simulate the old snapshots with neither copy of the label. Keep the actual review lease.
    let batch = svc.batches.live.lock().unwrap()[&id].clone();
    {
        let mut record = batch.record.lock().unwrap();
        record.graph.nodes[1].item.name = None;
        record.save(&batch.root).unwrap();
    }
    plan_json["plan"]["dependencies"][0]["name"] = Value::Null;
    std::fs::write(&plan_path, serde_json::to_vec(&plan_json).unwrap()).unwrap();
    let before = [std::fs::read(&batch_path).unwrap(), std::fs::read(&plan_path).unwrap()];
    let resumed = svc.batch_view(&instance, &id, "owner").unwrap();
    assert_eq!(resumed.items[1].name.as_deref(), Some("Moonrise"));
    assert!(!resumed.items[1].selected && resumed.items[1].identity.is_none());
    let review = resumed.plan.unwrap();
    assert_eq!(review.confirmation_token, plan.confirmation_token);
    assert_eq!(review.dependencies[0].id, "KOHu7RCS");
    assert_eq!(review.dependencies[0].name.as_deref(), Some("Moonrise"));
    assert!(!review.dependencies[0].will_install && !review.dependencies[0].required);
    assert_eq!(before, [std::fs::read(batch_path).unwrap(), std::fs::read(plan_path).unwrap()]);
    app.shutdown().await.unwrap();
}
