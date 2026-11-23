// Included in managed_lifecycle_tests to share the launch/Java fixtures.
async fn neo26_candidate() -> (ModpackInstanceManager, tempfile::TempDir) {
    let (manager, game) = bridge_candidate(25).await;
    let args = game.path().join("libraries/net/neoforged/neoforge/26.1.2.127/unix_args.txt");
    std::fs::create_dir_all(args.parent().unwrap()).unwrap();
    std::fs::write(args, "").unwrap();
    {
        let mut instances = manager.instances.write().await;
        let inst = instances.get_mut("test").unwrap();
        inst.mc_version = "26.1".into();
        inst.launch_spec.jvm_args = vec!["@libraries/net/neoforged/neoforge/26.1.2.127/unix_args.txt".into()];
    }
    (manager, game)
}

fn neo26_artifacts(service: &std::path::Path) -> Arc<BridgeArtifactManager> {
    fixture_artifacts(service, "neo26", "neoforge", "26.1.2", "26.1.2.127", 25)
}

fn fixture_artifacts(
    service: &std::path::Path, id: &str, loader: &str, mc: &str, loader_spec: &str, java: u32,
) -> Arc<BridgeArtifactManager> {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let toml = "[[mods]]\nmodId = 'mcs_bridge'\nversion = '0.4.0'\n";
    let (descriptor, contents) = match loader {
        "neoforge" => ("META-INF/neoforge.mods.toml", toml),
        "forge" => ("META-INF/mods.toml", toml),
        "fabric" => ("fabric.mod.json", r#"{"id":"mcs_bridge","version":"0.4.0"}"#),
        _ => panic!("unsupported fixture loader"),
    };
    archive.start_file(descriptor, zip::write::SimpleFileOptions::default()).unwrap();
    archive.write_all(contents.as_bytes()).unwrap();
    let bytes = archive.finish().unwrap().into_inner();
    let jar = service.join("bridge.jar");
    std::fs::write(&jar, &bytes).unwrap();
    let manifest = crate::bridge::artifact::BridgeArtifactManifest {
        schema: 1, artifact_id: id.into(), bridge_version: "0.4.0".into(), protocol: 1,
        loader: loader.into(), mc_versions: vec![mc.into()],
        loader_versions: vec![loader_spec.into()], java_major: java,
        sha256: format!("{:x}", Sha256::digest(&bytes)), size: bytes.len() as u64, file: "bridge.jar".into(),
    };
    let manifest_path = service.join("manifest.json");
    std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let artifacts = Arc::new(BridgeArtifactManager::new(
        crate::bridge::artifact::BridgeArtifactConfig::new(service.join("cas")),
    ).unwrap());
    artifacts.import(&manifest_path, &jar).unwrap();
    artifacts
}

#[tokio::test]
async fn neo26_target_normalizes_only_exact_known_neoforge_args() {
    use crate::modpack::ModLoaderType;
    let (manager, _game) = neo26_candidate().await;
    let inst = manager.get_instance("test").await.unwrap();
    assert_eq!(bridge_mc_version(&inst).unwrap(), "26.1.2");
    assert_eq!(inst.mc_version, "26.1");
    for (mc, loader) in [
        ("26.1.1", ModLoaderType::NeoForge), ("26.2", ModLoaderType::NeoForge),
        ("1.20.4", ModLoaderType::NeoForge), ("26.1", ModLoaderType::Forge),
        ("26.1", ModLoaderType::Fabric),
    ] {
        let mut other = inst.clone();
        other.mc_version = mc.into();
        other.loader = Some(loader);
        assert_eq!(bridge_mc_version(&other).unwrap(), mc);
    }
    // Metadata alone and unrelated existing args must not invent a patch.
    let mut other = inst.clone();
    other.launch_spec.jvm_args.clear();
    other.loader_version = Some("26.1.2.127".into());
    assert_eq!(bridge_mc_version(&other).unwrap(), "26.1");
    other.loader_version = None;
    other.launch_spec.jvm_args = vec!["@libraries/net/neoforged/neoforge/20.4.237/unix_args.txt".into()];
    assert_eq!(bridge_mc_version(&other).unwrap(), "26.1");
    for version in ["26.1.2.128", "26.1.1.127", "26.1.2.127-beta"] {
        let relative = format!("libraries/net/neoforged/neoforge/{version}/unix_args.txt");
        let path = inst.instance_dir.join(&relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
        other.launch_spec.jvm_args = vec![format!("@{relative}")];
        assert_eq!(bridge_mc_version(&other).unwrap(), "26.1");
        let mut forged = manager.resolve_bridge_target("test").await.unwrap();
        forged.loader_version = version.into();
        assert!(manager.validate_bridge_target(&other, &forged).await.is_err());
    }
}

#[tokio::test]
async fn neo26_target_preferred_install_and_reenable_preserve_metadata() {
    let (manager, _game) = neo26_candidate().await;
    let service = tempfile::tempdir().unwrap();
    let artifacts = neo26_artifacts(service.path());
    let target = manager.resolve_bridge_target("test").await.unwrap();
    assert_eq!(target.mc_version, "26.1.2");
    assert_eq!(target.loader_version, "26.1.2.127");
    assert_eq!(target.java_major, 25);
    let selected = artifacts.select_preferred(&target).unwrap();
    assert_eq!(selected.artifact_id, "neo26");
    let inst = manager.get_instance("test").await.unwrap();
    let mut raw = target.clone();
    raw.mc_version = "26.1".into();
    assert!(!selected.is_compatible(&raw));
    assert!(artifacts.install(&inst, "neo26", &raw).is_err());
    manager.validate_bridge_target(&inst, &target).await.unwrap();
    assert!(manager.validate_bridge_target(&inst, &raw).await.is_err());
    manager.install_bridge("test", artifacts.clone(), "neo26", target).await.unwrap();
    assert!(artifacts.inspect_installed(&inst).unwrap().is_some());
    manager.enable_bridge("test", false).await.unwrap();
    assert!(artifacts.inspect_installed(&inst).unwrap().is_none());
    manager.enable_bridge("test", true).await.unwrap();
    assert!(artifacts.inspect_installed(&inst).unwrap().is_some());
    assert_eq!(manager.get_instance("test").await.unwrap().mc_version, "26.1");
}

#[tokio::test]
async fn neo26_target_rejects_conflicts_and_unverified_args() {
    let (manager, game) = neo26_candidate().await;
    let target = manager.resolve_bridge_target("test").await.unwrap();
    let service = tempfile::tempdir().unwrap();
    let artifacts = neo26_artifacts(service.path());
    manager.installed_loader_versions.write().await.insert("test".into(), "26.1.2.128".into());
    assert!(manager.resolve_bridge_target("test").await.is_err());
    assert!(manager.install_bridge_selected("test", artifacts.clone(), "neo26").await.is_err());
    let mut wildcard = target.clone();
    wildcard.loader_version = "*".into();
    let mut inst = manager.get_instance("test").await.unwrap();
    assert!(manager.validate_bridge_target(&inst, &wildcard).await.is_err());
    assert!(artifacts.inspect_installed(&inst).unwrap().is_none());
    manager.installed_loader_versions.write().await.clear();
    inst.loader_version = Some("26.1.2.128".into());
    assert!(bridge_mc_version(&inst).is_err());
    assert!(manager.validate_bridge_target(&inst, &target).await.is_err());
    inst.loader_version = None;
    for arg in [
        "@/libraries/net/neoforged/neoforge/26.1.2.127/unix_args.txt",
        "@../libraries/net/neoforged/neoforge/26.1.2.127/unix_args.txt",
        "@libraries/net/neoforged/neoforge/26.1.2.128/unix_args.txt",
    ] {
        inst.launch_spec.jvm_args = vec![arg.into()];
        assert!(bridge_mc_version(&inst).is_err());
        assert!(manager.validate_bridge_target(&inst, &target).await.is_err());
    }
    inst = manager.get_instance("test").await.unwrap();
    inst.launch_spec.jvm_args.push("@libraries/net/neoforged/neoforge/20.4.237/unix_args.txt".into());
    assert!(bridge_mc_version(&inst).is_err());
    inst = manager.get_instance("test").await.unwrap();
    let path = game.path().join("libraries/net/neoforged/neoforge/26.1.2.127/unix_args.txt");
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink("/dev/null", &path).unwrap();
    assert!(bridge_mc_version(&inst).is_err());
    assert!(manager.resolve_bridge_target("test").await.is_err());
    assert!(manager.validate_bridge_target(&inst, &target).await.is_err());
}

#[tokio::test]
async fn upgrade_launch_never_reinstalls_missing_bridge_bytes() {
    let (manager, _game) = neo26_candidate().await;
    let service = tempfile::tempdir().unwrap();
    let store = neo26_artifacts(service.path());
    let target = manager.resolve_bridge_target("test").await.unwrap();
    manager.install_bridge("test", store, "neo26", target).await.unwrap();
    let inst = manager.get_instance("test").await.unwrap();
    let jar = inst.instance_dir.join("mods/mcs-bridge-companion.jar");
    let receipt = inst.instance_dir.join(".mcs/bridge-install.json");
    std::fs::remove_file(&jar).unwrap();
    std::fs::remove_file(&receipt).unwrap();
    assert!(manager.prepare_bridge(&inst, BridgeWritePolicy::VerifyOnly).await.is_err());
    assert!(!jar.exists() && !receipt.exists());
}

#[tokio::test]
async fn neo26_target_restart_restore_selected_and_hello_use_exact_mc() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let (manager, _game) = neo26_candidate().await;
    let service = tempfile::tempdir().unwrap();
    let artifacts = neo26_artifacts(service.path());
    let target = manager.resolve_bridge_target("test").await.unwrap();
    manager.install_bridge("test", artifacts.clone(), "neo26", target).await.unwrap();
    let inst = manager.get_instance("test").await.unwrap();
    let receipt = artifacts.inspect_installed(&inst).unwrap().unwrap();
    drop(manager);
    // Rebuild the binding as ensure_bridge_locked does after supervisor restart.
    let restored = ModpackInstanceManager::new_with_bridge_runtime_root(
        BridgeConfig::default(), service.path().join("runtime"),
    );
    restored.instances.write().await.insert(inst.id.clone(), inst.clone());
    restored.install_bridge_selected("test", artifacts.clone(), &receipt.artifact_id).await.unwrap();
    assert_eq!(restored.bridge_installations.read().await["test"].target.mc_version, "26.1.2");
    for (mc, accepted) in [("26.1", false), ("26.1.2", true)] {
        let runtime = restored.prepare_bridge(&inst, BridgeWritePolicy::VerifyOnly).await.unwrap().unwrap();
        let session = runtime.session();
        let stream = tokio::net::UnixStream::connect(&session.socket_path).await.unwrap();
        let mut stream = tokio::io::BufReader::new(stream);
        let hello = serde_json::json!({
            "type":"hello", "protocol":1, "run_id":session.run_id,
            "mc_version":mc, "loader":"neoforge", "loader_version":"26.1.2.127",
            "bridge_version":"0.4.0", "capabilities":["telemetry","command","complete"]
        });
        stream.get_mut().write_all(format!("{hello}\n").as_bytes()).await.unwrap();
        let mut response = String::new();
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), stream.read_line(&mut response)).await;
        if accepted {
            assert!(result.unwrap().unwrap() > 0);
            assert!(response.contains("hello_ack"));
        } else {
            assert!(!response.contains("hello_ack"));
        }
        close_bridge(&runtime).await;
    }
    assert_eq!(restored.get_instance("test").await.unwrap().mc_version, "26.1");
    assert_eq!(artifacts.inspect_installed(&inst).unwrap().unwrap(), receipt);
}

#[tokio::test]
async fn bridge_loader_args_distinguish_forge_from_the_neoforge_1201_fork() {
    use crate::modpack::ModLoaderType::{Forge, NeoForge};
    let (manager, game) = bridge_candidate(17).await;
    let mut inst = manager.get_instance("test").await.unwrap();
    inst.mc_version = "1.20.1".into();
    for (namespace, loader, other, build) in [
        ("neoforged", NeoForge, Forge, "47.1.106"),
        ("minecraftforge", Forge, NeoForge, "47.3.0"),
    ] {
        let rel = format!("libraries/net/{namespace}/forge/1.20.1-{build}/unix_args.txt");
        let args = game.path().join(&rel);
        std::fs::create_dir_all(args.parent().unwrap()).unwrap();
        std::fs::write(args, "fixture").unwrap();
        inst.launch_spec.jvm_args = vec![format!("@{rel}")];
        inst.loader = Some(loader);
        assert_eq!(loader_version_from_args(&inst).unwrap().as_deref(), Some(build));
        inst.loader = Some(other);
        assert!(loader_version_from_args(&inst).is_err());
    }
}

#[tokio::test]
async fn project_infinity_resolves_47_4_28_and_does_not_install_a_47_3_0_pin() {
    use crate::bridge::artifact::BridgeArtifactError;
    use crate::modpack::ModLoaderType::Forge;
    let (manager, game) = bridge_candidate(17).await;
    let relative = "libraries/net/minecraftforge/forge/1.20.1-47.4.28/unix_args.txt";
    let args = game.path().join(relative);
    std::fs::create_dir_all(args.parent().unwrap()).unwrap();
    std::fs::write(args, "").unwrap();
    {
        let mut instances = manager.instances.write().await;
        let inst = instances.get_mut("test").unwrap();
        inst.mc_version = "1.20.1".into();
        inst.loader = Some(Forge);
        inst.launch_spec.jvm_args = vec![format!("@{relative}")];
    }
    let target = manager.resolve_bridge_target("test").await.unwrap();
    assert_eq!(target.loader_version, "47.4.28");
    let service = tempfile::tempdir().unwrap();
    let artifacts = fixture_artifacts(service.path(), "old-pin", "forge", "1.20.1", "47.3.0", 17);
    assert!(matches!(artifacts.select_preferred(&target), Err(BridgeArtifactError::Incompatible)));
    assert!(manager.install_bridge("test", artifacts.clone(), "old-pin", target.clone()).await.is_err());
    let inst = manager.get_instance("test").await.unwrap();
    assert!(artifacts.inspect_installed(&inst).unwrap().is_none());

    // A synthetic release explicitly covering this build is selectable; do not
    // teach the selector to widen the old pin or special-case this modpack.
    let artifacts = fixture_artifacts(service.path(), "matching", "forge", "1.20.1", ">=47.3.0 <=47.4.28", 17);
    let selected = artifacts.select_preferred(&target).unwrap();
    assert_eq!(selected.artifact_id, "matching");
    let receipt = manager.install_bridge("test", artifacts.clone(), &selected.artifact_id, target).await.unwrap();
    assert_eq!(receipt.sha256, selected.sha256);
    assert_eq!(artifacts.inspect_installed(&inst).unwrap(), Some(receipt));
}

#[tokio::test]
async fn fabric_loader_on_disk_selects_and_installs_a_range_artifact() {
    use crate::modpack::ModLoaderType::Fabric;
    let (manager, game) = bridge_candidate(17).await;
    let lib = game.path().join("libraries/net/fabricmc/fabric-loader/0.16.9");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(lib.join("fabric-loader-0.16.9.jar"), "").unwrap();
    {
        let mut instances = manager.instances.write().await;
        let inst = instances.get_mut("test").unwrap();
        inst.loader = Some(Fabric);
        inst.launch_spec.jvm_args = vec!["-jar".into(), "fabric-server-launch.jar".into()];
    }
    let target = manager.resolve_bridge_target("test").await.unwrap();
    assert_eq!(target.loader_version, "0.16.9");
    let service = tempfile::tempdir().unwrap();
    let artifacts = fixture_artifacts(service.path(), "fabric-range", "fabric", "1.20.4", ">=0.16 <0.17", 17);
    let selected = artifacts.select_preferred(&target).unwrap();
    let receipt = manager.install_bridge("test", artifacts.clone(), &selected.artifact_id, target).await.unwrap();
    let inst = manager.get_instance("test").await.unwrap();
    assert_eq!(artifacts.inspect_installed(&inst).unwrap(), Some(receipt));
}
