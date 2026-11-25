use super::*;
use crate::api_mods::additions::{community, tests as fixtures};
use crate::modpack::ModLoaderType;
use sha2::Digest;
use std::path::PathBuf;

async fn terminal(svc: &Service, root: &Path, id: &str) -> Task {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let task = svc.get_task("instance", id, root).unwrap();
            if !task.status.active() { assert!(!svc.busy("instance")); return task; }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }).await.expect("fixture worker must really drain")
}

async fn prepared() -> (Arc<Application>, tempfile::TempDir, StoredInstance, String, Plan) {
    prepare_upload(false).await
}

async fn prepare_upload(with_copy: bool) -> (Arc<Application>, tempfile::TempDir, StoredInstance, String, Plan) {
    let (app, temp) = fixtures::application_fixture(ModLoaderType::Fabric).await;
    for provider in ["mods_modrinth_enabled", "mods_curseforge_enabled"] {
        app.config_store().set("fetcher", provider, crate::config::ConfigValue::Boolean(false)).await.unwrap();
    }
    let instance = app.get("instance").await.unwrap();
    let bytes = fixtures::jar_fixture(&[("fabric.mod.json", br#"{"schemaVersion":1,"id":"fixture","version":"1.0"}"#)]);
    let svc = &app.mod_operations().additions;
    if with_copy {
        let mods = instance.metadata.instance_dir.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::write(mods.join("original.jar"), &bytes).unwrap();
    }
    let (task, admission) = svc.reserve_upload_slot("instance").await.unwrap();
    std::fs::write(admission.staging.as_ref().unwrap().file_path("fixture.jar"), &bytes).unwrap();
    svc.launch_upload_inspect(admission, "fixture.jar".into(), bytes.len() as u64,
        format!("{:x}", sha1::Sha1::digest(&bytes)), format!("{:x}", sha2::Sha512::digest(&bytes)), Some("owner".into()));
    let done = terminal(svc, &instance.metadata.instance_dir, &task.id).await;
    assert_eq!(done.status, TaskStatus::Succeeded, "{:?}", done.error);
    assert_eq!(done.phase, "plan_ready");
    let plan = done.plan.unwrap();
    assert!(plan.blockers.is_empty() && plan.risks.iter().any(|r| r.code == "platform_declarations_unknown"));
    (app, temp, instance, task.id, plan)
}

fn assert_projection(svc: &Service, instance: &StoredInstance, task: &str, phase: &str) -> Task {
    let detail = svc.get_task_for_actor(instance, task, "owner").unwrap();
    let summary = svc.list_tasks_for_actor(instance, "owner").into_iter().find(|row| row.id == task).unwrap();
    assert_eq!(detail.status, TaskStatus::Succeeded, "preparation success is historical fact");
    assert_eq!(summary.status, detail.status);
    assert_eq!(summary.phase, phase);
    assert_eq!(detail.phase, phase);
    assert_eq!(detail.plan.is_some(), phase == "plan_ready");
    assert_eq!(summary.plan_expires_at_ms.is_some(), phase == "plan_ready");
    if phase != "plan_ready" { assert!(!serde_json::to_string(&detail).unwrap().contains("confirmation_token")); }
    detail
}

fn mutate_plan(root: &Path, id: &str, edit: impl FnOnce(&mut InternalPlan)) {
    let mut plan = storage::load_plan(root, id).unwrap().unwrap();
    edit(&mut plan);
    storage::save_plan(root, &plan).unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn plan_views_real_upload_select_and_commit_consume_immediately_and_never_return_old_token() {
    let _fixture = community::lock_validation_fixture().await;
    let (app, _temp, instance, task_id, plan) = prepare_upload(true).await;
    let svc = &app.mod_operations().additions;
    let root = &instance.metadata.instance_dir;
    let original_task_bytes = std::fs::read(root.join(format!(".mcs/mod-additions/{task_id}.json"))).unwrap();
    let selected = svc.select_plan("instance", &plan.plan_id, true, Some("owner".into())).await.unwrap();
    assert_ne!(plan.confirmation_token, selected.confirmation_token);
    let detail = assert_projection(svc, &instance, &task_id, "plan_ready");
    assert_eq!(serde_json::to_value(detail.plan.unwrap()).unwrap(), serde_json::to_value(&selected).unwrap());
    assert!(svc.commit_plan("instance", CommitRequest { plan_id: plan.plan_id.clone(), confirmation_token: plan.confirmation_token,
        acknowledge_risks: vec!["platform_declarations_unknown".into()] }, Some("owner".into())).await.is_err());
    let request = CommitRequest { plan_id: selected.plan_id.clone(), confirmation_token: selected.confirmation_token.clone(), acknowledge_risks: vec!["platform_declarations_unknown".into()] };
    let execution = svc.commit_plan("instance", request.clone(), Some("owner".into())).await.unwrap();
    // Current-thread runtime: commit's worker cannot poll before these reads.
    assert!(execution.status.active());
    assert!(execution.plan.is_none());
    assert_projection(svc, &instance, &task_id, "plan_submitted");
    assert!(svc.get_task_for_actor(&instance, &execution.id, "owner").unwrap().plan.is_none());
    let done = terminal(svc, root, &execution.id).await;
    assert_eq!(done.status, TaskStatus::Succeeded, "{:?}", done.error);
    assert_eq!(done.changed_files.as_deref(), Some(["fixture.jar".into()].as_slice()));
    assert!(done.plan.is_none());
    assert_projection(svc, &instance, &task_id, "plan_submitted");
    mutate_plan(root, &selected.plan_id, |p| p.plan.expires_at_ms = 1);
    assert_projection(svc, &instance, &task_id, "plan_submitted");
    assert!(svc.commit_plan("instance", request, Some("owner".into())).await.unwrap().plan.is_none());
    assert_eq!(std::fs::read(root.join(format!(".mcs/mod-additions/{task_id}.json"))).unwrap(), original_task_bytes,
        "GET/select/commit projection must not rewrite historical preparation audit");
    assert_eq!(std::fs::read(root.join("mods/fixture.jar")).unwrap(), std::fs::read(root.join("mods/original.jar")).unwrap());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn plan_views_expiry_cancel_missing_plan_and_missing_staging_agree_without_cleaning() {
    let _fixture = community::lock_validation_fixture().await;
    let (app, _temp, instance, task, plan) = prepared().await;
    let svc = &app.mod_operations().additions;
    let root = &instance.metadata.instance_dir;
    let path = root.join(format!(".mcs/mod-additions/plan-{}.json", plan.plan_id));
    let original = std::fs::read(&path).unwrap();
    let staging = root.join(".mcs/mod-additions/staging").join(&task);
    let staged_bytes = std::fs::read(staging.join("fixture.jar")).unwrap();
    mutate_plan(root, &plan.plan_id, |p| p.plan.expires_at_ms = 1);
    let expired_bytes = std::fs::read(&path).unwrap();
    assert_projection(svc, &instance, &task, "plan_expired");
    assert!(staging.join("fixture.jar").is_file());
    assert_eq!(std::fs::read(&path).unwrap(), expired_bytes);
    std::fs::write(&path, &original).unwrap();
    {
        let mut slots = svc.instances.lock().unwrap();
        slots.get_mut("instance").unwrap().plan_staging.get_mut(&plan.plan_id).unwrap().0 = 1;
    }
    assert_projection(svc, &instance, &task, "plan_expired");
    assert!(staging.is_dir(), "GET must not call expire_plans");
    svc.instances.lock().unwrap().get_mut("instance").unwrap().plan_staging.get_mut(&plan.plan_id).unwrap().0 = plan.expires_at_ms;
    std::fs::remove_file(&path).unwrap();
    assert_projection(svc, &instance, &task, "plan_unavailable");
    std::fs::write(&path, &original).unwrap();
    std::fs::remove_file(staging.join("fixture.jar")).unwrap();
    assert_projection(svc, &instance, &task, "plan_unavailable");
    assert!(staging.is_dir());
    std::fs::write(staging.join("fixture.jar"), &staged_bytes).unwrap();
    let moved = staging.with_extension("detached");
    std::fs::rename(&staging, &moved).unwrap();
    std::fs::create_dir(&staging).unwrap();
    std::fs::write(staging.join("fixture.jar"), &staged_bytes).unwrap();
    assert_projection(svc, &instance, &task, "plan_unavailable");
    assert!(moved.join("fixture.jar").exists());
    std::fs::remove_dir_all(&staging).unwrap();
    std::fs::rename(&moved, &staging).unwrap();
    assert_projection(svc, &instance, &task, "plan_ready");
    let cancelled = svc.cancel_task("instance", &task).unwrap();
    assert_eq!(cancelled.status, TaskStatus::Succeeded);
    assert_eq!(cancelled.phase, "plan_cancelled");
    let detail = assert_projection(svc, &instance, &task, "plan_cancelled");
    assert!(detail.cancel_requested && detail.plan.is_none());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    app.shutdown().await.unwrap();
}

// Capture persistent contents and inode/mtime/ctime, excluding atime because a
// read-only open can update it in the filesystem. No GET may remove/create/write.
fn disk_snapshot(root: &Path) -> std::collections::BTreeMap<PathBuf, (u64, i64, i64, i64, i64, Vec<u8>)> {
    fn visit(root: &Path, current: &Path, out: &mut std::collections::BTreeMap<PathBuf, (u64, i64, i64, i64, i64, Vec<u8>)>) {
        let meta = std::fs::symlink_metadata(current).unwrap();
        let bytes = if meta.is_file() { std::fs::read(current).unwrap() } else { vec![] };
        out.insert(current.strip_prefix(root).unwrap().into(), (meta.ino(), meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec(), bytes));
        if meta.is_dir() { for child in std::fs::read_dir(current).unwrap() { visit(root, &child.unwrap().path(), out); } }
    }
    let mut out = std::collections::BTreeMap::new(); visit(root, root, &mut out); out
}

#[tokio::test]
async fn plan_views_restart_is_read_only_and_cannot_reconstitute_lease_from_private_plan() {
    let _fixture = community::lock_validation_fixture().await;
    let (app, _temp, instance, task, plan) = prepared().await;
    let svc = &app.mod_operations().additions;
    let root = &instance.metadata.instance_dir;
    let restarted = Service::new(Arc::downgrade(&app)); // No in-process ownership survives a restart.
    let before = disk_snapshot(root);
    for _ in 0..4 {
        assert_projection(&restarted, &instance, &task, "plan_unavailable");
        assert_projection(svc, &instance, &task, "plan_ready");
    }
    assert_eq!(before, disk_snapshot(root));
    assert!(!restarted.busy("instance"));
    assert!(app.mod_operations().tasks.current("instance", crate::mod_operations::Kind::Sync).is_none());
    assert_eq!(Arc::strong_count(&svc.instances.lock().unwrap()["instance"].plan_staging[&plan.plan_id].1), 1);
    assert!(root.join(".mcs/mod-additions/staging").join(&task).is_dir());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn plan_views_scope_actor_generation_and_finalizing_remain_fail_closed() {
    let _fixture = community::lock_validation_fixture().await;
    let (app, _temp, instance, task, plan) = prepared().await;
    let svc = &app.mod_operations().additions;
    let root = &instance.metadata.instance_dir;
    assert!(svc.get_task_for_actor(&instance, &task, "other").is_none());
    assert!(svc.list_tasks_for_actor(&instance, "other").is_empty());
    assert!(svc.select_plan("instance", &plan.plan_id, false, Some("other".into())).await.is_err());
    assert!(svc.commit_plan("instance", CommitRequest { plan_id: plan.plan_id.clone(), confirmation_token: plan.confirmation_token.clone(), acknowledge_risks: vec!["platform_declarations_unknown".into()] }, Some("other".into())).await.is_err());
    assert!(svc.get_task("other-instance", &task, root).is_none());
    assert!(svc.list_tasks("other-instance", root).is_empty());
    let mut replacement = instance.clone(); replacement.metadata.created_at = "new-incarnation".into();
    assert!(svc.get_task_for_actor(&replacement, &task, "owner").is_none());
    mutate_plan(root, &plan.plan_id, |p| p.instance_ino = 0);
    assert_projection(svc, &instance, &task, "plan_unavailable");
    mutate_plan(root, &plan.plan_id, |p| p.instance_ino = std::fs::metadata(root).unwrap().ino());
    let terminal_task = svc.get_task_for_actor(&instance, &task, "owner").unwrap();
    let finalizing = ActiveJob::new(terminal_task);
    svc.instances.lock().unwrap().get_mut("instance").unwrap().active_job = Some(finalizing.clone());
    let view = svc.get_task_for_actor(&instance, &task, "owner").unwrap();
    assert_eq!(view.status, TaskStatus::Running); assert_eq!(view.phase, "finalizing"); assert!(view.plan.is_none());
    assert_eq!(svc.list_tasks_for_actor(&instance, "owner")[0].phase, "finalizing");
    assert!(svc.busy("instance"));
    finalizing.finish_drained();
    svc.instances.lock().unwrap().get_mut("instance").unwrap().active_job = None;
    assert_projection(svc, &instance, &task, "plan_ready");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn plan_views_http_gets_are_read_only_owner_scoped_and_use_selected_authority() {
    use axum::{body::{Body, to_bytes}, http::{Request, StatusCode}};
    use tower::ServiceExt;
    struct FixtureAuth;
    #[async_trait::async_trait]
    impl crate::auth::Authenticator for FixtureAuth {
        async fn authenticate(&self, session: &str) -> Result<crate::auth::Actor, crate::auth::AuthError> {
            match session {
                "owner" | "other" => Ok(crate::auth::Actor { sub: session.into(), username: session.into() }),
                _ => Err(crate::auth::AuthError::Unauthorized),
            }
        }
    }
    async fn get(routes: &axum::Router, uri: &str, actor: &str) -> (StatusCode, serde_json::Value) {
        let response = routes.clone().oneshot(Request::builder().uri(uri).header("Cookie", format!("mcs_session={actor}")).body(Body::empty()).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }
    let _fixture = community::lock_validation_fixture().await;
    let (app, _temp, instance, task, plan) = prepared().await;
    let svc = &app.mod_operations().additions;
    let selected = svc.select_plan("instance", &plan.plan_id, true, Some("owner".into())).await.unwrap();
    let routes = crate::api_mods::router(app.clone(), Arc::new(FixtureAuth), "http://fixture.invalid".into());
    let path = format!("/api/instances/instance/mods/additions/tasks/{task}");
    let before = disk_snapshot(&instance.metadata.instance_dir);
    let (status, owner) = get(&routes, &path, "owner").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(owner["phase"], "plan_ready");
    assert_eq!(owner["plan"]["confirmation_token"], selected.confirmation_token);
    let (status, other) = get(&routes, &path, "other").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(other.get("plan").is_none());
    let (_, other_list) = get(&routes, "/api/instances/instance/mods/additions/tasks", "other").await;
    assert_eq!(other_list["tasks"], serde_json::json!([]));
    let (_, list) = get(&routes, "/api/instances/instance/mods/additions/tasks", "owner").await;
    assert_eq!(list["tasks"][0]["phase"], "plan_ready");
    assert_eq!(list["tasks"][0]["plan_expires_at_ms"], selected.expires_at_ms);
    assert!(!list.to_string().contains("confirmation_token"));
    let (status, _) = get(&routes, &path, "unknown-session").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(before, disk_snapshot(&instance.metadata.instance_dir));
    // Identical-length mutation demonstrates that GET doesn't hash or parse the
    // JAR. Public readiness is not a substitute for the commit's strict checks.
    let staged = instance.metadata.instance_dir.join(".mcs/mod-additions/staging").join(&task).join("fixture.jar");
    let mut bytes = std::fs::read(&staged).unwrap(); bytes[0] ^= 1; std::fs::write(&staged, bytes).unwrap();
    assert_projection(svc, &instance, &task, "plan_ready");
    let execution = svc.commit_plan("instance", CommitRequest { plan_id: selected.plan_id, confirmation_token: selected.confirmation_token,
        acknowledge_risks: vec!["platform_declarations_unknown".into()] }, Some("owner".into())).await.unwrap();
    let done = terminal(svc, &instance.metadata.instance_dir, &execution.id).await;
    assert_eq!(done.status, TaskStatus::Failed);
    assert_projection(svc, &instance, &task, "plan_submitted");
    assert!(!instance.metadata.instance_dir.join("mods/fixture.jar").exists());
    let (_, consumed) = get(&routes, &path, "owner").await;
    assert_eq!(consumed["phase"], "plan_submitted");
    assert!(!consumed.to_string().contains("confirmation_token"));
    app.shutdown().await.unwrap();
}
