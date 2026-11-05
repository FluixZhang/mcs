use super::*;
use crate::installer::types::LaunchSpec;
use std::collections::HashMap;
use std::io::Cursor;

fn metadata_jar(entries: &[(&str, &str, &str)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (path, mod_id, version) in entries {
        writer
            .start_file(*path, zip::write::SimpleFileOptions::default())
            .unwrap();
        write!(
            writer,
            "modLoader=\"javafml\"\n[[mods]]\nmodId=\"{mod_id}\"\nversion=\"{version}\"\n"
        )
        .unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
fn actual_neoforge_20_4_mods_toml_imports_installs_and_uninstalls() {
    let fixture = Fixture::new();
    let bytes = metadata_jar(&[("META-INF/mods.toml", BRIDGE_MOD_ID, "0.1.0")]);
    let mut manifest = fixture.manifest.clone();
    manifest.size = bytes.len() as u64;
    manifest.sha256 = format!("{:x}", Sha256::digest(&bytes));
    fixture.rewrite_manifest(&manifest);
    fs::write(&fixture.jar_path, bytes).unwrap();
    fixture.import();
    fixture.install();
    assert!(fixture.manager.uninstall(&fixture.instance).unwrap());
}

#[test]
fn dual_metadata_requires_same_bridge_identity_and_version() {
    let bytes = metadata_jar(&[
        ("META-INF/mods.toml", BRIDGE_MOD_ID, "0.1.0"),
        ("META-INF/neoforge.mods.toml", BRIDGE_MOD_ID, "0.1.0"),
    ]);
    assert_eq!(jar_identity(&bytes).unwrap().as_deref(), Some("0.1.0"));
    for (mod_id, version) in [(BRIDGE_MOD_ID, "0.2.0"), ("unrelated_mod", "0.1.0")] {
        let bytes = metadata_jar(&[
            ("META-INF/mods.toml", BRIDGE_MOD_ID, "0.1.0"),
            ("META-INF/neoforge.mods.toml", mod_id, version),
        ]);
        assert!(jar_identity(&bytes).is_err());
    }
}

#[test]
fn duplicate_zip_metadata_entries_rejected_for_each_supported_filename() {
    for path in ["META-INF/mods.toml", "META-INF/neoforge.mods.toml"] {
        // ZipWriter rejects duplicate names. Create a same-length distinct name
        // then patch its local and central filename bytes to construct the case.
        let alternate = format!("{}x", &path[..path.len() - 1]);
        for version in ["0.1.0", "0.2.0"] {
            let mut bytes = metadata_jar(&[
                (path, BRIDGE_MOD_ID, "0.1.0"),
                (&alternate, BRIDGE_MOD_ID, version),
            ]);
            for offset in 0..=bytes.len() - alternate.len() {
                if &bytes[offset..offset + alternate.len()] == alternate.as_bytes() {
                    bytes[offset..offset + alternate.len()].copy_from_slice(path.as_bytes());
                }
            }
            assert!(jar_identity(&bytes).is_err(), "accepted duplicate {path}");
        }
    }
}

fn jar(version: &str) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file(
            "META-INF/neoforge.mods.toml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    write!(
        writer,
        "modLoader=\"javafml\"\n[[mods]]\nmodId=\"{BRIDGE_MOD_ID}\"\nversion=\"{version}\"\n"
    )
    .unwrap();
    writer.finish().unwrap().into_inner()
}
struct Fixture {
    _dir: tempfile::TempDir,
    manager: BridgeArtifactManager,
    instance: InstanceMetadata,
    target: BridgeCompatibility,
    manifest: BridgeArtifactManifest,
    manifest_path: PathBuf,
    jar_path: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let manager =
            BridgeArtifactManager::new(BridgeArtifactConfig::new(dir.path().join("cas"))).unwrap();
        let instance_dir = dir.path().join("instance");
        fs::create_dir(&instance_dir).unwrap();
        let instance = InstanceMetadata {
            id: "instance-1".into(),
            name: "Test".into(),
            mc_version: "1.20.4".into(),
            loader: Some(ModLoaderType::NeoForge),
            instance_dir: instance_dir.clone(),
            launch_spec: LaunchSpec {
                working_dir: instance_dir,
                java_path: "java".into(),
                jvm_args: vec![],
                env: HashMap::new(),
            },
            jvm_options: None,
            state: InstanceState::Stopped,
            pid: None,
            modpack_info: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let target = BridgeCompatibility {
            mc_version: "1.20.4".into(),
            loader: ModLoaderType::NeoForge,
            loader_version: "20.4.237".into(),
            java_major: 17,
            protocol: 1,
        };
        let bytes = jar("0.1.0");
        let manifest = BridgeArtifactManifest {
            schema: 1,
            artifact_id: "bridge-1".into(),
            bridge_version: "0.1.0".into(),
            protocol: 1,
            loader: "neoforge".into(),
            mc_versions: vec!["1.20.4".into()],
            loader_versions: vec!["20.4.237".into()],
            java_major: 17,
            sha256: format!("{:x}", Sha256::digest(&bytes)),
            size: bytes.len() as u64,
            file: "bridge.jar".into(),
        };
        let manifest_path = dir.path().join("manifest.json");
        let jar_path = dir.path().join("bridge.jar");
        fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        fs::write(&jar_path, bytes).unwrap();
        Self {
            _dir: dir,
            manager,
            instance,
            target,
            manifest,
            manifest_path,
            jar_path,
        }
    }
    fn import(&self) {
        self.manager
            .import(&self.manifest_path, &self.jar_path)
            .unwrap();
    }
    fn install(&self) -> BridgeInstallReceipt {
        self.manager
            .install(&self.instance, &self.manifest.artifact_id, &self.target)
            .unwrap()
    }
    fn rewrite_manifest(&self, manifest: &BridgeArtifactManifest) {
        fs::write(&self.manifest_path, serde_json::to_vec(manifest).unwrap()).unwrap();
    }
}

#[test]
fn import_select_install_and_owned_uninstall_are_idempotent() {
    let fixture = Fixture::new();
    fixture.import();
    fixture.import();
    assert_eq!(
        fixture.manager.select(&fixture.target).unwrap(),
        fixture.manifest
    );
    let receipt = fixture.install();
    assert_eq!(fixture.install(), receipt);
    let installed = fixture.instance.instance_dir.join("mods").join(MANAGED_JAR);
    assert_eq!(
        fs::read(&installed).unwrap(),
        fs::read(&fixture.jar_path).unwrap()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let object = fixture.manager.object_path(&fixture.manifest.sha256);
        assert_ne!(
            fs::metadata(&object).unwrap().ino(),
            fs::metadata(&installed).unwrap().ino()
        );
        assert_eq!(fs::metadata(&installed).unwrap().nlink(), 1);
        assert!(fs::metadata(object).unwrap().permissions().readonly());
    }
    assert!(fixture.manager.uninstall(&fixture.instance).unwrap());
    assert!(!fixture.manager.uninstall(&fixture.instance).unwrap());
    assert!(!installed.exists());
}

#[test]
fn compatibility_is_exact_in_all_dimensions() {
    let fixture = Fixture::new();
    fixture.import();
    for bad in [
        BridgeCompatibility {
            mc_version: "1.20.5".into(),
            ..fixture.target.clone()
        },
        BridgeCompatibility {
            loader_version: "20.4.238".into(),
            ..fixture.target.clone()
        },
        BridgeCompatibility {
            java_major: 21,
            ..fixture.target.clone()
        },
        BridgeCompatibility {
            protocol: 2,
            ..fixture.target.clone()
        },
        BridgeCompatibility {
            loader: ModLoaderType::Forge,
            ..fixture.target.clone()
        },
    ] {
        assert!(matches!(
            fixture.manager.select(&bad),
            Err(BridgeArtifactError::Incompatible)
        ));
    }
    let mut manifest = fixture.manifest.clone();
    manifest.loader_versions = vec!["[20.4.237,)".into()];
    fixture.rewrite_manifest(&manifest);
    assert!(fixture
        .manager
        .import(&fixture.manifest_path, &fixture.jar_path)
        .is_err());
}

#[test]
fn digest_size_identity_and_bounds_are_checked_before_publication() {
    let fixture = Fixture::new();
    let mut changed = fixture.manifest.clone();
    changed.size += 1;
    fixture.rewrite_manifest(&changed);
    assert!(fixture
        .manager
        .import(&fixture.manifest_path, &fixture.jar_path)
        .is_err());
    changed = fixture.manifest.clone();
    changed.sha256 = "0".repeat(64);
    fixture.rewrite_manifest(&changed);
    assert!(fixture
        .manager
        .import(&fixture.manifest_path, &fixture.jar_path)
        .is_err());
    changed = fixture.manifest.clone();
    changed.bridge_version = "0.2.0".into();
    fixture.rewrite_manifest(&changed);
    assert!(fixture
        .manager
        .import(&fixture.manifest_path, &fixture.jar_path)
        .is_err());
    fs::write(
        &fixture.manifest_path,
        vec![b' '; MAX_MANIFEST as usize + 1],
    )
    .unwrap();
    assert!(fixture
        .manager
        .import(&fixture.manifest_path, &fixture.jar_path)
        .is_err());
    assert_eq!(
        fs::read_dir(fixture.manager.config.store_dir.join("objects"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn running_and_inconsistent_stopped_instances_are_rejected() {
    let mut fixture = Fixture::new();
    fixture.import();
    for state in [
        InstanceState::Starting,
        InstanceState::Running,
        InstanceState::Stopping,
        InstanceState::Crashed,
    ] {
        fixture.instance.state = state;
        assert!(matches!(
            fixture
                .manager
                .install(&fixture.instance, "bridge-1", &fixture.target),
            Err(BridgeArtifactError::NotStopped)
        ));
        assert!(matches!(
            fixture.manager.uninstall(&fixture.instance),
            Err(BridgeArtifactError::NotStopped)
        ));
    }
    fixture.instance.state = InstanceState::Stopped;
    fixture.instance.pid = Some(42);
    assert!(matches!(
        fixture.manager.uninstall(&fixture.instance),
        Err(BridgeArtifactError::NotStopped)
    ));
}

#[test]
fn tampered_or_unowned_installation_is_never_removed() {
    let fixture = Fixture::new();
    fixture.import();
    fixture.install();
    let path = fixture.instance.instance_dir.join("mods").join(MANAGED_JAR);
    fs::write(&path, b"user modified jar").unwrap();
    assert!(fixture.manager.uninstall(&fixture.instance).is_err());
    assert!(fixture
        .manager
        .install(&fixture.instance, "bridge-1", &fixture.target)
        .is_err());
    assert_eq!(fs::read(&path).unwrap(), b"user modified jar");
}

#[test]
fn unmanaged_bridge_is_detected_by_identity_even_when_renamed() {
    let fixture = Fixture::new();
    fixture.import();
    let mods = fixture.instance.instance_dir.join("mods");
    fs::create_dir(&mods).unwrap();
    fs::write(mods.join("innocent-name.jar"), jar("0.0.1")).unwrap();
    assert!(matches!(
        fixture
            .manager
            .install(&fixture.instance, "bridge-1", &fixture.target),
        Err(BridgeArtifactError::Conflict(_))
    ));
    assert!(!mods.join(MANAGED_JAR).exists());
}

#[test]
fn immutable_id_binding_cannot_be_overwritten() {
    let fixture = Fixture::new();
    fixture.import();
    let mut changed = fixture.manifest.clone();
    changed.mc_versions.push("1.20.6".into());
    fixture.rewrite_manifest(&changed);
    assert!(matches!(
        fixture
            .manager
            .import(&fixture.manifest_path, &fixture.jar_path),
        Err(BridgeArtifactError::Conflict(_))
    ));
    assert_eq!(
        fixture.manager.select(&fixture.target).unwrap(),
        fixture.manifest
    );
}

#[test]
fn update_changes_receipt_and_remains_owned() {
    let fixture = Fixture::new();
    fixture.import();
    fixture.install();
    let bytes = jar("0.2.0");
    fs::write(&fixture.jar_path, &bytes).unwrap();
    let mut changed = fixture.manifest.clone();
    changed.artifact_id = "bridge-2".into();
    changed.bridge_version = "0.2.0".into();
    changed.size = bytes.len() as u64;
    changed.sha256 = format!("{:x}", Sha256::digest(&bytes));
    fixture.rewrite_manifest(&changed);
    fixture
        .manager
        .import(&fixture.manifest_path, &fixture.jar_path)
        .unwrap();
    let receipt = fixture
        .manager
        .install(&fixture.instance, "bridge-2", &fixture.target)
        .unwrap();
    assert_eq!(receipt.sha256, changed.sha256);
    assert_eq!(receipt.bridge_version, "0.2.0");
    assert!(fixture.manager.uninstall(&fixture.instance).unwrap());
    assert!(matches!(
        fixture.manager.select(&fixture.target),
        Err(BridgeArtifactError::Conflict(_))
    ));
}

#[test]
fn rollback_restores_previous_jar_on_ordinary_error() {
    let fixture = Fixture::new();
    fixture.import();
    fixture.install();
    let path = fixture.instance.instance_dir.join("mods").join(MANAGED_JAR);
    let old = fs::read(&path).unwrap();
    Staged::new(&path, &jar("0.2.0"), false)
        .unwrap()
        .commit(&path)
        .unwrap();
    let result: Result<()> = rollback(
        invalid("injected receipt publication failure"),
        restore(&path, Some(&old)),
    );
    assert!(result.is_err());
    assert_eq!(fs::read(&path).unwrap(), old);
    assert!(fixture.manager.uninstall(&fixture.instance).unwrap());
}

#[cfg(unix)]
#[test]
fn symlink_escape_and_dangling_symlink_are_rejected() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    fixture.import();
    let outside = fixture._dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let mods = fixture.instance.instance_dir.join("mods");
    symlink(&outside, &mods).unwrap();
    assert!(fixture
        .manager
        .install(&fixture.instance, "bridge-1", &fixture.target)
        .is_err());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    fs::remove_file(&mods).unwrap();
    fs::create_dir(&mods).unwrap();
    symlink(outside.join("absent"), mods.join(MANAGED_JAR)).unwrap();
    assert!(fixture
        .manager
        .install(&fixture.instance, "bridge-1", &fixture.target)
        .is_err());
    assert!(!outside.join("absent").exists());
}

#[test]
fn store_operation_lock_excludes_other_manager_instances() {
    let fixture = Fixture::new();
    let guard = StoreGuard::acquire(&fixture.manager.config.store_dir).unwrap();
    assert!(matches!(
        fixture
            .manager
            .import(&fixture.manifest_path, &fixture.jar_path),
        Err(BridgeArtifactError::Conflict(_))
    ));
    drop(guard);
    fixture.import();
}

#[tokio::test]
async fn config_store_schema_round_trip() {
    let store = crate::config::InMemoryConfigStore::new();
    store
        .register_schema(
            BridgeArtifactConfig::NAMESPACE,
            BridgeArtifactConfig::schema(),
        )
        .await
        .unwrap();
    let config = BridgeArtifactConfig::from_store(&store).await.unwrap();
    let defaults = BridgeArtifactConfig::default();
    assert_eq!(config.store_dir, defaults.store_dir);
    assert_eq!(config.max_jar_bytes, defaults.max_jar_bytes);
    assert_eq!(
        config.store_dir,
        PathBuf::from("/data/srv/mcs/data/bridge-artifacts")
    );
    assert_eq!(config.max_jar_bytes, 32 * 1024 * 1024);
    store
        .set(
            BridgeArtifactConfig::NAMESPACE,
            "max_jar_bytes",
            ConfigValue::Integer(12345),
        )
        .await
        .unwrap();
    assert_eq!(
        BridgeArtifactConfig::from_store(&store)
            .await
            .unwrap()
            .max_jar_bytes,
        12345
    );
}
