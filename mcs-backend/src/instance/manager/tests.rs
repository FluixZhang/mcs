use super::*;

#[test]
fn process_logs_and_retention_leave_minecraft_logs_untouched() {
    let game = tempfile::tempdir().unwrap();
    let minecraft = game.path().join("logs");
    std::fs::create_dir_all(minecraft.join("runs")).unwrap();
    for name in ["latest.log", "2026-01-01-1.log.gz", "runs/1.log"] {
        std::fs::write(minecraft.join(name), b"Minecraft or unmigrated history").unwrap();
    }
    let mut log = open_process_log(game.path()).unwrap();
    log.append(b"managed output\n").unwrap();
    let path = game.path().join(".mcs/runs").join(log.file_name());
    assert_eq!(std::fs::read(&path).unwrap(), b"managed output\n");
    assert_eq!(scan_run_logs(game.path(), None).len(), 1);
    prune_run_logs(game.path(), 0);
    assert!(!path.exists());
    for name in ["latest.log", "2026-01-01-1.log.gz", "runs/1.log"] {
        assert_eq!(std::fs::read(minecraft.join(name)).unwrap(), b"Minecraft or unmigrated history");
    }
}
#[test]
fn process_log_rejects_symlinked_log_tree_without_mutating_targets() {
    use std::os::unix::fs::{symlink, MetadataExt};
    let game = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();

    // `.mcs` is a symlink: never follow it.
    symlink(outside.path(), game.path().join(".mcs")).unwrap();
    assert!(open_process_log(game.path()).is_err());
    assert!(!outside.path().join("runs").exists());

    // `.mcs/runs` is a symlink: never follow it either.
    std::fs::remove_file(game.path().join(".mcs")).unwrap();
    std::fs::create_dir(game.path().join(".mcs")).unwrap();
    symlink(outside.path(), game.path().join(".mcs/runs")).unwrap();
    assert!(open_process_log(game.path()).is_err());
    assert!(!outside.path().join("runs").exists());

    // A clean tree yields a fresh, single-link regular file.
    std::fs::remove_file(game.path().join(".mcs/runs")).unwrap();
    let log = open_process_log(game.path()).unwrap();
    assert!(valid_run_log_id(log.log_id()));
    let path = game.path().join(".mcs/runs").join(format!("{}.log", log.log_id()));
    let meta = std::fs::symlink_metadata(&path).unwrap();
    assert!(meta.is_file() && !meta.file_type().is_symlink());
    assert_eq!(meta.nlink(), 1);
}

#[test]
fn process_log_rotation_stays_on_pinned_dirfd_after_directory_replacement() {
    use std::os::unix::fs::symlink;
    let game = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("run.log");
    std::fs::write(&target, b"untouched").unwrap();
    let mut log = open_process_log(game.path()).unwrap();
    let id = log.log_id().to_string();
    log.append(&vec![b'x'; PROCESS_LOG_LIMIT as usize]).unwrap();
    std::fs::rename(game.path().join(".mcs"), game.path().join("pinned")).unwrap();
    symlink(outside.path(), game.path().join(".mcs")).unwrap();
    log.append(b"rotate safely").unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
    assert_eq!(std::fs::read(game.path().join("pinned/runs").join(format!("{id}.log"))).unwrap(), b"rotate safely");
    // Creating a hard link after opening is also detected before subsequent writes.
    std::fs::hard_link(game.path().join("pinned/runs").join(format!("{id}.log")), outside.path().join("linked")).unwrap();
    assert!(log.append(b"must not write").is_err());
    assert_eq!(std::fs::read(outside.path().join("linked")).unwrap(), b"rotate safely");
}

#[tokio::test]
async fn restore_rejects_active_metadata_and_duplicate_identity_or_directory() {
    let (manager, _root) = instance("exit 0").await;
    let original = manager.get_instance("test").await.unwrap();
    for state in [InstanceState::Running, InstanceState::Starting, InstanceState::Stopping] {
        let mut meta = original.clone();
        meta.id = "restored".into(); meta.state = state;
        assert!(manager.restore_instance(meta).await.is_err());
    }
    let mut meta = original.clone(); meta.pid = Some(123);
    assert!(manager.restore_instance(meta).await.is_err());
    let mut meta = original.clone(); meta.name = "replacement".into();
    assert!(manager.restore_instance(meta).await.is_err());
    let mut meta = original.clone(); meta.id = "alias".into();
    meta.instance_dir = meta.instance_dir.join(".");
    assert!(manager.restore_instance(meta).await.is_err());
    assert_eq!(manager.get_instance("test").await.unwrap(), original);
    let restored = ModpackInstanceManager::new();
    let mut meta = original.clone(); meta.state = InstanceState::Crashed;
    restored.restore_instance(meta).await.unwrap();
    assert!(restored.processes.read().await.is_empty());
    assert!(restored.last_exit("test").await.is_none());
}

#[tokio::test]
async fn installed_registration_never_overwrites_existing_id_or_directory() {
    let (manager, _root) = instance("exit 0").await;
    let original = manager.get_instance("test").await.unwrap();
    let mut result = InstallResult {
        instance_id: original.id.clone(), launch_spec: original.launch_spec.clone(), warnings: vec![],
        receipt: crate::installer::types::InstallReceipt {
            instance_id: original.id.clone(), mc_version: "other".into(), loader: None,
            loader_version: Some("overwrite".into()), server_jar_path: "server.jar".into(),
            installed_at: "now".into(), modpack_origin: None,
        },
    };
    assert!(manager.register_installed(&result, Some("overwrite"), original.instance_dir.join("different")).await.is_err());
    result.instance_id = "different".into();
    assert!(manager.register_installed(&result, None, original.instance_dir.clone()).await.is_err());
    assert_eq!(manager.get_instance("test").await.unwrap(), original);
    assert!(manager.installed_loader_versions.read().await.is_empty());
}

#[tokio::test]
async fn exit_details_and_diagnostics_survive_and_restart_clears_exit() {
    let (manager, root) = instance("echo diagnostic; echo failure >&2; exit 23").await;
    let pid = manager.start_instance("test").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while manager.last_exit("test").await.is_none() { tokio::task::yield_now().await; }
    }).await.unwrap();
    let exit = manager.last_exit("test").await.unwrap();
    assert_eq!(exit.pid, pid); assert_eq!(exit.exit_code, Some(23));
    assert!(exit.error.is_some());
    let log = std::fs::read_to_string(
        root.path().join(".mcs/runs").join(format!("{}.log", manager.list_run_logs("test").await.unwrap()[0].id)),
    ).unwrap();
    assert!(log.contains("diagnostic") && log.contains("failure"));
    assert!(log.contains("[MCS/ERROR]") && log.contains("退出码 23"));
    assert!(exit.error.as_deref().unwrap().contains("退出码 23"));
    manager.acknowledge_crash("test").await.unwrap();
    manager.instances.write().await.get_mut("test").unwrap().launch_spec.jvm_args =
        vec!["-c".into(), "read line; exit 0".into()];
    let pid = manager.start_instance("test").await.unwrap();
    assert_eq!(manager.runtime_snapshot("test").await.unwrap(), RuntimeSnapshot { pid: Some(pid), last_exit: None });
    manager.stop_instance("test").await.unwrap();
    assert_eq!(manager.last_exit("test").await.unwrap().exit_code, Some(0));
}

#[tokio::test]
async fn shutdown_sends_console_stop_to_all_owned_children_and_rejects_restart() {
    let (manager, root) = instance("read line; echo \"$line\" > saved; exit 0").await;
    let second = tempfile::tempdir().unwrap();
    let mut meta = manager.get_instance("test").await.unwrap();
    meta.id = "second".into(); meta.instance_dir = second.path().into();
    meta.launch_spec.working_dir = second.path().into();
    manager.restore_instance(meta).await.unwrap();
    manager.start_instance("test").await.unwrap();
    manager.start_instance("second").await.unwrap();
    manager.shutdown_all().await.unwrap();
    for directory in [root.path(), second.path()] {
        assert_eq!(std::fs::read_to_string(directory.join("saved")).unwrap(), "stop\n");
    }
    assert!(manager.processes.read().await.is_empty());
    assert!(manager.start_instance("test").await.is_err());
    manager.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn process_log_rotation_is_bounded() {
    let (manager, root) = instance("head -c 9000000 /dev/zero; exit 0").await;
    manager.start_instance("test").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while manager.last_exit("test").await.is_none() { tokio::task::yield_now().await; }
    }).await.unwrap();
    let logs = manager.list_run_logs("test").await.unwrap();
    assert_eq!(logs.len(), 1);
    let id = logs[0].id.clone();
    let runs = root.path().join(".mcs/runs");
    for name in [format!("{id}.log"), format!("{id}.log.1")] {
        let size = std::fs::metadata(runs.join(name)).unwrap().len();
        assert!(size > 0 && size <= PROCESS_LOG_LIMIT);
    }
    assert_eq!(std::fs::read_dir(&runs).unwrap().count(), 2);
}

#[tokio::test]
async fn two_runs_produce_distinct_log_files_and_track_the_current_one() {
    let (manager, root) = instance("read line; echo \"$line\"; exit 0").await;
    manager.start_instance("test").await.unwrap();
    let first = manager.current_run_log("test").await.expect("current run during first run");
    assert!(first.current);
    manager.stop_instance("test").await.unwrap();
    // After the child exits there is no current run, but the log remains.
    assert!(manager.current_run_log("test").await.is_none());

    manager.start_instance("test").await.unwrap();
    let second = manager.current_run_log("test").await.expect("current run during second run");
    assert!(second.current);
    manager.stop_instance("test").await.unwrap();

    assert_ne!(first.id, second.id, "each run gets its own log id");
    let logs = manager.list_run_logs("test").await.unwrap();
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0].id, second.id, "newest first");
    assert_eq!(logs[1].id, first.id);
    assert!(!logs[0].current && !logs[1].current, "no current run after stop");
    for log in &logs {
        assert!(valid_run_log_id(&log.id));
        assert!(root.path().join(".mcs/runs").join(format!("{}.log", log.id)).is_file());
    }
}

#[tokio::test]
async fn retention_prunes_to_the_newest_run_logs_and_skips_non_files() {
    let (manager, root) = instance("exit 0").await;
    let runs = root.path().join(".mcs/runs");
    std::fs::create_dir_all(&runs).unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret"), b"secret").unwrap();
    // 55 synthetic run logs plus two decoys that must never be touched.
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64 - 10_000;
    for n in 0..55u64 {
        std::fs::write(runs.join(format!("{}.log", base + n)), b"x\n").unwrap();
    }
    std::fs::create_dir(runs.join("9999999999999.log")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret"), runs.join("8888888888888.log")).unwrap();

    manager.start_instance("test").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while manager.last_exit("test").await.is_none() { tokio::task::yield_now().await; }
    }).await.unwrap();

    let logs = manager.list_run_logs("test").await.unwrap();
    assert_eq!(logs.len(), RUN_LOG_RETENTION, "retention keeps exactly the newest 50");
    let kept: std::collections::HashSet<u64> = logs.iter().map(|log| log.started_at_ms).collect();
    for n in 0..6u64 { assert!(!kept.contains(&(base + n)), "oldest run log {n} must be pruned"); }
    for n in 6..55u64 { assert!(kept.contains(&(base + n)), "newer run log {n} must be retained"); }
    assert!(runs.join("9999999999999.log").is_dir(), "directories are never pruned");
    assert!(std::fs::symlink_metadata(runs.join("8888888888888.log")).unwrap().file_type().is_symlink(), "symlinks are never pruned");
    assert_eq!(std::fs::read(outside.path().join("secret")).unwrap(), b"secret");
    assert!(matches!(manager.list_run_logs("ghost").await, Err(InstanceError::NotFound(_))));
}

#[tokio::test]
async fn launch_strips_legacy_ipc_secret_without_issuing_token() {
    let (manager, game) = instance("if [ \"${MCS_BRIDGE_SECRET+x}\" = x ]; then printf present > env-state; else printf absent > env-state; fi; exec sleep 60").await;
    manager.instances.write().await.get_mut("test").unwrap().launch_spec.env
        .insert("MCS_BRIDGE_SECRET".into(), "legacy-test-value".into());
    manager.start_instance("test").await.unwrap();
    let state_file = game.path().join("env-state");
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !std::fs::read_to_string(&state_file).is_ok_and(|value| !value.is_empty()) {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    assert_eq!(std::fs::read_to_string(state_file).unwrap(), "absent");
    manager.stop_instance("test").await.unwrap();
}


#[test]
fn signal_and_requested_stop_messages_do_not_invent_an_oom_cause() {
    use std::os::unix::process::ExitStatusExt;
    let status = Ok(std::process::ExitStatus::from_raw(9));
    let crash = process_exit_description(&status, false);
    assert!(crash.contains("终止信号 9"));
    assert!(crash.contains("不能判定是否内存不足"));
    let stopped = process_exit_description(&status, true);
    assert!(stopped.contains("按停止请求"));
    assert!(!stopped.contains("异常退出"));
}

async fn installed_timeout_bridge() -> (ModpackInstanceManager, tempfile::TempDir, tempfile::TempDir) {
    use std::io::Write;
    use sha2::{Digest, Sha256};
    let (mut manager, game) = bridge_candidate(17).await;
    let service = tempfile::tempdir().unwrap();
    manager.bridge_runtime_root = service.path().join("runtime");
    manager.bridge_config.request_timeout = std::time::Duration::from_millis(100);
    let java = game.path().join("java");
    std::fs::write(&java, "#!/bin/sh\nfor arg in \"$@\"; do if [ \"$arg\" = '-version' ]; then echo 'openjdk version \"17.0.1\"' >&2; exit 0; fi; done\ntrap 'exit 0' TERM\nwhile :; do :; done\n").unwrap();
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    archive.start_file("META-INF/mods.toml", zip::write::SimpleFileOptions::default()).unwrap();
    archive.write_all(b"[[mods]]\nmodId = 'mcs_bridge'\nversion = '0.1.0'\n").unwrap();
    let bytes = archive.finish().unwrap().into_inner();
    let jar = service.path().join("bridge.jar");
    std::fs::write(&jar, &bytes).unwrap();
    let manifest = crate::bridge::artifact::BridgeArtifactManifest {
        schema: 1, artifact_id: "test".into(), bridge_version: "0.1.0".into(), protocol: 1,
        loader: "neoforge".into(), mc_versions: vec!["1.20.4".into()], loader_versions: vec!["20.4.237".into()],
        java_major: 17, sha256: format!("{:x}", Sha256::digest(&bytes)), size: bytes.len() as u64, file: "bridge.jar".into(),
    };
    let manifest_path = service.path().join("manifest.json");
    std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let artifacts = Arc::new(BridgeArtifactManager::new(crate::bridge::artifact::BridgeArtifactConfig::new(service.path().join("cas"))).unwrap());
    artifacts.import(&manifest_path, &jar).unwrap();
    manager.install_bridge("test", artifacts, "test", target()).await.unwrap();
    (manager, game, service)
}

#[tokio::test]
async fn bridge_without_readiness_never_terminates_live_child() {
    for complete_handshake in [false, true] {
        let (manager, _game, _service) = installed_timeout_bridge().await;
        manager.start_instance("test").await.unwrap();
        let runtime = manager.bridge_runtimes.read().await.get("test").unwrap().clone();
        let socket = runtime.session().socket_path.clone();
        assert!(runtime.session().env_vars().iter().all(|(key, _)| key != "MCS_BRIDGE_SECRET"));
        let mut held_connection = None;
        if complete_handshake {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
            let credentials = runtime.session();
            let hello = serde_json::json!({"type":"hello", "protocol":1,
                "run_id":credentials.run_id,
                "mc_version":"1.20.4", "loader":"neoforge", "loader_version":"20.4.237",
                "bridge_version":"0.1.0", "capabilities":["telemetry","command","complete"]});
            let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
            let mut stream = tokio::io::BufReader::new(stream);
            stream.get_mut().write_all(format!("{hello}\n").as_bytes()).await.unwrap();
            let mut ack = String::new();
            stream.read_line(&mut ack).await.unwrap();
            assert!(ack.contains("hello_ack"));
            held_connection = Some(stream);
        }
        // No startup deadline: neither absent handshake nor an established
        // connection without telemetry may kill a live game process.
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(3600)).await;
        tokio::task::yield_now().await;
        tokio::time::resume();
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        let inst = manager.get_instance("test").await.unwrap();
        assert_eq!(inst.state, InstanceState::Running);
        assert!(inst.pid.is_some());
        assert!(manager.last_exit("test").await.is_none());
        manager.stop_instance("test").await.unwrap();
        drop(held_connection);
        assert_eq!(manager.get_instance("test").await.unwrap().pid, None);
        assert!(manager.processes.read().await.is_empty());
        assert!(manager.bridge_runtimes.read().await.is_empty());
        assert!(manager.stdin_handles.read().await.is_empty());
        assert!(!socket.exists());
        assert!(!socket.parent().unwrap().exists());
    }
}

#[tokio::test]
async fn generic_mod_mutations_reject_managed_bridge_filename() {
    let (manager, _root) = instance("exit 0").await;
    for name in [
        "mcs-bridge-companion.jar",
        "mcs-bridge-companion.jar.disabled",
        "mcs-bridge-neoforge.jar",
        "mcs-bridge-neoforge.jar.disabled"
    ] {
        assert!(manager.toggle_instance_mod("test", name, false).await.unwrap_err().to_string().contains("managed bridge"));
        assert!(manager.delete_instance_mod("test", name).await.unwrap_err().to_string().contains("managed bridge"));
        assert!(manager.install_instance_mod("test", name, b"invalid", true).await.unwrap_err().to_string().contains("managed bridge"));
    }
}

include!("../bridge_target_tests.rs");

fn target() -> BridgeCompatibility {
    BridgeCompatibility { mc_version: "1.20.4".into(), loader: crate::modpack::ModLoaderType::NeoForge,
        loader_version: "20.4.237".into(), java_major: 17, protocol: 1 }
}

async fn bridge_candidate(java_major: u32) -> (ModpackInstanceManager, tempfile::TempDir) {
    use std::os::unix::fs::PermissionsExt;
    let (manager, root) = instance("exit 0").await;
    let java = root.path().join("java");
    std::fs::write(&java, format!("#!/bin/sh\necho 'openjdk version \"{java_major}.0.1\"' >&2\n")).unwrap();
    std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o700)).unwrap();
    let args = root.path().join("libraries/net/neoforged/neoforge/20.4.237/unix_args.txt");
    std::fs::create_dir_all(args.parent().unwrap()).unwrap();
    std::fs::write(&args, "").unwrap();
    {
        let mut lock = manager.instances.write().await;
        let inst = lock.get_mut("test").unwrap();
        inst.loader = Some(crate::modpack::ModLoaderType::NeoForge);
        inst.launch_spec.java_path = java;
        inst.launch_spec.jvm_args = vec!["@libraries/net/neoforged/neoforge/20.4.237/unix_args.txt".into()];
    }
    (manager, root)
}

#[tokio::test]
async fn bridge_target_checks_probed_java_and_installed_loader() {
    let (manager, _root) = bridge_candidate(17).await;
    let inst = manager.get_instance("test").await.unwrap();
    manager.validate_bridge_target(&inst, &target()).await.unwrap();
    let mut false_target = target();
    false_target.loader_version = "20.4.238".into();
    assert!(manager.validate_bridge_target(&inst, &false_target).await.is_err());
    false_target = target();
    false_target.java_major = 21;
    assert!(manager.validate_bridge_target(&inst, &false_target).await.is_err());
    manager.installed_loader_versions.write().await.insert("test".into(), "20.4.999".into());
    assert!(manager.validate_bridge_target(&inst, &target()).await.is_err());
    let (manager, _root) = bridge_candidate(21).await;
    let inst = manager.get_instance("test").await.unwrap();
    assert!(manager.validate_bridge_target(&inst, &target()).await.is_err());
}

#[tokio::test]
async fn bridge_target_rejects_symlink_loader_args_and_unknown_version() {
    let (manager, root) = bridge_candidate(17).await;
    let mut inst = manager.get_instance("test").await.unwrap();
    let args = root.path().join("libraries/net/neoforged/neoforge/20.4.237/unix_args.txt");
    std::fs::remove_file(&args).unwrap();
    std::os::unix::fs::symlink("/dev/null", &args).unwrap();
    assert!(manager.validate_bridge_target(&inst, &target()).await.is_err());
    inst.launch_spec.jvm_args.clear();
    assert!(manager.validate_bridge_target(&inst, &target()).await.is_err());
}

#[tokio::test]
async fn resolve_bridge_target_prefers_receipt_then_metadata_and_rejects_disagreement() {
    let (manager, _root) = bridge_candidate(17).await;
    // Launch args are the last-resort source.
    let resolved = manager.resolve_bridge_target("test").await.unwrap();
    assert_eq!(resolved.loader_version, "20.4.237");
    assert_eq!(resolved.mc_version, "1.20.4");
    assert_eq!(resolved.loader, crate::modpack::ModLoaderType::NeoForge);
    assert_eq!(resolved.java_major, 17);
    assert_eq!(resolved.protocol, 1);

    // Receipt (installed_loader_versions) is preferred when present.
    manager.instances.write().await.get_mut("test").unwrap().launch_spec.jvm_args.clear();
    manager.installed_loader_versions.write().await.insert("test".into(), "20.4.237".into());
    assert_eq!(manager.resolve_bridge_target("test").await.unwrap().loader_version, "20.4.237");

    // Falls back to the persisted metadata when the receipt is absent.
    manager.installed_loader_versions.write().await.remove("test");
    manager.instances.write().await.get_mut("test").unwrap().loader_version = Some("20.4.237".into());
    assert_eq!(manager.resolve_bridge_target("test").await.unwrap().loader_version, "20.4.237");

    // Any disagreement between the sources fails closed.
    manager.installed_loader_versions.write().await.insert("test".into(), "20.4.999".into());
    assert!(manager.resolve_bridge_target("test").await.is_err());

    // A missing instance is NotFound.
    assert!(matches!(manager.resolve_bridge_target("ghost").await, Err(InstanceError::NotFound(_))));
}

#[tokio::test]
async fn validate_bridge_target_rejects_drifted_metadata_version() {
    let (manager, _root) = bridge_candidate(17).await;
    let mut inst = manager.get_instance("test").await.unwrap();
    // The persisted metadata alone can reject a drifted record.
    inst.loader_version = Some("20.4.238".into());
    assert!(manager.validate_bridge_target(&inst, &target()).await.is_err());
    // Agreeing metadata is accepted.
    inst.loader_version = Some("20.4.237".into());
    manager.validate_bridge_target(&inst, &target()).await.unwrap();
}

#[test]
fn runtime_root_is_private_configurable_and_rejects_symlink_parents() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("runtime");
    let config = BridgeConfig {
        runtime_root: root.clone(),
        ..Default::default()
    };
    let manager = ModpackInstanceManager::new_with_bridge_config(config);
    assert_eq!(manager.bridge_runtime_root, root);
    ensure_private_runtime_root(&root).unwrap();
    assert_eq!(std::fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
    let linked = temp.path().join("linked");
    std::os::unix::fs::symlink(&root, &linked).unwrap();
    assert!(ensure_private_runtime_root(&linked.join("child")).is_err());
    assert!(!root.join("child").exists());
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(ensure_private_runtime_root(&root).is_err());
    assert!(ensure_private_runtime_root(std::path::Path::new("relative/runtime")).is_err());
}

async fn instance(script: &str) -> (ModpackInstanceManager, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    let manager = ModpackInstanceManager::new_with_bridge_runtime_root(
        BridgeConfig::default(), root.path().join("private-runtime"),
    );
    manager.instances.write().await.insert("test".into(), InstanceMetadata {
        id: "test".into(), name: "test".into(), mc_version: "1.20.4".into(), loader: None,
        loader_version: None,
        instance_dir: root.path().to_owned(),
        launch_spec: crate::installer::types::LaunchSpec {
            java_path: "/bin/sh".into(), working_dir: root.path().to_owned(),
            jvm_args: vec!["-c".into(), script.into()], env: HashMap::new(),
        },
        jvm_options: None, state: InstanceState::Stopped, pid: None,
        modpack_info: None, created_at: String::new(), updated_at: String::new(),
    });
    (manager, root)
}

#[tokio::test]
async fn lifecycle_actions_world_backup_restore_reset_refuse_each_other_before_io() {
    let (manager, _root) = instance("true").await;
    // Suspend each real world entrypoint between lease acquisition and I/O.
    let _barrier = manager.instances.write().await;
    for mut work in [
        Box::pin(async { let _ = manager.create_instance_backup("test", None).await; }) as std::pin::Pin<Box<dyn std::future::Future<Output=()>>>,
        Box::pin(async { let _ = manager.restore_instance_backup("test", "old").await; }),
        Box::pin(async { let _ = manager.reset_instance_dimension("test", "DIM1").await; }),
    ] {
        assert!(futures_util::poll!(&mut work).is_pending());
        assert!(matches!(manager.start_instance("test").await, Err(InstanceError::LifecycleBusy)));
        assert!(matches!(manager.stop_instance("test").await, Err(InstanceError::LifecycleBusy)));
        assert!(matches!(manager.create_instance_backup("test", None).await, Err(InstanceError::LifecycleBusy)));
        assert!(matches!(manager.restore_instance_backup("test", "old").await, Err(InstanceError::LifecycleBusy)));
        assert!(matches!(manager.reset_instance_dimension("test", "DIM1").await, Err(InstanceError::LifecycleBusy)));
    }
}

#[tokio::test]
async fn properties_gate_blocks_direct_and_vanilla_spawns_before_creating_a_run() {
    let (manager, root) = instance("printf spawned > spawned; exec sleep 60").await;
    for content in ["level-name=DO_NOT_LEAK", "level\\u002dname=DO_NOT_LEAK", "level-name=world ", "server-port=DO_NOT_LEAK", "online-mode=trueevil", "view-distance=0", "difficulty=DO_NOT_LEAK"] {
        std::fs::write(root.path().join("server.properties"), content).unwrap();
        for vanilla in [false, true] {
            let result = if vanilla { manager.start_vanilla("test").await } else { manager.start_instance("test").await };
            let error = result.unwrap_err().to_string();
            assert!(!error.contains("DO_NOT_LEAK"));
            assert_eq!(manager.get_instance("test").await.unwrap().state, InstanceState::Stopped);
            assert!(manager.processes.read().await.is_empty());
            assert!(manager.current_run_logs.read().await.is_empty());
            assert!(!root.path().join("spawned").exists());
        }
    }
    let report = manager.run_preflight("test").await.unwrap();
    assert!(report.checks.iter().any(|check| check.name == "properties_validation" && check.status == crate::instance::PreflightStatus::Failed));
    // Missing configuration defaults to world; these are isolated shell fixtures, not game launches.
    std::fs::remove_file(root.path().join("server.properties")).unwrap();
    manager.start_vanilla("test").await.unwrap();
    manager.stop_instance("test").await.unwrap();
    std::fs::write(root.path().join("server.properties"), "level-name=world\nmod.custom=anything\n").unwrap();
    manager.start_instance("test").await.unwrap();
    manager.stop_instance("test").await.unwrap();
}

#[tokio::test]
async fn properties_gate_rejects_links_special_files_and_oversize_without_spawning() {
    let (manager, root) = instance("exec sleep 60").await;
    let props = root.path().join("server.properties");
    let target = root.path().join("target");
    std::fs::write(&target, "level-name=world").unwrap();
    std::os::unix::fs::symlink(&target, &props).unwrap();
    assert!(manager.start_instance("test").await.is_err());
    std::fs::remove_file(&props).unwrap();
    std::fs::hard_link(&target, &props).unwrap();
    assert!(manager.start_instance("test").await.is_err());
    std::fs::remove_file(&props).unwrap();
    std::fs::create_dir(&props).unwrap();
    assert!(manager.start_instance("test").await.is_err());
    std::fs::remove_dir(&props).unwrap();
    std::fs::File::create(&props).unwrap().set_len(crate::properties_validation::MAX_BYTES as u64 + 1).unwrap();
    assert!(manager.start_instance("test").await.is_err());
    assert!(manager.processes.read().await.is_empty());
}

#[tokio::test]
async fn stop_reaps_and_removes_handles_before_returning() {
    let (manager, _root) = instance("exec sleep 60").await;
    manager.start_instance("test").await.unwrap();
    assert_eq!(manager.get_instance("test").await.unwrap().state, InstanceState::Running);
    manager.stop_instance("test").await.unwrap();
    let inst = manager.get_instance("test").await.unwrap();
    assert_eq!(inst.state, InstanceState::Stopped);
    assert_eq!(inst.pid, None);
    assert!(manager.processes.read().await.is_empty());
    assert!(manager.stdin_handles.read().await.is_empty());
    manager.start_instance("test").await.unwrap();
    manager.stop_instance("test").await.unwrap();
}

#[tokio::test]
async fn natural_crash_is_reaped_and_start_requires_stopped() {
    let (manager, _root) = instance("exit 3").await;
    manager.start_instance("test").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if manager.get_instance("test").await.unwrap().state == InstanceState::Crashed { break; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    assert!(matches!(manager.start_instance("test").await, Err(InstanceError::NotStopped(_, InstanceState::Crashed))));
    assert!(manager.stdin_handles.read().await.is_empty());
    let acknowledged = manager.acknowledge_crash("test").await.unwrap();
    assert_eq!(acknowledged.state, InstanceState::Stopped);
    // Operators can now disable a bad ordinary mod before restarting.
    let mods = acknowledged.instance_dir.join("mods");
    std::fs::create_dir_all(&mods).unwrap();
    std::fs::write(mods.join("bad-mod.jar"), b"fixture").unwrap();
    manager.toggle_instance_mod("test", "bad-mod.jar", false).await.unwrap();
    assert!(!mods.join("bad-mod.jar").exists());
    manager.start_instance("test").await.unwrap();
    // The unchanged fixture crashes again; wait for ownership cleanup, not a fake stop.
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while manager.get_instance("test").await.unwrap().state != InstanceState::Crashed {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
}

#[tokio::test]
async fn crash_acknowledgement_rejects_live_or_unreaped_instances() {
    let (manager, _root) = instance("exec sleep 60").await;
    assert!(manager.acknowledge_crash("test").await.is_err());
    manager.start_instance("test").await.unwrap();
    assert!(manager.acknowledge_crash("test").await.is_err());
    manager.stop_instance("test").await.unwrap();
    manager.set_instance_state_for_test("test", InstanceState::Crashed, Some(123)).await;
    assert!(manager.acknowledge_crash("test").await.is_err());
    manager.set_instance_state_for_test("test", InstanceState::Crashed, None).await;
    let (stop, _receiver) = mpsc::channel(1);
    let (_done_tx, done) = watch::channel(false);
    manager.processes.write().await.insert("test".into(), ProcessRun { stop, done });
    assert!(manager.acknowledge_crash("test").await.is_err());
    assert_eq!(manager.get_instance("test").await.unwrap().state, InstanceState::Crashed);
    manager.processes.write().await.remove("test");
    manager.acknowledge_crash("test").await.unwrap();
    assert_eq!(manager.get_instance("test").await.unwrap().state, InstanceState::Stopped);
}

#[tokio::test]
async fn remove_instance_rejects_live_children_and_clears_reaped_state() {
    let (manager, _root) = instance("exec sleep 60").await;
    assert!(matches!(
        manager.remove_instance("ghost").await,
        Err(InstanceError::NotFound(_))
    ));
    // A live child (and its bridge ownership) blocks removal.
    manager.start_instance("test").await.unwrap();
    assert!(manager.remove_instance("test").await.is_err());
    manager.stop_instance("test").await.unwrap();
    // A crashed, fully reaped instance is removable without recovery.
    manager
        .set_instance_state_for_test("test", InstanceState::Crashed, None)
        .await;
    manager
        .current_run_logs
        .write()
        .await
        .insert("test".into(), "retained".into());
    manager.remove_instance("test").await.unwrap();
    assert!(manager.get_instance("test").await.is_none());
    assert!(manager.current_run_logs.read().await.get("test").is_none());
    assert!(manager.snapshots.read().await.get("test").is_none());
    // Removal is not idempotent-by-fabrication: a second call is NotFound.
    assert!(matches!(
        manager.remove_instance("test").await,
        Err(InstanceError::NotFound(_))
    ));
}

#[tokio::test]
async fn all_transitional_states_reject_start_without_spawn() {
    let (manager, _root) = instance("exec sleep 60").await;
    for state in [InstanceState::Starting, InstanceState::Stopping, InstanceState::Running, InstanceState::Crashed] {
        manager.set_instance_state_for_test("test", state, None).await;
        assert!(matches!(manager.start_instance("test").await, Err(InstanceError::NotStopped(_, _))));
    }
    assert!(manager.processes.read().await.is_empty());
}

#[tokio::test]
async fn spawn_failure_leaves_stopped_without_handles() {
    let (manager, root) = instance("exec sleep 60").await;
    let invalid = root.path().join("invalid-java");
    std::fs::write(&invalid, "not executable").unwrap();
    manager.instances.write().await.get_mut("test").unwrap().launch_spec.java_path = invalid;
    assert!(manager.start_instance("test").await.is_err());
    assert_eq!(manager.get_instance("test").await.unwrap().state, InstanceState::Stopped);
    assert!(manager.processes.read().await.is_empty());
    assert!(manager.stdin_handles.read().await.is_empty());
}

#[tokio::test]
async fn console_command_to_a_missing_stdin_reports_not_running() {
    let (manager, _root) = instance("exec sleep 60").await;
    // A Running instance with no bound stdin cannot accept a command.
    manager.set_instance_state_for_test("test", InstanceState::Running, None).await;
    let error = manager.send_command("test", "list").await.unwrap_err();
    assert!(
        matches!(error, InstanceError::LaunchFailed(ref message) if message.starts_with(CONSOLE_UNAVAILABLE)),
        "got {error:?}"
    );
}

fn stdin_pipe_has_no_readers(stdin: &tokio::process::ChildStdin) -> bool {
    use std::os::fd::AsRawFd;
    let mut fd = libc::pollfd { fd: stdin.as_raw_fd(), events: 0, revents: 0 };
    // Only inspect this fixture-owned pipe. POLLERR on a pipe's write end
    // means all read ends are closed; child.wait() alone cannot prove that
    // while another concurrent fork temporarily retains an inherited reader.
    let result = unsafe { libc::poll(&mut fd, 1, 0) };
    if result < 0 {
        let error = std::io::Error::last_os_error();
        assert_eq!(error.kind(), std::io::ErrorKind::Interrupted, "poll fixture stdin: {error}");
        return false;
    }
    assert_eq!(fd.revents & libc::POLLNVAL, 0, "fixture stdin descriptor became invalid");
    fd.revents & libc::POLLERR != 0
}

async fn wait_for_closed_stdin(stdin: &tokio::process::ChildStdin) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !stdin_pipe_has_no_readers(stdin) {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    }).await.expect("fixture child exited but its stdin pipe still has a reader");
}

async fn exited_child_stdin() -> tokio::process::ChildStdin {
    let mut child = tokio::process::Command::new("/bin/sh")
        .arg("-c").arg("exit 0").kill_on_drop(true)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
        .spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    let status = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
        .await.expect("fixture child did not exit").expect("reap fixture child");
    assert!(status.success(), "fixture child exited unexpectedly: {status}");
    wait_for_closed_stdin(&stdin).await;
    stdin
}

#[tokio::test]
async fn closed_stdin_fixture_waits_for_the_last_reader_not_just_child_exit() {
    let (manager, _root) = instance("exec sleep 60").await;
    let (reader, writer) = std::io::pipe().unwrap();
    let writer: std::os::fd::OwnedFd = writer.into();
    let stdin = tokio::process::ChildStdin::from_std(std::process::ChildStdin::from(writer)).unwrap();
    // Deliberately retain a duplicate reader to model concurrent inheritance.
    // Even a successfully reaped child is insufficient until this closes.
    let mut child = tokio::process::Command::new("/bin/sh")
        .arg("-c").arg("exit 0").kill_on_drop(true)
        .stdin(reader.try_clone().unwrap())
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
        .spawn().unwrap();
    let status = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await.unwrap().unwrap();
    assert!(status.success());
    assert!(!stdin_pipe_has_no_readers(&stdin));
    {
        let ready = wait_for_closed_stdin(&stdin);
        tokio::pin!(ready);
        tokio::select! {
            biased;
            _ = &mut ready => panic!("exit alone must not satisfy the closed-pipe fixture"),
            _ = std::future::ready(()) => (),
        }
        drop(reader);
        ready.await;
    }
    manager.set_instance_state_for_test("test", InstanceState::Running, None).await;
    manager.stdin_handles.write().await.insert("test".into(), stdin);
    let error = manager.send_command("test", "list").await.unwrap_err();
    assert!(matches!(error, InstanceError::LaunchFailed(ref message) if message.starts_with(CONSOLE_UNAVAILABLE)), "got {error:?}");
}

#[tokio::test]
async fn console_command_write_to_a_dead_child_reports_not_running() {
    let (manager, _root) = instance("exec sleep 60").await;
    let stdin = exited_child_stdin().await;
    // Present the dead child's stdin as if the instance were still Running.
    manager.set_instance_state_for_test("test", InstanceState::Running, None).await;
    manager.stdin_handles.write().await.insert("test".into(), stdin);

    let error = manager.send_command("test", "list").await.unwrap_err();
    assert!(
        matches!(error, InstanceError::LaunchFailed(ref message) if message.starts_with(CONSOLE_UNAVAILABLE)),
        "a closed stdin must be reported as not-running, got {error:?}"
    );
}

/// A failed stdin write is a not-running conflict even when a bridge runtime
/// is present: a present stdin handle means this is not a bridge-only
/// deployment, so the bridge must never be consulted as a fallback.
#[tokio::test]
async fn console_command_failed_stdin_write_never_falls_back_to_the_bridge() {
    let (manager, root) = instance("exec sleep 60").await;
    let stdin = exited_child_stdin().await;
    manager.set_instance_state_for_test("test", InstanceState::Running, None).await;
    manager.stdin_handles.write().await.insert("test".into(), stdin);
    let (runtime, _companion) = connected_bridge(&root.path().join("runtime")).await;
    manager.bridge_runtimes.write().await.insert("test".into(), runtime.clone());

    let error = manager.send_command("test", "list").await.unwrap_err();
    assert!(
        matches!(error, InstanceError::LaunchFailed(ref message) if message.starts_with(CONSOLE_UNAVAILABLE)),
        "a closed stdin must be reported as not-running, never a bridge failure, got {error:?}"
    );
    runtime.close().await;
    manager.bridge_runtimes.write().await.remove("test");
}

/// With a stdin handle present, the command is written to stdin and the
/// bridge is never called, even when a bridge runtime is bound.
#[tokio::test]
async fn console_command_prefers_stdin_and_never_calls_the_bridge() {
    let (manager, root) = instance("read line; printf '%s' \"$line\" > saved; exec sleep 60").await;
    manager.start_instance("test").await.unwrap();
    // Bind a bridge runtime with no companion connected. A bridge call would
    // fail (`Disconnected` -> "Managed bridge operation failed"), so a
    // successful send plus a delivered stdin line proves stdin was used.
    let runtime = bridge_runtime(&root.path().join("runtime")).await;
    manager.bridge_runtimes.write().await.insert("test".into(), runtime.clone());

    manager.send_command("test", "list").await.unwrap();

    let saved = root.path().join("saved");
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !std::fs::read_to_string(&saved).is_ok_and(|value| !value.is_empty()) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "list");

    runtime.close().await;
    manager.bridge_runtimes.write().await.remove("test");
    manager.stop_instance("test").await.unwrap();
}

/// With no stdin handle but a bridge runtime, the bridge path is used and the
/// command reaches the connected companion.
#[tokio::test]
async fn console_command_uses_the_bridge_when_no_stdin_is_available() {
    let (manager, root) = instance("exec sleep 60").await;
    // Running but with no stdin handle bound (bridge-only deployment).
    manager.set_instance_state_for_test("test", InstanceState::Running, None).await;
    let (runtime, companion) = connected_bridge(&root.path().join("runtime")).await;
    manager.bridge_runtimes.write().await.insert("test".into(), runtime.clone());

    manager.send_command("test", "list").await.unwrap();

    assert_eq!(companion.await.unwrap(), "list");
    runtime.close().await;
    manager.bridge_runtimes.write().await.remove("test");
}

/// Bind a bridge runtime and drive the companion side of the IPC handshake
/// far enough to deliver `command` requests. Returns the runtime and a task
/// resolving to the command text the bridge was asked to run.
async fn connected_bridge(root: &std::path::Path) -> (Arc<BridgeRuntime>, tokio::task::JoinHandle<String>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    std::fs::create_dir_all(root).unwrap();
    let runtime = bridge_runtime(root).await;
    let socket = runtime.session().socket_path.clone();
    let companion = tokio::spawn(async move {
        let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
        let mut stream = tokio::io::BufReader::new(stream);
        let hello = serde_json::json!({"type":"hello","protocol":1,"run_id":"run-1",
            "mc_version":"1.20.4","loader":"fabric","loader_version":"0.16.0",
            "bridge_version":"0.1.0","capabilities":["command","complete","telemetry"]});
        stream.get_mut().write_all(format!("{hello}\n").as_bytes()).await.unwrap();
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        assert!(line.contains("hello_ack"), "got {line:?}");
        line.clear();
        stream.read_line(&mut line).await.unwrap();
        let request: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        let id = request["id"].clone();
        let command = request["command"].as_str().unwrap().to_owned();
        let reply = serde_json::json!({"id": id, "type":"command_result", "success": true, "output": ["mock"]});
        stream.get_mut().write_all(format!("{reply}\n").as_bytes()).await.unwrap();
        stream.get_mut().flush().await.unwrap();
        command
    });
    // The runtime is only Ready once the companion handshake has completed.
    runtime.wait_ready().await.unwrap();
    (runtime, companion)
}

/// Bind a bridge runtime with no companion; a command would fail, so this is
/// only used to prove the bridge path was *not* taken.
async fn bridge_runtime(root: &std::path::Path) -> Arc<BridgeRuntime> {
    std::fs::create_dir_all(root).unwrap();
    let mut config = BridgeConfig::default();
    config.identity.run_id = "run-1".into();
    config.identity.loader = "fabric".into();
    config.identity.loader_version = "0.16.0".into();
    config.identity.mc_version = "1.20.4".into();
    config.identity.bridge_version = "0.1.0".into();
    config.runtime_root = root.to_owned();
    BridgeRuntime::bind(root.join("ipc.sock"), config).await.unwrap()
}
