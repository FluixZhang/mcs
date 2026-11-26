//! Focused unit tests for mod additions schemas, plan selection,
//! RAII staging guarantees, CAS isolation, and security invariants.

use super::staging::{QuotaReservation, StagingDir};
use super::storage::{clear_commit_journal, pending_commit, save_commit_journal, StorageDir};
use super::types::*;

#[test]
fn test_public_plan_never_exposes_download_url() {
    let item = InstallItemView {
        file_name: "test-mod-1.0.jar".into(),
        size_bytes: 1024,
        sha1: Some("abc".into()),
        sha512: Some("def".into()),
        is_dependency: false,
        dependency_relation: None,
    };

    let serialized = serde_json::to_string(&item).unwrap();
    assert!(!serialized.contains("download_url"));
    assert!(!serialized.contains("url"));

    let plan = Plan {
        squaremap_config: None,
        plan_id: "plan-test-1".into(),
        confirmation_token: "token-123".into(),
        expires_at_ms: 9999999999,
        include_dependencies: true,
        target_mod: TargetModView {
            provider: Some("modrinth".into()),
            project_id: Some("proj-1".into()),
            version_id: Some("ver-1".into()),
            name: "Test Mod".into(),
            file_name: "test-mod.jar".into(),
            size_bytes: 2048,
            sha512: Some("sha512-test".into()),
            loader: Some("fabric".into()),
            game_versions: vec!["1.20.1".into()],
        },
        install_items: vec![item],
        dependencies: vec![],
        risks: vec![],
        warnings: vec![],
        blockers: vec![],
    };

    let plan_json = serde_json::to_string(&plan).unwrap();
    assert!(!plan_json.contains("download_url"));
}

#[test]
fn test_task_summary_strips_plan() {
    let task = Task {
        community_failure: None,
        batch_id: None,
        id: "modadd-123".into(),
        instance_id: "inst-1".into(),
        kind: TaskKind::CommunityPrepare,
        status: TaskStatus::Succeeded,
        phase: "plan_ready".into(),
        started_ms: 1000,
        finished_ms: Some(2000),
        current_file: None,
        total: 1,
        completed: 1,
        cancel_requested: false,
        error: None,
        log_id: "modadd-123".into(),
        plan_id: Some("plan-1".into()),
        plan: Some(Plan {
        squaremap_config: None,
            plan_id: "plan-1".into(),
            confirmation_token: "token".into(),
            expires_at_ms: 5000,
            include_dependencies: true,
            target_mod: TargetModView {
                provider: None,
                project_id: None,
                version_id: None,
                name: "Test".into(),
                file_name: "test.jar".into(),
                size_bytes: 100,
                sha512: None,
                loader: None,
                game_versions: vec![],
            },
            install_items: vec![],
            dependencies: vec![],
            risks: vec![],
            warnings: vec![],
            blockers: vec![],
        }),
        changed_files: Some(vec!["test.jar".into()]),
        refresh_error: None,
    };

    let summary = TaskSummary::from(&task);
    let serialized = serde_json::to_string(&summary).unwrap();
    assert!(!serialized.contains("confirmation_token"));
    assert!(serialized.contains("test.jar"));
    assert_eq!(summary.plan_id.as_deref(), Some("plan-1"));
}

#[test]
fn test_secure_random_token_generation() {
    let tok1 = secure_random_token();
    let tok2 = secure_random_token();
    assert_eq!(tok1.len(), 64);
    assert_eq!(tok2.len(), 64);
    assert_ne!(tok1, tok2);
    assert!(tok1.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn test_plan_dependencies_toggle_logic() {
    let mut plan = Plan {
        squaremap_config: None,
        plan_id: "plan-toggle".into(),
        confirmation_token: "tok-1".into(),
        expires_at_ms: 100000,
        include_dependencies: true,
        target_mod: TargetModView {
            provider: Some("modrinth".into()),
            project_id: Some("target".into()),
            version_id: Some("target-v".into()),
            name: "Target Mod".into(),
            file_name: "target.jar".into(),
            size_bytes: 500,
            sha512: None,
            loader: None,
            game_versions: vec![],
        },
        install_items: vec![
            InstallItemView {
                file_name: "target.jar".into(),
                size_bytes: 500,
                sha1: None,
                sha512: None,
                is_dependency: false,
                dependency_relation: None,
            },
            InstallItemView {
                file_name: "dep.jar".into(),
                size_bytes: 300,
                sha1: None,
                sha512: None,
                is_dependency: true,
                dependency_relation: Some("required".into()),
            },
        ],
        dependencies: vec![
            DependencyView {
                id: "dep-mod".into(),
                name: Some("Dep Mod".into()),
                icon_url: None,
                version_range: None,
                relation: "required".into(),
                required: true,
                state: "missing".into(),
                satisfied_by: None,
                file: Some("dep.jar".into()),
                reason: Some("缺失必需依赖".into()),
                will_install: true,
            },
            DependencyView {
                id: "optional-mod".into(),
                name: Some("Optional Mod".into()),
                icon_url: None,
                version_range: None,
                relation: "optional".into(),
                required: false,
                state: "missing".into(),
                satisfied_by: None,
                file: None,
                reason: Some("可选依赖".into()),
                will_install: false,
            },
        ],
        risks: vec![],
        warnings: vec![],
        blockers: vec![],
    };

    plan.include_dependencies = false;
    for dep in &mut plan.dependencies {
        if dep.required && dep.state == "missing" {
            dep.will_install = false;
        }
    }
    plan.install_items.retain(|i| !i.is_dependency);

    assert_eq!(plan.install_items.len(), 1);
    assert_eq!(plan.install_items[0].file_name, "target.jar");
    assert!(!plan.dependencies[0].will_install);
    assert!(!plan.dependencies[1].will_install);
}

#[test]
fn test_commit_journal_and_pending_commit_detection() {
    let temp_dir = tempfile::tempdir().unwrap();
    let instance_dir = temp_dir.path();

    // 1. Initially no pending commit
    assert_eq!(pending_commit(instance_dir).unwrap(), false);

    // 2. Write in-progress journal
    let journal = CommitJournal { includes_squaremap_config: false,
        task_id: "modinstall-1".into(),
        plan_id: "plan-1".into(),
        started_ms: 1000,
        finished_ms: None,
        in_progress: true,
        planned_files: vec!["mod-a.jar".into(), "mod-b.jar".into()],
        changed_files: vec!["mod-a.jar".into()],
        failed_files: vec![],
        refresh_error: None,
    };
    save_commit_journal(instance_dir, &journal).unwrap();

    // 3. Now pending_commit returns true (simulating crash during write)
    assert_eq!(pending_commit(instance_dir).unwrap(), true);

    // 4. Mark journal finished (clear it)
    clear_commit_journal(instance_dir).unwrap();
    assert_eq!(pending_commit(instance_dir).unwrap(), false);
}

#[test]
fn test_staging_dir_raii_unlinks_on_drop_when_uncommitted() {
    let temp_dir = tempfile::tempdir().unwrap();
    let instance_dir = temp_dir.path();

    let task_id = "testtask-raii-1";
    let staged_file_path;
    {
        let staging = StagingDir::create(instance_dir, task_id, 1024).unwrap();
        let mut file = staging.create_file("payload.jar").unwrap();
        use std::io::Write;
        file.write_all(b"STAGED_PAYLOAD_TEST").unwrap();
        file.sync_all().unwrap();

        staged_file_path = staging.file_path("payload.jar");
        assert!(staged_file_path.exists());
    } // StagingDir dropped without commit()

    // Verify uncommitted staged file was automatically unlinked on drop
    assert!(!staged_file_path.exists());
}

#[test]
fn test_quota_reservation_cas_and_rollback() {
    let res = QuotaReservation::try_reserve(100 * 1024 * 1024).unwrap();
    drop(res); // A reservation must never be deliberately leaked by a unit test.
    let res2 = QuotaReservation::try_reserve(100 * 1024 * 1024).unwrap();
    drop(res2);

    // 2. Reject reservation exceeding MAX_GLOBAL_STAGING_BYTES
    let huge = MAX_GLOBAL_STAGING_BYTES + 1;
    assert!(QuotaReservation::try_reserve(huge).is_err());
}

#[test]
fn test_cas_hardlink_breaking_with_take() {
    let temp_dir = tempfile::tempdir().unwrap();
    let instance_dir = temp_dir.path();

    let task_id = "testtask-cas-1";
    let staging = StagingDir::create(instance_dir, task_id, 1024 * 1024).unwrap();

    // Create an external file to simulate CAS artifact
    let external_file = temp_dir.path().join("external-cas.bin");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&external_file).unwrap();
        f.write_all(b"CAS_SHARED_BYTES_DATA").unwrap();
        f.sync_all().unwrap();
    }

    // Hardlink external file into staging dir as payload.jar
    let dest_path = staging.file_path("payload.jar");
    std::fs::hard_link(&external_file, &dest_path).unwrap();

    let before_meta = std::fs::symlink_metadata(&dest_path).unwrap();
    use std::os::unix::fs::MetadataExt;
    assert_eq!(before_meta.nlink(), 2);
    assert_eq!(before_meta.ino(), std::fs::symlink_metadata(&external_file).unwrap().ino());

    // Break hardlink
    staging.ensure_single_link_regular("payload.jar").unwrap();

    let after_meta = std::fs::symlink_metadata(&dest_path).unwrap();
    assert_eq!(after_meta.nlink(), 1);
    assert_ne!(after_meta.ino(), std::fs::symlink_metadata(&external_file).unwrap().ino());

    let content = std::fs::read(&dest_path).unwrap();
    assert_eq!(content, b"CAS_SHARED_BYTES_DATA");
}

#[test]
fn test_pending_commit_fail_closed_on_corrupt_journal() {
    let temp_dir = tempfile::tempdir().unwrap();
    let instance_dir = temp_dir.path();

    // Corrupt commit-journal.json with malformed bytes
    let storage_dir = StorageDir::open(instance_dir, true).unwrap().unwrap();
    let p = storage_dir.path().join("commit-journal.json");
    std::fs::write(&p, b"NOT_A_VALID_JSON_CORRUPT").unwrap();

    // Must be fail-closed!
    let res = pending_commit(instance_dir);
    assert!(res.is_err(), "Corrupted journal must return Err to prevent startup!");
}

#[test]
fn test_recovery_confirm_token_binding() {
    let tok1 = compute_recovery_confirm_token(
        b"{\"test\":1}",
        100,
        200,
        "2025-01-01T00:00:00Z",
        "inv-hash-1",
        Some("admin"),
        1700000000000,
    );
    let tok2 = compute_recovery_confirm_token(
        b"{\"test\":1}",
        100,
        200,
        "2025-01-01T00:00:00Z",
        "inv-hash-1",
        Some("admin"),
        1700000000000,
    );
    assert_eq!(tok1, tok2);

    // Tampered inventory hash produces different token
    let tok_tampered = compute_recovery_confirm_token(
        b"{\"test\":1}",
        100,
        200,
        "2025-01-01T00:00:00Z",
        "inv-hash-2",
        Some("admin"),
        1700000000000,
    );
    assert_ne!(tok1, tok_tampered);
}


#[test]
fn test_purge_abandoned_staging_spool() {
    let temp_dir = tempfile::tempdir().unwrap();
    let instance_dir = temp_dir.path();
    let root_fd = crate::instance::manager::open_directory_nofollow(instance_dir).unwrap();

    // A genuine previous-process spool has no live lease or /proc/self/fd path.
    let orphan = instance_dir.join(".mcs/mod-additions/staging/abandoned-task-1");
    std::fs::create_dir_all(&orphan).unwrap();
    let file_path = orphan.join("orphaned.jar");
    std::fs::write(&file_path, b"ORPHANED_SPOOL_PAYLOAD").unwrap();
    assert!(file_path.exists());
    // Startup purge cleans up abandoned staging
    let freed = super::staging::purge_abandoned_staging_with_root(&root_fd).unwrap();
    assert!(freed > 0);
    assert!(!file_path.exists());
}

#[test]
fn staging_commit_still_cleans_remaining_spool() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(".mcs/mod-additions/staging/committed-task");
    let mut staging = StagingDir::create(temp.path(), "committed-task", 1024).unwrap();
    std::fs::write(staging.file_path("leftover.jar"), b"remaining").unwrap();
    staging.commit();
    drop(staging);
    assert!(!path.exists());
}

#[test]
fn staging_failed_creation_rolls_back_reservation() {
    let temp = tempfile::tempdir().unwrap();
    // Existing task names are rejected, never reopened or removed underneath a lease.
    let live = StagingDir::create(temp.path(), "exclusive", 1024).unwrap();
    let root = crate::instance::manager::open_directory_nofollow(temp.path()).unwrap();
    for _ in 0..16 {
        assert!(StagingDir::create_with_root(&root, "exclusive", MAX_SINGLE_FILE_BYTES).is_err());
    }
    // Sixteen leaked reservations would exceed the global budget.
    let good = StagingDir::create_with_root(&root, "after-failures", MAX_SINGLE_FILE_BYTES).unwrap();
    assert!(live.path().is_dir());
    drop(good);
}

#[test]
fn purge_rejects_pending_journal_and_symlink_spool() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::instance::manager::open_directory_nofollow(temp.path()).unwrap();
    let orphan = temp.path().join(".mcs/mod-additions/staging/orphan");
    std::fs::create_dir_all(&orphan).unwrap();
    let payload = orphan.join("payload.jar");
    std::fs::write(&payload, b"keep").unwrap();
    let journal = CommitJournal { includes_squaremap_config: false,
        task_id: "pending".into(), plan_id: "plan".into(), started_ms: 0,
        finished_ms: None, in_progress: true, planned_files: vec![], changed_files: vec![],
        failed_files: vec![], refresh_error: None,
    };
    save_commit_journal(temp.path(), &journal).unwrap();
    assert!(super::staging::purge_abandoned_staging_with_root(&root).is_err());
    assert!(payload.exists());
    clear_commit_journal(temp.path()).unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("sentinel.jar"), b"untouched").unwrap();
    std::os::unix::fs::symlink(outside.path(), orphan.join("escape")).unwrap();
    assert!(super::staging::purge_abandoned_staging_with_root(&root).is_err());
    assert_eq!(std::fs::read(outside.path().join("sentinel.jar")).unwrap(), b"untouched");
}

#[test]
fn purge_never_removes_live_staging_lease() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::instance::manager::open_directory_nofollow(temp.path()).unwrap();
    let staging = StagingDir::create_with_root(&root, "live-lease", 1024).unwrap();
    std::fs::write(staging.file_path("payload.jar"), b"live").unwrap();
    assert!(super::staging::purge_abandoned_staging_with_root(&root).is_err());
    assert_eq!(std::fs::read(staging.file_path("payload.jar")).unwrap(), b"live");
}

pub(super) fn jar_fixture(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::{Cursor, Write};
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

pub(super) async fn application_fixture(loader: crate::modpack::ModLoaderType)
    -> (std::sync::Arc<crate::application::Application>, tempfile::TempDir) {
    application_fixture_with_launch(loader, Vec::new(), None).await
}

pub(super) async fn application_fixture_with_launch(loader: crate::modpack::ModLoaderType, jvm_args: Vec<String>, versions: Option<(&str, &str)>)
    -> (std::sync::Arc<crate::application::Application>, tempfile::TempDir) {
    use crate::application::{AppError, Application, ApplicationConfig, ApplicationStore, ProcessInspector, SqliteStore, StoredInstance};
    use crate::instance::{InstanceMetadata, InstanceState};
    use std::sync::Arc;
    struct Stopped;
    impl ProcessInspector for Stopped {
        fn ensure_stopped(&self, _: &std::path::Path) -> Result<(), AppError> { Ok(()) }
        fn identity(&self, _: u32) -> Option<String> { None }
    }
    let temp = match std::env::var_os("MCS_MOD_CACHE_FIXTURE_ROOT") {
        Some(path) => tempfile::tempdir_in(path).unwrap(),
        None => tempfile::tempdir().unwrap(),
    };
    let root = temp.path();
    let instances = root.join("instances");
    let instance_dir = instances.join("instance");
    let java_home = root.join("java");
    std::fs::create_dir_all(java_home.join("bin")).unwrap();
    std::fs::create_dir_all(&instance_dir).unwrap();
    let java = java_home.join("bin/java");
    std::fs::write(&java, b"fixture-not-executed").unwrap();
    std::fs::write(java_home.join("release"), "JAVA_VERSION=\"21.0.6\"\n").unwrap();
    let config = ApplicationConfig { database_path: root.join("state/db.sqlite"), instances_root: instances, java_roots: vec![java_home] };
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let neo = loader == crate::modpack::ModLoaderType::NeoForge;
    let (mc_version, loader_version) = versions.unwrap_or(if neo { ("1.21.1", "21.1.1") } else { ("1.20.1", "0.15.11") });
    store.insert_instance(StoredInstance {
        metadata: InstanceMetadata {
            id: "instance".into(), name: "instance".into(), mc_version: mc_version.into(),
            loader: Some(loader), loader_version: Some(loader_version.into()),
            instance_dir: instance_dir.clone(),
            launch_spec: crate::installer::types::LaunchSpec { working_dir: instance_dir, java_path: java, jvm_args, env: Default::default() },
            jvm_options: None, state: InstanceState::Stopped, pid: None, modpack_info: None, created_at: "fixture-incarnation".into(), updated_at: "fixture-incarnation".into(),
        }, last_error: None, recovery_required: false,
    }).await.unwrap();
    let app = Application::initialize_with_inspector(config, store, Arc::new(Stopped)).await.unwrap();
    (app, temp)
}

#[tokio::test]
async fn real_application_admission_accepts_supervisor_lock_and_disconnect_drains() {
    let (app, _temp) = application_fixture(crate::modpack::ModLoaderType::Fabric).await;
    let svc = app.mod_operations().additions.clone();
    let (task, admission) = svc.reserve_upload_slot("instance").await.unwrap();
    assert!(svc.busy("instance"));
    let path = app.get("instance").await.unwrap().metadata.instance_dir.join(".mcs/mod-additions/staging").join(task.id);
    assert!(path.is_dir());
    drop(admission);
    assert!(!svc.busy("instance"));
    assert!(!path.exists());
    svc.shutdown().await;
}

#[tokio::test]
async fn recovery_refuses_active_job_and_requires_audit_before_clearing_journal() {
    let (app, _temp) = application_fixture(crate::modpack::ModLoaderType::Fabric).await;
    let svc = app.mod_operations().additions.clone();
    let (_task, admission) = svc.reserve_upload_slot("instance").await.unwrap();
    let dir = app.get("instance").await.unwrap().metadata.instance_dir;
    let journal = CommitJournal { includes_squaremap_config: false, task_id: "interrupted".into(), plan_id: "old-plan".into(), started_ms: 1,
        finished_ms: None, in_progress: true, planned_files: vec![], changed_files: vec![], failed_files: vec![], refresh_error: None };
    save_commit_journal(&dir, &journal).unwrap();
    let status = svc.get_recovery_status("instance", Some("owner")).await.unwrap();
    let req = RecoveryConfirmRequest { action: "accept".into(),
        confirm_token: status.confirm_token.unwrap(), expires_at_ms: status.expires_at_ms.unwrap() };
    assert!(svc.confirm_recovery("instance", req.clone(), Some("owner".into())).await.is_err());
    assert!(pending_commit(&dir).unwrap());
    drop(admission);
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.join(".mcs/operations")).unwrap();
    assert!(svc.confirm_recovery("instance", req.clone(), Some("owner".into())).await.is_err());
    assert!(pending_commit(&dir).unwrap(), "failed audit must not clear intent");
    std::fs::remove_file(dir.join(".mcs/operations")).unwrap();
    let outcome = svc.confirm_recovery("instance", req, Some("owner".into())).await.unwrap();
    assert!(outcome.cleared_journal);
    assert!(!pending_commit(&dir).unwrap());
    let events = app.events("instance", 20).await.unwrap();
    assert!(events.iter().any(|e| e.kind == "mod_recovery_accept_intent"));
    assert!(events.iter().any(|e| e.kind == "mod_recovery_confirmed"));
    svc.shutdown().await;
}

#[test]
fn cached_inventory_requires_complete_current_hash_correspondence() {
    use crate::mod_scanner::{CachedFile, ModHashes};
    let hash = "a".repeat(128);
    let physical = std::collections::HashMap::from([("present.jar".to_string(), hash.clone())]);
    assert!(super::community::check_cached_inventory(&[], &physical).is_err());
    let record = CachedFile {
        file: "present.jar".into(), enabled_name: "present.jar".into(), enabled: true, platform: false,
        size: 1, mtime_ns: 0, ctime_ns: None, inode: None,
        hashes: ModHashes { sha1: "b".repeat(40), sha512: hash, ..Default::default() },
        metadata: Default::default(), provided: vec![], enrichment: Default::default(), is_bridge: false,
        missing_ms: None, first_seen_ms: 0, last_seen_ms: 0, parser_version: crate::mod_scanner::PARSER_VERSION, last_generation: 1,
    };
    assert!(super::community::check_cached_inventory(&[record.clone()], &physical).is_ok());
    assert!(super::community::check_cached_inventory(&[record.clone(), record.clone()], &physical).is_err());
    let mut stale = record.clone(); stale.hashes.sha512 = "c".repeat(128);
    assert!(super::community::check_cached_inventory(&[stale], &physical).is_err());
    let mut stale = record; stale.parser_version -= 1;
    assert!(super::community::check_cached_inventory(&[stale], &physical).is_err());
}
