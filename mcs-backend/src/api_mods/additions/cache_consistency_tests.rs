//! Real, network-disabled application/scanner fixtures; no Minecraft process.
use super::*;
use crate::application::Application;
use crate::mod_operations::{Kind, Status};
use crate::modpack::ModLoaderType;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::watch;

type Updater = Arc<dyn Fn(Box<dyn FnOnce(&mut Task) + Send>) + Send + Sync>;

async fn fixture() -> (Arc<Application>, tempfile::TempDir, PathBuf, std::fs::File) {
    let (app, temp) = tests::application_fixture(ModLoaderType::Fabric).await;
    for provider in ["mods_modrinth_enabled", "mods_curseforge_enabled"] {
        app.config_store().set("fetcher", provider, crate::config::ConfigValue::Boolean(false)).await.unwrap();
    }
    let root = app.get("instance").await.unwrap().metadata.instance_dir;
    std::fs::create_dir(root.join("mods")).unwrap();
    std::fs::write(root.join("mods/base.jar"), tests::jar_fixture(&[("fabric.mod.json",
        br#"{"schemaVersion":1,"id":"base","version":"1.2.3"}"#)])).unwrap();
    let pinned = app.pin_mod_write_instance("instance").await.unwrap();
    (app, temp, root, pinned)
}

async fn prepare(app: &Arc<Application>, pinned: &std::fs::File) -> Result<(), String> {
    let task = crate::mod_operations::operation_id("modadd");
    community::begin_task_audit(app, "instance", pinned, &task, "mod_add_prepare", "fixture".into(), json!({"actor":"fixture"})).await?;
    let (_tx, rx) = watch::channel(false);
    let updater: Updater = Arc::new(|_| {});
    let (_, rows, physical) = community::preparation_snapshot(app, "instance", pinned, &task, rx, &updater).await?;
    assert_eq!(rows.len(), physical.len());
    assert!(rows.iter().all(|row| row.metadata.server_facts_complete));
    Ok(())
}

#[tokio::test]
async fn cache_consistency_cold_and_corrupt_rows_are_repaired_once_without_clearing() {
    let _quota = community::lock_validation_fixture().await;
    let (app, _temp, root, pinned) = fixture().await;
    let cold = community::verified_snapshot(&app, "instance", &pinned).await.unwrap_err();
    assert!(cold.contains("未覆盖全部物理文件"), "{cold}");
    prepare(&app, &pinned).await.unwrap();
    let metadata = root.join(".mcs/mod-metadata");
    std::fs::write(metadata.join("preserve-fixture"), b"never delete the cache").unwrap();
    let cases = [
        ("missing record", "DELETE FROM mod_file"),
        ("SHA512 mismatch", "UPDATE mod_file SET sha512 = printf('%0128d', 0)"),
        ("missing SHA512", "UPDATE mod_file SET sha512 = ''"),
        ("old parser", "UPDATE mod_file SET parser_version = 0"),
        ("enabled mapping", "UPDATE mod_file SET dir_state = 'disabled_user'"),
    ];
    for (label, sql) in cases {
        let before = app.mod_operations().tasks.current("instance", Kind::Diagnose).unwrap().id;
        rusqlite::Connection::open(metadata.join("index.sqlite3")).unwrap().execute(sql, []).unwrap();
        let error = community::verified_snapshot(&app, "instance", &pinned).await.unwrap_err();
        assert!(error.contains("缓存"), "{label}: {error}");
        eprintln!("reproduced {label}: {error}");
        prepare(&app, &pinned).await.unwrap_or_else(|e| panic!("{label}: {e}"));
        let after = app.mod_operations().tasks.current("instance", Kind::Diagnose).unwrap();
        assert_ne!(before, after.id);
        assert_eq!(after.status, Status::Succeeded);
        assert!(metadata.join("preserve-fixture").exists());
    }
    let last = app.mod_operations().tasks.current("instance", Kind::Diagnose).unwrap().id;
    prepare(&app, &pinned).await.unwrap();
    assert_eq!(last, app.mod_operations().tasks.current("instance", Kind::Diagnose).unwrap().id, "fresh facts must not rescan");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cache_consistency_sync_only_and_stale_facts_require_diagnosis() {
    let _quota = community::lock_validation_fixture().await;
    let (app, _temp, root, pinned) = fixture().await;
    app.request_mod_operation("instance", Kind::Sync, "fixture").await.unwrap();
    app.mod_operations().tasks.wait_idle().await;
    assert_eq!(app.mod_operations().tasks.current("instance", Kind::Sync).unwrap().status, Status::Succeeded);
    let sync_id = app.mod_operations().tasks.current("instance", Kind::Sync).unwrap().id;
    let error = community::verified_snapshot(&app, "instance", &pinned).await.unwrap_err();
    assert!(error.contains("完整已安装事实"), "{error}");
    prepare(&app, &pinned).await.unwrap();
    let report_path = root.join(".mcs/operations/diagnose/report.json");
    let mut report: serde_json::Value = serde_json::from_slice(&std::fs::read(&report_path).unwrap()).unwrap();
    report["facts_parser_version"] = json!(0);
    std::fs::write(&report_path, serde_json::to_vec(&report).unwrap()).unwrap();
    assert!(community::verified_snapshot(&app, "instance", &pinned).await.unwrap_err().contains("事实来源"));
    prepare(&app, &pinned).await.unwrap();
    // Upgrade-era report: old revision, no facts schema/parser/full facts.
    let mut legacy: serde_json::Value = serde_json::from_slice(&std::fs::read(&report_path).unwrap()).unwrap();
    legacy["revision"] = json!("pre-upgrade-revision");
    for field in ["facts_schema", "facts_parser_version", "local_facts"] { legacy.as_object_mut().unwrap().remove(field); }
    std::fs::write(&report_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert!(community::verified_snapshot(&app, "instance", &pinned).await.unwrap_err().contains("事实来源"));
    prepare(&app, &pinned).await.unwrap();
    assert_eq!(sync_id, app.mod_operations().tasks.current("instance", Kind::Sync).unwrap().id, "facts-only repair must not run provider sync");
    assert!(app.mod_operations().tasks.current("instance", Kind::Diagnose).unwrap().depends_on.is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cache_consistency_bad_archive_fails_after_one_scan_not_empty_inventory() {
    let _quota = community::lock_validation_fixture().await;
    let (app, _temp, root, pinned) = fixture().await;
    std::fs::write(root.join("mods/base.jar"), b"not a zip").unwrap();
    let error = prepare(&app, &pinned).await.unwrap_err();
    assert!(error.contains("完整已安装事实不可用"), "{error}");
    let diagnostic = app.mod_operations().tasks.current("instance", Kind::Diagnose).unwrap();
    assert!(community::verified_snapshot(&app, "instance", &pinned).await.is_err());
    assert_eq!(diagnostic.id, app.mod_operations().tasks.current("instance", Kind::Diagnose).unwrap().id);
    assert_eq!(std::fs::read(root.join("mods/base.jar")).unwrap(), b"not a zip");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cache_consistency_unsafe_inventory_never_schedules_scan() {
    let _quota = community::lock_validation_fixture().await;
    let (app, _temp, root, pinned) = fixture().await;
    std::os::unix::fs::symlink(root.join("mods/base.jar"), root.join("mods/link.jar")).unwrap();
    assert!(prepare(&app, &pinned).await.is_err());
    assert!(app.mod_operations().tasks.current("instance", Kind::Sync).is_none());
    app.shutdown().await.unwrap();
}

async fn terminal(app: &Arc<Application>, root: &std::path::Path, id: &str) -> Task {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let task = app.mod_operations().additions.get_task("instance", id, root).unwrap();
            if !task.status.active() {
                assert!(!app.mod_operations().additions.busy("instance"));
                return task;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }).await.expect("fixture task must drain")
}

#[tokio::test]
async fn cache_consistency_real_upload_repairs_cold_cache_but_select_commit_do_not_refresh_old_token() {
    use sha2::Digest;
    let _quota = community::lock_validation_fixture().await;
    let (app, _temp, root, pinned) = fixture().await;
    let bytes = tests::jar_fixture(&[("fabric.mod.json", br#"{"schemaVersion":1,"id":"consumer","version":"1","depends":{"base":">=1.2.0"}}"#)]);
    let svc = &app.mod_operations().additions;
    let (task, admission) = svc.reserve_upload_slot("instance").await.unwrap();
    std::fs::write(admission.staging.as_ref().unwrap().file_path("consumer.jar"), &bytes).unwrap();
    svc.launch_upload_inspect(admission, "consumer.jar".into(), bytes.len() as u64,
        format!("{:x}", sha1::Sha1::digest(&bytes)), format!("{:x}", sha2::Sha512::digest(&bytes)), Some("owner".into()));
    let done = terminal(&app, &root, &task.id).await;
    assert_eq!(done.status, TaskStatus::Succeeded, "{:?}", done.error);
    let plan = done.plan.unwrap();
    assert!(plan.blockers.is_empty() && plan.risks.iter().any(|r| r.code == "platform_declarations_unknown"), "{plan:?}");
    assert!(!root.join("mods/consumer.jar").exists(), "preparation must not publish");
    community::verified_snapshot(&app, "instance", &pinned).await.unwrap();
    let native_id = app.mod_operations().tasks.current("instance", Kind::Diagnose).unwrap().id;
    std::fs::write(root.join("mods/base.jar"), tests::jar_fixture(&[("fabric.mod.json", br#"{"schemaVersion":1,"id":"base","version":"2.0"}"#)])).unwrap();
    assert!(svc.select_plan("instance", &plan.plan_id, false, Some("owner".into())).await.is_err());
    let commit = svc.commit_plan("instance", CommitRequest { plan_id: plan.plan_id, confirmation_token: plan.confirmation_token, acknowledge_risks: vec!["platform_declarations_unknown".into()] }, Some("owner".into())).await.unwrap();
    let rejected = terminal(&app, &root, &commit.id).await;
    assert_eq!(rejected.status, TaskStatus::Failed);
    assert!(rejected.error.unwrap().contains("缓存"));
    assert_eq!(native_id, app.mod_operations().tasks.current("instance", Kind::Diagnose).unwrap().id);
    assert!(!root.join("mods/consumer.jar").exists());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cache_consistency_real_community_prepare_refreshes_before_offline_resolver_failure() {
    let _quota = community::lock_validation_fixture().await;
    let (app, _temp, root, pinned) = fixture().await;
    let task = app.mod_operations().additions.start_community_prepare("instance", PrepareRequest {
        provider: "modrinth".into(), project_id: "fixture-not-network".into(), version_id: "fixture".into(), include_dependencies: true,
    }, Some("owner".into())).await.unwrap();
    let done = terminal(&app, &root, &task.id).await;
    assert_eq!(done.status, TaskStatus::Failed);
    assert!(done.error.as_ref().is_some_and(|e| e.contains("invalid_stable_id")), "{:?}", done.error);
    community::verified_snapshot(&app, "instance", &pinned).await.unwrap();
    assert_eq!(app.mod_operations().tasks.current("instance", Kind::Diagnose).unwrap().status, Status::Succeeded);
    assert_eq!(std::fs::read_dir(root.join("mods")).unwrap().count(), 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cache_consistency_neoforge_legacy_report_one_upload_migrates_without_resync() {
    use sha2::Digest;
    let _quota = community::lock_validation_fixture().await;
    let (app, _temp) = tests::application_fixture(ModLoaderType::NeoForge).await;
    for provider in ["mods_modrinth_enabled", "mods_curseforge_enabled"] {
        app.config_store().set("fetcher", provider, crate::config::ConfigValue::Boolean(false)).await.unwrap();
    }
    let root = app.get("instance").await.unwrap().metadata.instance_dir;
    let pinned = app.pin_mod_write_instance("instance").await.unwrap();
    std::fs::create_dir(root.join("mods")).unwrap();
    let toml = b"modLoader=\"javafml\"\nloaderVersion=\"[4,)\"\nlicense=\"MIT\"\n[[mods]]\nmodId=\"base\"\nversion=\"1.0\"\n";
    std::fs::write(root.join("mods/base.jar"), tests::jar_fixture(&[("META-INF/neoforge.mods.toml", toml)])).unwrap();
    let sync = app.request_mod_operation("instance", Kind::Sync, "fixture-previous-sync").await.unwrap();
    app.mod_operations().tasks.wait_idle().await;
    assert_eq!(app.mod_operations().tasks.current("instance", Kind::Sync).unwrap().status, Status::Succeeded);
    let diagnostic_dir = root.join(".mcs/operations/diagnose");
    std::fs::create_dir_all(&diagnostic_dir).unwrap();
    let physical = community::scan_physical_inventory(&root.join("mods")).unwrap();
    std::fs::write(diagnostic_dir.join("report.json"), serde_json::to_vec(&json!({
        "schema":1,"revision":"before-upgrade","operation_id":"old-diagnosis",
        "files":[{"file":"base.jar","sha512":physical["base.jar"]}],"mods":[]
    })).unwrap()).unwrap();
    let before = community::verified_snapshot(&app, "instance", &pinned).await.unwrap_err();
    assert!(before.contains("事实来源"), "{before}");
    let upload_toml = b"modLoader=\"javafml\"\nloaderVersion=\"[4,)\"\nlicense=\"MIT\"\n[[mods]]\nmodId=\"consumer\"\nversion=\"1.0\"\n[[dependencies.consumer]]\nmodId=\"base\"\ntype=\"required\"\nversionRange=\"[1,)\"\nordering=\"NONE\"\nside=\"BOTH\"\n";
    let bytes = tests::jar_fixture(&[("META-INF/neoforge.mods.toml", upload_toml)]);
    let svc = &app.mod_operations().additions;
    let (task, admission) = svc.reserve_upload_slot("instance").await.unwrap();
    std::fs::write(admission.staging.as_ref().unwrap().file_path("consumer.jar"), &bytes).unwrap();
    svc.launch_upload_inspect(admission, "consumer.jar".into(), bytes.len() as u64,
        format!("{:x}", sha1::Sha1::digest(&bytes)), format!("{:x}", sha2::Sha512::digest(&bytes)), Some("owner".into()));
    let done = terminal(&app, &root, &task.id).await;
    assert_eq!(done.status, TaskStatus::Succeeded, "{:?}", done.error);
    let plan = done.plan.unwrap();
    assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
    assert!(!plan.risks.iter().any(|risk| risk.code.contains("missing_dependency")), "{:?}", plan.risks);
    assert_eq!(sync.id, app.mod_operations().tasks.current("instance", Kind::Sync).unwrap().id);
    let diagnosis = app.mod_operations().tasks.current("instance", Kind::Diagnose).unwrap();
    assert_eq!(diagnosis.status, Status::Succeeded);
    assert!(diagnosis.depends_on.is_none());
    community::verified_snapshot(&app, "instance", &pinned).await.unwrap();
    // Old confirmation cannot survive an external inventory addition, even after
    // a migration succeeded. Neither select nor commit may refresh it silently.
    std::fs::write(root.join("mods/external.jar"), b"external mutation").unwrap();
    assert!(svc.select_plan("instance", &plan.plan_id, false, Some("owner".into())).await.is_err());
    let commit = svc.commit_plan("instance", CommitRequest { plan_id: plan.plan_id, confirmation_token: plan.confirmation_token,
        acknowledge_risks: plan.risks.iter().map(|r| r.code.clone()).collect() }, Some("owner".into())).await.unwrap();
    assert_eq!(terminal(&app, &root, &commit.id).await.status, TaskStatus::Failed);
    assert_eq!(diagnosis.id, app.mod_operations().tasks.current("instance", Kind::Diagnose).unwrap().id);
    assert!(!root.join("mods/consumer.jar").exists());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cache_consistency_pending_journal_and_replaced_root_fail_without_scanning() {
    let _quota = community::lock_validation_fixture().await;
    let (app, _temp, root, pinned) = fixture().await;
    let journal = CommitJournal { includes_squaremap_config: false, task_id: "interrupted".into(), plan_id: "old-plan".into(), started_ms: 1, finished_ms: None,
        in_progress: true, planned_files: vec!["uncertain.jar".into()], changed_files: vec![], failed_files: vec![], refresh_error: None };
    storage::save_commit_journal_with_root(&pinned, &journal).unwrap();
    assert!(prepare(&app, &pinned).await.unwrap_err().contains("未决提交"));
    assert!(app.mod_operations().tasks.current("instance", Kind::Sync).is_none());
    assert!(storage::pending_commit_with_root(&pinned).unwrap());
    std::fs::rename(&root, root.with_file_name("original-instance")).unwrap();
    std::fs::create_dir(&root).unwrap();
    assert!(prepare(&app, &pinned).await.unwrap_err().contains("删除或重建"));
    assert!(!root.join(".mcs").exists());
    assert!(app.mod_operations().tasks.current("instance", Kind::Sync).is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cache_consistency_native_audit_io_failure_is_not_success_or_empty_library() {
    let _quota = community::lock_validation_fixture().await;
    let (app, _temp, root, pinned) = fixture().await;
    std::fs::create_dir_all(root.join(".mcs/operations")).unwrap();
    std::fs::write(root.join(".mcs/operations/sync"), b"not a directory").unwrap();
    let error = prepare(&app, &pinned).await.unwrap_err();
    assert!(error.contains("必要模组扫描") && error.contains("未成功"), "{error}");
    assert_eq!(app.mod_operations().tasks.current("instance", Kind::Sync).unwrap().status, Status::Failed);
    assert!(community::verified_snapshot(&app, "instance", &pinned).await.is_err());
    assert!(root.join("mods/base.jar").is_file());
    app.shutdown().await.unwrap();
}
