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
fn select_preferred_picks_newest_and_rejects_equal_newest_ties() {
    let dir = tempfile::tempdir().unwrap();
    let manager =
        BridgeArtifactManager::new(BridgeArtifactConfig::new(dir.path().join("cas"))).unwrap();
    let target = BridgeCompatibility {
        mc_version: "1.20.4".into(),
        loader: ModLoaderType::NeoForge,
        loader_version: "20.4.237".into(),
        java_major: 17,
        protocol: 1,
    };
    let import = |artifact_id: &str, bridge_version: &str| {
        let bytes = jar(bridge_version);
        let manifest = BridgeArtifactManifest {
            schema: 1,
            artifact_id: artifact_id.into(),
            bridge_version: bridge_version.into(),
            protocol: 1,
            loader: "neoforge".into(),
            mc_versions: vec!["1.20.4".into()],
            loader_versions: vec!["20.4.237".into()],
            java_major: 17,
            sha256: format!("{:x}", Sha256::digest(&bytes)),
            size: bytes.len() as u64,
            file: format!("{artifact_id}.jar"),
        };
        let manifest_path = dir.path().join(format!("{artifact_id}.manifest.json"));
        let jar_path = dir.path().join(format!("{artifact_id}.jar"));
        fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        fs::write(&jar_path, bytes).unwrap();
        manager.import(&manifest_path, &jar_path).unwrap();
    };
    import("bridge-1", "0.1.0");
    import("bridge-2", "0.2.0");
    import("bridge-3", "0.1.9");
    // The strictly highest bridge_version wins, never directory order.
    assert_eq!(
        manager.select_preferred(&target).unwrap().artifact_id,
        "bridge-2"
    );
    import("bridge-2-alias", "0.2.0");
    let suggestions = manager.ranked_files(&target).unwrap();
    assert_eq!(suggestions.len(), 3, "identical bytes must not consume both recommendation slots");
    assert_eq!(suggestions[1].manifest.artifact_id, "bridge-3");
    manager.remove("bridge-2-alias").unwrap();
    // `select` still rejects the ambiguity of three compatible artifacts.
    assert!(matches!(
        manager.select(&target),
        Err(BridgeArtifactError::Conflict(_))
    ));
    // A leading `v` is optional and does not change ordering: an equal-newest
    // tie is rejected rather than resolved by a lexical or directory rule.
    import("bridge-4", "v0.2.0");
    assert!(matches!(
        manager.select_preferred(&target),
        Err(BridgeArtifactError::Conflict(_))
    ));
    // A strictly newer version resolves the tie deterministically.
    import("bridge-5", "1.0.0");
    assert_eq!(
        manager.select_preferred(&target).unwrap().artifact_id,
        "bridge-5"
    );
}

#[test]
fn digest_pinned_relations_rank_install_revoke_and_delete_bidirectionally() {
    let f = Fixture::new();
    f.import();
    let older = f.manifest.clone();
    let bytes = jar("1.1");
    let newer = BridgeArtifactManifest { artifact_id: "newer".into(), bridge_version: "1.1".into(),
        sha256: format!("{:x}",Sha256::digest(&bytes)), size: bytes.len() as u64,
        loader_versions: vec![">=20.4.237 <=20.4.240".into()], ..older.clone() };
    f.rewrite_manifest(&newer); fs::write(&f.jar_path,bytes).unwrap(); f.import();
    let m=&f.manager;
    let exact=|build:&str| VerifiedTarget::direct("1.20.4", "neoforge", build);
    let t=BridgeCompatibility{loader_version:"20.4.238".into(),..f.target.clone()};
    let evidence=|a:&BridgeArtifactManifest,t:&VerifiedTarget,passed| m.record_evidence(&a.artifact_id,&a.sha256,t,passed).unwrap();
    assert_eq!(m.select_preferred(&t).unwrap(),newer);
    evidence(&older,&exact("20.4.238"),true);
    evidence(&older,&exact("20.4.239"),true);
    assert_eq!(m.verified_targets(&older).unwrap(),[exact("20.4.238"),exact("20.4.239")]);
    assert_eq!(m.select_preferred(&t).unwrap(),older);
    assert_eq!(m.install(&f.instance,&older.artifact_id,&t).unwrap().artifact_id,older.artifact_id);
    let low=BridgeCompatibility{java_major:8,..t.clone()};
    assert!(m.recommendations(&low).unwrap().is_empty());
    evidence(&newer,&exact("20.4.238"),true);
    let rank=m.recommendations(&t).unwrap(); assert!(rank[0].verified && rank[1].verified);
    assert_eq!(rank[0].manifest,newer);
    // Journal pruning and reopening the store don't lose links.
    let reopened=BridgeArtifactManager::new(m.config.clone()).unwrap();
    assert_eq!(reopened.verified_targets(&newer).unwrap(),[exact("20.4.238")]);
    evidence(&newer,&exact("20.4.238"),false);
    assert_eq!(m.select_preferred(&t).unwrap(),older);
    m.remove(&older.artifact_id).unwrap();
    assert!(m.verified_targets(&older).unwrap().is_empty());
    assert!(m.select_preferred(&t).is_err()); // failed declaration isn't auto-installed
    m.record_evidence(&older.artifact_id,&older.sha256,&exact("20.4.238"),true).unwrap();
    assert!(m.verified_targets(&older).unwrap().is_empty()); // late worker after deletion
}

#[test]
fn validation_only_is_ranked_but_requires_exact_current_pass_for_install_and_rebind() {
    let f = Fixture::new();
    f.import(); // older release, exact for a different build
    let body = jar("0.1.21");
    let m = BridgeArtifactManifest { schema: 2, artifact_id: "candidate".into(),
        bridge_version: "0.1.21".into(), sha256: format!("{:x}", Sha256::digest(&body)),
        size: body.len() as u64, loader_versions: vec![">=20.4.238 <=20.4.239".into()], ..f.manifest.clone() };
    f.rewrite_manifest(&m); fs::write(&f.jar_path, body).unwrap(); f.import();
    let t = BridgeCompatibility { loader_version: "20.4.238".into(), ..f.target.clone() };
    let store = &f.manager;
    f.rewrite_manifest(&BridgeArtifactManifest { schema: 1, artifact_id: "candidate-as-release".into(), ..m.clone() });
    assert!(matches!(store.import(&f.manifest_path,&f.jar_path), Err(BridgeArtifactError::Conflict(_))));
    let manual = |target| store.selected_with_policy(&f.instance, &m.artifact_id, 17,
        BridgeWritePolicy::Allow, Some(SelectionCheck::Manual(target)));
    for (build,basis) in [("20.4.238", "validation_candidate"), ("20.4.240", "candidate_mc_only")] {
        let t = BridgeCompatibility { loader_version: build.into(), ..t.clone() };
        let r = store.ranked_files(&t).unwrap();
        assert_eq!((&r[0].manifest, r[0].basis, r[0].verified), (&m, basis, false));
        assert!(store.select_preferred(&t).is_err() && store.select(&t).is_err());
        assert!(store.install(&f.instance,&m.artifact_id,&t).is_err());
    }
    assert!(manual(&t).is_err());
    assert!(store.install_selected(&f.instance, &m.artifact_id, 17).is_err());
    assert_eq!(store.select_preferred(&f.target).unwrap(), f.manifest);
    assert_eq!(installation_catalog(store.list().unwrap()), vec![f.manifest.clone()]);
    let exact = VerifiedTarget::direct(&t.mc_version, &m.loader, &t.loader_version);
    store.record_evidence(&m.artifact_id, &"0".repeat(64), &exact, true).unwrap();
    assert!(store.select_preferred(&t).is_err());
    store.record_evidence(&m.artifact_id, &m.sha256, &exact, true).unwrap();
    assert_eq!(store.select_preferred(&t).unwrap(), m);
    assert_eq!(store.select(&t).unwrap(), m);
    assert!(store.select_preferred(&BridgeCompatibility {java_major:21, ..t.clone()}).is_err());
    assert!(store.select_preferred(&BridgeCompatibility {loader_version:"20.4.239".into(), ..t.clone()}).is_err());
    manual(&t).unwrap();
    assert_eq!(installation_catalog(store.list().unwrap()), vec![f.manifest.clone()]);
    store.record_evidence(&m.artifact_id, &m.sha256, &exact, false).unwrap();
    assert!(manual(&t).is_err() && store.select_preferred(&t).is_err());
    assert_eq!(store.ranked_files(&t).unwrap().last().unwrap().basis, "not_verified");
}

#[test]
fn wildcard_release_trials_are_broad_but_installations_are_exact() {
    let f = Fixture::new();
    let m = BridgeArtifactManifest { schema: 4, loader_versions: vec!["*".into()], ..f.manifest.clone() };
    for malformed in [
        BridgeArtifactManifest { loader_versions: vec!["20.4.237".into()], ..m.clone() },
        BridgeArtifactManifest { mc_versions: vec![">=1.20.4".into()], ..m.clone() },
        BridgeArtifactManifest { schema: 3, ..m.clone() },
    ] { assert!(malformed.validate(HARD_MAX_JAR).is_err()); }
    f.rewrite_manifest(&m); f.import();
    let store = &f.manager;
    for build in ["999.999.0", "20.4.237-beta.7", "20.4.237-unknown+build"] {
        let t = BridgeCompatibility { loader_version: build.into(), ..f.target.clone() };
        let row = store.ranked_files(&t).unwrap().pop().unwrap();
        assert_eq!((row.basis, row.verified), ("validation_candidate", false));
        assert!(store.select(&t).is_err() && store.select_preferred(&t).is_err());
    }
    let t = &f.target;
    let edge = VerifiedTarget::direct(&t.mc_version, &m.loader, &t.loader_version);
    let manual = || store.selected_with_policy(&f.instance, &m.artifact_id, t.java_major,
        BridgeWritePolicy::Allow, Some(SelectionCheck::Manual(t)));
    assert!(manual().is_err());
    store.record_evidence(&m.artifact_id, &m.sha256, &edge, true).unwrap();
    assert_eq!(store.select(t).unwrap(), m);
    assert_eq!(store.select_preferred(t).unwrap(), m);
    manual().unwrap();
    for other in [
        BridgeCompatibility { java_major: 21, ..t.clone() },
        BridgeCompatibility { protocol: 2, ..t.clone() },
        BridgeCompatibility { loader: ModLoaderType::Forge, ..t.clone() },
        BridgeCompatibility { mc_version: "1.20.5".into(), ..t.clone() },
        BridgeCompatibility { loader_version: "*".into(), ..t.clone() },
    ] { assert!(store.ranked_files(&other).unwrap().is_empty()); }
    rusqlite::Connection::open(store.config.store_dir.join("compatibility.sqlite3")).unwrap()
        .execute("UPDATE evidence SET criteria='obsolete'", []).unwrap();
    assert!(manual().is_err() && store.select_preferred(t).is_err());
    store.record_evidence(&m.artifact_id, &m.sha256, &edge, false).unwrap();
    assert!(!store.ranked_files(t).unwrap()[0].verified);
    assert!(manual().is_err() && store.select(t).is_err());
    assert!(installation_catalog(store.list().unwrap()).is_empty());
}

#[test]
fn optimistic_catalog_admits_unlisted_build_without_manufacturing_evidence() {
    let f = Fixture::new();
    let m = BridgeArtifactManifest {
        schema: 3,
        loader_versions: vec![">=20.4.237 <20.4.250".into(), ">=20.4.251 <20.5.0".into()],
        ..f.manifest.clone()
    };
    f.rewrite_manifest(&m);
    f.import();
    let store = &f.manager;
    let t = BridgeCompatibility {
        loader_version: "20.4.9999".into(),
        ..f.target.clone()
    };
    let edge = VerifiedTarget::direct(&t.mc_version, &m.loader, &t.loader_version);
    assert_eq!(store.select(&t).unwrap(), m);
    assert_eq!(store.select_preferred(&t).unwrap(), m);
    let row = store.ranked_files(&t).unwrap().pop().unwrap();
    assert_eq!((row.basis, row.verified), ("optimistic", false));
    assert!(store.verified_targets(&m).unwrap().is_empty());
    store.install(&f.instance, &m.artifact_id, &t).unwrap();
    for build in [
        "20.4.236",
        "20.4.250",
        "20.5.0",
        "20.4.250.0",
        "20.4.300-beta",
        "*",
    ] {
        let other = BridgeCompatibility {
            loader_version: build.into(),
            ..t.clone()
        };
        assert!(store.select_preferred(&other).is_err(), "{build}");
    }
    for other in [
        BridgeCompatibility {
            loader: ModLoaderType::Forge,
            ..t.clone()
        },
        BridgeCompatibility {
            mc_version: "1.20.5".into(),
            ..t.clone()
        },
        BridgeCompatibility {
            java_major: 21,
            ..t.clone()
        },
    ] {
        assert!(store.select_preferred(&other).is_err());
    }
    store
        .record_evidence(&m.artifact_id, &m.sha256, &edge, true)
        .unwrap();
    assert!(store.ranked_files(&t).unwrap()[0].verified);
    store
        .record_evidence(&m.artifact_id, &m.sha256, &edge, false)
        .unwrap();
    assert!(store.select(&t).is_err() && store.select_preferred(&t).is_err());
    assert!(store.install(&f.instance, &m.artifact_id, &t).is_err());
    assert!(store
        .selected_with_policy(
            &f.instance,
            &m.artifact_id,
            17,
            BridgeWritePolicy::Allow,
            Some(SelectionCheck::Manual(&t))
        )
        .is_err());
    assert!(store
        .install_selected(&f.instance, &m.artifact_id, 17)
        .is_err());
    // Negative evidence for this exact build does not poison a neighboring build.
    assert_eq!(store.select_preferred(&f.target).unwrap(), m);
    // An alias cannot bypass the negative observation on these exact bytes.
    f.rewrite_manifest(&BridgeArtifactManifest {
        artifact_id: "alias".into(),
        ..m
    });
    assert!(store.import(&f.manifest_path, &f.jar_path).is_err());
}

#[test]
fn optimistic_families_require_explicit_envelopes_and_respect_forge_quarantine() {
    let f = Fixture::new();
    let m = BridgeArtifactManifest {
        schema: 3,
        loader: "forge".into(),
        mc_versions: vec!["1.21.9".into()],
        loader_versions: vec![">=59.0.4 <60.0.0".into()],
        ..f.manifest.clone()
    };
    let t = BridgeCompatibility {
        loader: ModLoaderType::Forge,
        mc_version: "1.21.9".into(),
        loader_version: "59.0.5".into(),
        ..f.target.clone()
    };
    assert!(!m.is_compatible(&t));
    assert!(m.is_compatible(&BridgeCompatibility {
        loader_version: "59.0.999".into(),
        ..t
    }));
    let fabric = BridgeArtifactManifest {
        loader: "fabric".into(),
        loader_versions: vec![">=0.16.14 <0.21.0".into()],
        ..m.clone()
    };
    let fabric_target = BridgeCompatibility {
        loader: ModLoaderType::Fabric,
        loader_version: "0.20.999".into(),
        ..f.target.clone()
    };
    assert!(fabric.is_compatible(&BridgeCompatibility {
        mc_version: "1.21.9".into(),
        ..fabric_target.clone()
    }));
    assert!(!fabric.is_compatible(&fabric_target));
    for bad in [">=59.0.1", "<60", ">=59.0.4 <59.0.1", "*", "59.0.1-beta"] {
        assert!(BridgeArtifactManifest {
            loader_versions: vec![bad.into()],
            ..m.clone()
        }
        .validate(u64::MAX)
        .is_err());
    }
    assert!(BridgeArtifactManifest {
        mc_versions: vec![">=1.20".into()],
        ..m
    }
    .validate(u64::MAX)
    .is_err());
}

#[test]
fn schema3_qualified_neoforge_is_literal_and_subject_to_exact_evidence() {
    let f = Fixture::new();
    let pin = "26.1.0.19-beta";
    let m = BridgeArtifactManifest {
        schema: 3,
        mc_versions: vec!["26.1".into()],
        java_major: 25,
        loader_versions: vec![pin.into()],
        ..f.manifest.clone()
    };
    f.rewrite_manifest(&m);
    f.import();
    let t = BridgeCompatibility {
        mc_version: "26.1".into(),
        java_major: 25,
        loader_version: pin.into(),
        ..f.target.clone()
    };
    assert_eq!(f.manager.select_preferred(&t).unwrap(), m);
    assert!(!f.manager.ranked_files(&t).unwrap()[0].verified);
    for other in [
        "26.1.0.18-beta",
        "26.1.0.20-beta",
        "26.1.0.19",
        "26.1.0.19-beta.0",
        "26.1.0.19-BETA",
        "26.1.0.19-rc",
        "26.1.0.19-beta+snapshot-1",
    ] {
        assert!(
            f.manager
                .select_preferred(&BridgeCompatibility {
                    loader_version: other.into(),
                    ..t.clone()
                })
                .is_err(),
            "{other}"
        );
    }
    for spec in [
        ">=26.1.0.19-beta <26.1.1.0",
        "26.1.0.19-beta.*",
        "=26.1.0.19-beta",
        "26.1.0.19-beta.00",
        "26.1.0.19-beta.1.0",
        "26.1.0.19-beta+pre-1",
    ] {
        assert!(
            BridgeArtifactManifest {
                loader_versions: vec![spec.into()],
                ..m.clone()
            }
            .validate(u64::MAX)
            .is_err(),
            "{spec}"
        );
    }
    for family in ["forge", "fabric"] {
        assert!(BridgeArtifactManifest {
            loader: family.into(),
            ..m.clone()
        }
        .validate(u64::MAX)
        .is_err());
    }
    for literal in ["26.1.0.19-alpha.2", "26.1.0.19-rc.1"] {
        let alt = BridgeArtifactManifest {
            loader_versions: vec![literal.into()],
            ..m.clone()
        };
        alt.validate(u64::MAX).unwrap();
        assert!(alt.is_compatible(&BridgeCompatibility {
            loader_version: literal.into(),
            ..t.clone()
        }));
    }
    let edge = VerifiedTarget::direct(&t.mc_version, &m.loader, pin);
    f.manager
        .record_evidence(&m.artifact_id, &m.sha256, &edge, false)
        .unwrap();
    assert!(f.manager.select(&t).is_err() && f.manager.select_preferred(&t).is_err());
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
            loader_version: None,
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
            // Older than the artifact's compiled Java: still incompatible.
            java_major: 8,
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
    // Simulate the descriptor briefly inherited by a concurrently spawning child.
    // Closing the guard alone is insufficient while this duplicate is still open.
    #[cfg(unix)]
    let _inherited_fd = guard.file.try_clone().unwrap();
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
    store.set(BridgeArtifactConfig::NAMESPACE, "store_dir", ConfigValue::String("/ignored/path".into())).await.unwrap();
    let config = BridgeArtifactConfig::from_store(&store, Path::new("/data")).await.unwrap();
    let defaults = BridgeArtifactConfig::default();
    assert_eq!(config.store_dir, defaults.store_dir);
    assert_eq!(config.max_jar_bytes, defaults.max_jar_bytes);
    assert_eq!(
        config.store_dir,
        PathBuf::from("/data/bridge-artifacts")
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
        BridgeArtifactConfig::from_store(&store, Path::new("/data"))
            .await
            .unwrap()
            .max_jar_bytes,
        12345
    );
}

fn range_manifest(mc_versions: &[&str], loader_versions: &[&str]) -> BridgeArtifactManifest {
    BridgeArtifactManifest {
        schema: 1,
        artifact_id: "bridge-range".into(),
        bridge_version: "0.1.0".into(),
        protocol: 1,
        loader: "neoforge".into(),
        mc_versions: mc_versions.iter().map(|s| s.to_string()).collect(),
        loader_versions: loader_versions.iter().map(|s| s.to_string()).collect(),
        java_major: 17,
        sha256: "0".repeat(64),
        size: 1,
        file: "bridge.jar".into(),
    }
}

fn target(mc_version: &str, loader_version: &str) -> BridgeCompatibility {
    BridgeCompatibility {
        mc_version: mc_version.into(),
        loader: ModLoaderType::NeoForge,
        loader_version: loader_version.into(),
        java_major: 17,
        protocol: 1,
    }
}

/// The platform's real loader endpoints return values with trailing suffixes:
/// Forge 1.7.10 appends `-<mcversion>` (and ships `-1710ls` builds), NeoForge
/// appends `-beta` to prereleases, while Fabric loader versions are bare dotted
/// numbers. Both the manifest's declared `loader_versions` and the incoming
/// target must be normalised the same way, and the raw strings must be preserved
/// for display.
#[test]
fn platform_loader_version_shapes_normalise_for_matching() {
    // Real strings returned by /api/loaders/{forge,neoforge,fabric}/<mc>.
    let forge_1710 = [
        "10.13.0.1150",
        "10.13.2.1291",
        "10.13.3.1389-1710ls",
        "10.13.4.1614-1.7.10",
    ];
    let neoforge = ["20.4.166-beta", "20.4.169", "20.4.237", "21.1.72"];
    let fabric = ["0.14.0", "0.15.7", "0.16.9"];
    for (family, loader, versions) in [
        ("forge", ModLoaderType::Forge, forge_1710.as_slice()),
        ("neoforge", ModLoaderType::NeoForge, neoforge.as_slice()),
        ("fabric", ModLoaderType::Fabric, fabric.as_slice()),
    ] {
        for raw in versions {
            let mut manifest = range_manifest(&["1.7.10"], &[raw]);
            manifest.loader = family.into();
            assert!(manifest.validate(u64::MAX).is_ok(), "{raw}");
            assert!(manifest.is_compatible(&BridgeCompatibility { loader, ..target("1.7.10", raw) }), "{raw}");
        }
    }

    // A suffixed target matches an exact plain manifest entry, and a range
    // declared on the plain core still bounds the suffixed target.
    let forge_target = |version| BridgeCompatibility { loader: ModLoaderType::Forge, ..target("1.7.10", version) };
    let mut exact = range_manifest(&["1.7.10"], &["10.13.4.1614"]);
    exact.loader = "forge".into();
    assert!(exact.is_compatible(&forge_target("10.13.4.1614-1.7.10")));
    let mut range = range_manifest(&["1.7.10"], &[">=10.13.0.1150 <10.13.5"]);
    range.loader = "forge".into();
    for raw in ["10.13.0.1150", "10.13.3.1389-1710ls", "10.13.4.1614-1.7.10"] {
        assert!(range.is_compatible(&forge_target(raw)), "{raw}");
    }
    assert!(!range.is_compatible(&forge_target("10.13.5.0")));
    // A NeoForge prerelease core still participates in the range comparison.
    let neo = range_manifest(&["1.20.4"], &[">=20.4.0 <20.5.0"]);
    assert!(neo.is_compatible(&target("1.20.4", "20.4.166-beta")));
}

#[test]
fn release_specs_never_select_preview_games_or_fabric_builds() {
    let fabric_target = |mc, version| BridgeCompatibility { loader: ModLoaderType::Fabric, ..target(mc, version) };
    for (game, loader) in [("26.3", "0.16.9"), (">=26.1 <=26.3", ">=0.14 <0.17")] {
        let mut manifest = range_manifest(&[game], &[loader]);
        manifest.loader = "fabric".into();
        assert!(manifest.is_compatible(&fabric_target("26.3.0", "0.16.9")));
        for preview in ["26.3-pre1", "26.3+custom", "26.3-rc.1", "26.2-snapshot-1"] {
            assert!(!manifest.is_compatible(&fabric_target(preview, "0.16.9")), "{preview}");
        }
        for tagged in ["0.16.9-beta.1", "0.16.9+custom"] {
            assert!(!manifest.is_compatible(&fabric_target("26.3", tagged)), "{tagged}");
        }
    }
    for (game, loader) in [("26.3-pre1", "0.16.9"), (">=26.3+custom", "0.16.9"),
        ("26.3", "0.16.9-beta.1"), ("26.3", ">=0.16.9+custom")] {
        let mut manifest = range_manifest(&[game], &[loader]);
        manifest.loader = "fabric".into();
        assert!(manifest.validate(u64::MAX).is_err());
        assert!(!manifest.is_compatible(&fabric_target("26.3", "0.16.9")));
    }
    let mut forge = range_manifest(&["1.20.1"], &["47.3.0"]);
    forge.loader = "forge".into();
    assert!(!forge.is_compatible(&BridgeCompatibility { loader: ModLoaderType::Forge, ..target("1.20.1", "47.3.0-beta") }));
}

#[test]
fn neoforge_bridge_pin_distinguishes_alpha_beta_and_release() {
    let beta = range_manifest(&["26.1"], &["26.1.0.19-beta"]);
    assert!(beta.is_compatible(&target("26.1", "26.1.0.19-beta")));
    for other in ["26.1.0.19-alpha", "26.1.0.19", "26.1.0.19-experimental"] {
        assert!(!beta.is_compatible(&target("26.1", other)), "{other}");
    }
    let snapshot = range_manifest(&["26.1"], &["26.1.0.0-alpha.1+snapshot-1"]);
    assert!(snapshot.is_compatible(&target("26.1", "26.1.0.0-alpha.1+snapshot-1")));
    assert!(!snapshot.is_compatible(&target("26.1", "26.1.0.0-alpha.1+snapshot-2")));
    assert!(!snapshot.is_compatible(&target("26.1", "26.1.0.0-alpha.2+snapshot-1")));
    let prereleases = range_manifest(&["26.1"], &[">=26.1.0.19-alpha <26.1.0.19"]);
    assert!(prereleases.is_compatible(&target("26.1", "26.1.0.19-beta")));
    assert!(!prereleases.is_compatible(&target("26.1", "26.1.0.19")));
}

#[test]
fn comparator_ranges_match_dotted_targets() {
    let manifest = range_manifest(&[">=1.20.0"], &[">=0.14.0"]);
    assert!(manifest.validate(u64::MAX).is_ok());
    for mc in ["1.20.0", "1.20.1", "1.20.4", "1.21.1"] {
        assert!(manifest.is_compatible(&target(mc, "0.15.7")), "{mc}");
    }
    assert!(!manifest.is_compatible(&target("1.19.4", "0.15.7")));
    // A missing segment counts as zero, so 1.20.0 satisfies >=1.20 and >=1.20.0.
    assert!(manifest.is_compatible(&target("1.20", "0.14")));
    // The loader range is evaluated independently of the MC range.
    assert!(!manifest.is_compatible(&target("1.20.4", "0.13.9")));
}

#[test]
fn comparator_conjunction_bounds_both_ends() {
    let manifest = range_manifest(&[">=1.20.0 <1.22.0"], &[">=0.14.0"]);
    assert!(manifest.validate(u64::MAX).is_ok());
    assert!(manifest.is_compatible(&target("1.20.0", "0.15.7")));
    assert!(manifest.is_compatible(&target("1.21.1", "0.15.7")));
    assert!(!manifest.is_compatible(&target("1.22.0", "0.15.7")));
    assert!(!manifest.is_compatible(&target("1.19.9", "0.15.7")));
}

#[test]
fn java_major_is_forward_compatible() {
    // A Java-17-compiled bridge runs on Java 17 and any newer JVM, but never on an
    // older one (a Java-8-only 1.12.2 server must reject it).
    let manifest = range_manifest(&[">=1.20.0"], &[">=0.14.0"]);
    for java in [17, 21, 25] {
        let mut t = target("26.3", "0.20.1");
        t.java_major = java;
        assert!(manifest.is_compatible(&t), "java {java}");
    }
    let mut old = target("1.12.2", "0.14.0");
    old.java_major = 8;
    assert!(!manifest.is_compatible(&old));
}

#[test]
fn java25_neoforge_manifests_validate_without_matching_older_jvms_or_other_releases() {
    for (mc, neo) in [("26.1.2", "26.1.2.127"), ("26.3", "26.3.0.113")] {
        let mut manifest = range_manifest(&[mc], &[neo]);
        manifest.java_major = 25;
        manifest.validate(u64::MAX).unwrap();
        let mut runtime = target(mc, neo);
        runtime.java_major = 25;
        assert!(manifest.is_compatible(&runtime));
        runtime.java_major = 21;
        assert!(!manifest.is_compatible(&runtime));
        runtime.java_major = 25;
        runtime.mc_version = "26.4".into();
        assert!(!manifest.is_compatible(&runtime));
        manifest.java_major = 26;
        assert!(manifest.validate(u64::MAX).is_err());
    }
}

#[test]
fn exact_entry_requires_equality() {
    let manifest = range_manifest(&["1.20.4"], &["20.4.237"]);
    assert!(manifest.validate(u64::MAX).is_ok());
    assert!(manifest.is_compatible(&target("1.20.4", "20.4.237")));
    // Equivalent dotted equality: a trailing zero still matches.
    assert!(manifest.is_compatible(&target("1.20.4.0", "20.4.237")));
    assert!(!manifest.is_compatible(&target("1.20.5", "20.4.237")));
    assert!(!manifest.is_compatible(&target("1.20.4", "20.4.238")));
}

#[test]
fn malformed_version_expressions_are_rejected_by_validate() {
    for bad in [
        ">=",
        "1.20.x",
        ">=1.20 || <1.19",
        ">= 1.20",
        "",
        "*",
        "1..20",
        ">=1.20.0 <",
        "abc",
        "1. 20",
        "1.20-",
        "1.20+",
        "v",
        "-1.20",
    ] {
        let manifest = range_manifest(&[bad], &["20.4.237"]);
        assert!(manifest.validate(u64::MAX).is_err(), "accepted {bad:?}");
    }
    // A valid conjunction still passes validation.
    assert!(range_manifest(&[">=1.20.0 <1.22.0"], &["20.4.237"])
        .validate(u64::MAX)
        .is_ok());
}

#[test]
fn select_preferred_orders_range_compatible_manifests() {
    let dir = tempfile::tempdir().unwrap();
    let manager =
        BridgeArtifactManager::new(BridgeArtifactConfig::new(dir.path().join("cas"))).unwrap();
    let target = target("1.20.4", "20.4.237");
    let import = |artifact_id: &str, bridge_version: &str, mc: &str, loader: &str| {
        let bytes = jar(bridge_version);
        let manifest = BridgeArtifactManifest {
            schema: 1,
            artifact_id: artifact_id.into(),
            bridge_version: bridge_version.into(),
            protocol: 1,
            loader: "neoforge".into(),
            mc_versions: vec![mc.into()],
            loader_versions: vec![loader.into()],
            java_major: 17,
            sha256: format!("{:x}", Sha256::digest(&bytes)),
            size: bytes.len() as u64,
            file: format!("{artifact_id}.jar"),
        };
        let manifest_path = dir.path().join(format!("{artifact_id}.manifest.json"));
        let jar_path = dir.path().join(format!("{artifact_id}.jar"));
        fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        fs::write(&jar_path, bytes).unwrap();
        manager.import(&manifest_path, &jar_path).unwrap();
    };
    // Both ranges cover the target; the third manifest does not.
    import("bridge-1", "0.1.0", ">=1.20.0 <1.22.0", ">=20.4.0");
    import("bridge-2", "0.2.0", ">=1.20.0", ">=0.14.0");
    import("bridge-9", "9.9.9", "<1.19.0", ">=0.14.0");
    // Newest bridge_version among the range-compatible manifests wins.
    assert_eq!(
        manager.select_preferred(&target).unwrap().artifact_id,
        "bridge-2"
    );
    // The exact selector still rejects two compatible manifests as ambiguous.
    assert!(matches!(
        manager.select(&target),
        Err(BridgeArtifactError::Conflict(_))
    ));
}

/// Write a manifest and its jar, then import them. `bridge_version` must match
/// the identity embedded in `bytes`, exactly like a real import.
fn write_and_import(
    manager: &BridgeArtifactManager,
    dir: &Path,
    artifact_id: &str,
    bridge_version: &str,
    loader: &str,
    bytes: &[u8],
) -> BridgeArtifactManifest {
    let manifest = BridgeArtifactManifest {
        schema: 1,
        artifact_id: artifact_id.into(),
        bridge_version: bridge_version.into(),
        protocol: 1,
        loader: loader.into(),
        mc_versions: vec!["1.20.4".into()],
        loader_versions: vec!["20.4.237".into()],
        java_major: 17,
        sha256: format!("{:x}", Sha256::digest(bytes)),
        size: bytes.len() as u64,
        file: format!("{artifact_id}.jar"),
    };
    let manifest_path = dir.join(format!("{artifact_id}.manifest.json"));
    let jar_path = dir.join(&manifest.file);
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    fs::write(&jar_path, bytes).unwrap();
    manager.import(&manifest_path, &jar_path).unwrap();
    manifest
}

#[test]
fn list_returns_imported_manifests_sorted_by_loader_then_newest_version() {
    let dir = tempfile::tempdir().unwrap();
    let manager =
        BridgeArtifactManager::new(BridgeArtifactConfig::new(dir.path().join("cas"))).unwrap();
    write_and_import(&manager, dir.path(), "forge-old", "0.1.0", "forge", &jar("0.1.0"));
    write_and_import(&manager, dir.path(), "neo-new", "0.2.0", "neoforge", &jar("0.2.0"));
    write_and_import(&manager, dir.path(), "neo-old", "0.1.0", "neoforge", &jar("0.1.0"));
    let ids: Vec<_> = manager
        .list()
        .unwrap()
        .into_iter()
        .map(|manifest| manifest.artifact_id)
        .collect();
    // loader ascending, then descending bridge_version, then artifact_id.
    assert_eq!(ids, vec!["forge-old", "neo-new", "neo-old"]);
}

#[test]
fn list_skips_a_corrupt_manifest_without_failing() {
    let dir = tempfile::tempdir().unwrap();
    let manager =
        BridgeArtifactManager::new(BridgeArtifactConfig::new(dir.path().join("cas"))).unwrap();
    write_and_import(&manager, dir.path(), "bridge-1", "0.1.0", "neoforge", &jar("0.1.0"));
    let manifests = manager.config.store_dir.join("manifests");
    fs::write(manifests.join("corrupt.json"), b"{ not json").unwrap();
    fs::write(manifests.join("oversized.json"), vec![b' '; MAX_MANIFEST as usize + 1]).unwrap();
    let ids: Vec<_> = manager
        .list()
        .unwrap()
        .into_iter()
        .map(|manifest| manifest.artifact_id)
        .collect();
    assert_eq!(ids, vec!["bridge-1"]);
}

#[test]
fn remove_deletes_manifest_and_unreferenced_cas_object() {
    let dir = tempfile::tempdir().unwrap();
    let manager =
        BridgeArtifactManager::new(BridgeArtifactConfig::new(dir.path().join("cas"))).unwrap();
    let manifest =
        write_and_import(&manager, dir.path(), "bridge-1", "0.1.0", "neoforge", &jar("0.1.0"));
    let object = manager.object_path(&manifest.sha256);
    let manifest_path = manager.manifest_path("bridge-1").unwrap();
    assert!(object.exists() && manifest_path.exists());
    assert!(manager.remove("bridge-1").unwrap());
    assert!(!manifest_path.exists());
    assert!(!object.exists(), "the last reference must drop the CAS object");
    // Idempotent: the second removal reports "nothing was there".
    assert!(!manager.remove("bridge-1").unwrap());
}

#[test]
fn remove_keeps_cas_object_still_referenced_by_another_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let manager =
        BridgeArtifactManager::new(BridgeArtifactConfig::new(dir.path().join("cas"))).unwrap();
    let bytes = jar("0.1.0");
    let first = write_and_import(&manager, dir.path(), "bridge-a", "0.1.0", "neoforge", &bytes);
    let second = write_and_import(&manager, dir.path(), "bridge-b", "0.1.0", "neoforge", &bytes);
    assert_eq!(first.sha256, second.sha256);
    let object = manager.object_path(&first.sha256);
    assert!(manager.remove("bridge-a").unwrap());
    assert!(!manager.manifest_path("bridge-a").unwrap().exists());
    assert!(
        object.exists(),
        "the shared CAS object must survive while bridge-b still references it"
    );
    // The final reference removes it.
    assert!(manager.remove("bridge-b").unwrap());
    assert!(!object.exists());
}

#[test]
fn remove_rejects_unsafe_artifact_ids() {
    let dir = tempfile::tempdir().unwrap();
    let manager =
        BridgeArtifactManager::new(BridgeArtifactConfig::new(dir.path().join("cas"))).unwrap();
    for bad in ["", ".", "..", "../escape", "a/b", "a\\b", "a b"] {
        assert!(
            matches!(manager.remove(bad), Err(BridgeArtifactError::Invalid(_))),
            "accepted unsafe id {bad:?}"
        );
    }
    assert_eq!(
        fs::read_dir(manager.config.store_dir.join("manifests"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn optimistic_evidence_ranks_below_direct_never_overwrites_direct_and_supports_legacy_db() {
    let f = Fixture::new();
    let older = BridgeArtifactManifest {
        schema: 4,
        artifact_id: "bridge-old".into(),
        bridge_version: "0.1.0".into(),
        loader_versions: vec!["*".into()],
        ..f.manifest.clone()
    };
    let old_bytes = jar("0.1.0");
    let older = BridgeArtifactManifest {
        sha256: format!("{:x}", Sha256::digest(&old_bytes)),
        size: old_bytes.len() as u64,
        ..older
    };
    f.rewrite_manifest(&older);
    fs::write(&f.jar_path, &old_bytes).unwrap();
    f.import();

    let new_bytes = jar("0.2.0");
    let newer = BridgeArtifactManifest {
        schema: 4,
        artifact_id: "bridge-new".into(),
        bridge_version: "0.2.0".into(),
        sha256: format!("{:x}", Sha256::digest(&new_bytes)),
        size: new_bytes.len() as u64,
        loader_versions: vec!["*".into()],
        ..f.manifest.clone()
    };
    f.rewrite_manifest(&newer);
    fs::write(&f.jar_path, &new_bytes).unwrap();
    f.import();

    let store = &f.manager;
    // Direct fail on 20.4.238 for bridge-new must NEVER be overwritten by optimistic pass.
    let mid_fail = VerifiedTarget::direct("1.20.4", "neoforge", "20.4.238");
    let mid_ok = VerifiedTarget::direct("1.20.4", "neoforge", "20.4.239");
    store
        .record_evidence(&newer.artifact_id, &newer.sha256, &mid_fail, false)
        .unwrap();
    assert!(store
        .has_direct_evidence(&newer.artifact_id, &newer.sha256, "1.20.4", "neoforge", "20.4.238")
        .unwrap());
    assert!(!store
        .has_direct_evidence(&newer.artifact_id, &newer.sha256, "1.20.4", "neoforge", "20.4.239")
        .unwrap());

    let inserted = store
        .record_optimistic_evidence(
            &newer.artifact_id,
            &newer.sha256,
            &[mid_fail.clone(), mid_ok.clone()],
            "20.4.237",
            "20.4.240",
        )
        .unwrap();
    assert_eq!(inserted, 1, "direct failure must block optimistic overwrite");

    // On 20.4.239, bridge-new is optimistically verified and selectable automatically.
    let t239 = BridgeCompatibility {
        loader_version: "20.4.239".into(),
        ..f.target.clone()
    };
    let ranked = store.ranked_files(&t239).unwrap();
    assert_eq!(ranked[0].manifest.artifact_id, "bridge-new");
    assert!(!ranked[0].verified);
    assert!(ranked[0].optimistic_verified);
    assert_eq!(ranked[0].basis, "optimistic_verified");
    assert_eq!(ranked[0].verification_kind, Some(EvidenceKind::Optimistic));
    assert_eq!(
        ranked[0].optimistic_bounds,
        Some(OptimisticBounds {
            low: "20.4.237".into(),
            high: "20.4.240".into()
        })
    );
    assert_eq!(store.select_preferred(&t239).unwrap().artifact_id, "bridge-new");
    // Optimistic pass does NOT count as direct_verified_artifact.
    assert_eq!(
        store.direct_verified_artifact("1.20.4", "neoforge", "20.4.239").unwrap(),
        None
    );

    // Direct verification on bridge-old outranks optimistic bridge-new!
    store
        .record_evidence(&older.artifact_id, &older.sha256, &mid_ok, true)
        .unwrap();
    let ranked = store.ranked_files(&t239).unwrap();
    assert_eq!(ranked[0].manifest.artifact_id, "bridge-old");
    assert!(ranked[0].verified);
    assert!(!ranked[0].optimistic_verified);
    assert_eq!(ranked[0].basis, "verified");
    assert_eq!(
        store.direct_verified_artifact("1.20.4", "neoforge", "20.4.239").unwrap(),
        Some((older.artifact_id.clone(), older.sha256.clone()))
    );

    // catalog_links_with_kind distinguishes direct vs optimistic; legacy catalog_links returns only direct.
    let pins: std::collections::HashSet<(String, String)> = [
        (older.artifact_id.clone(), older.sha256.clone()),
        (newer.artifact_id.clone(), newer.sha256.clone()),
    ]
    .into_iter()
    .collect();
    let links_with_kind = store.catalog_links_with_kind(&pins).unwrap();
    let entries = &links_with_kind[&("1.20.4".into(), "neoforge".into(), "20.4.239".into())];
    assert!(entries.iter().any(|e| e.artifact_id == "bridge-old" && e.kind == EvidenceKind::Direct));
    assert!(entries.iter().any(|e| e.artifact_id == "bridge-new"
        && e.kind == EvidenceKind::Optimistic
        && e.optimistic_bounds.as_ref().map(|b| (&b.low[..], &b.high[..])) == Some(("20.4.237", "20.4.240"))));
    let direct_only = store.catalog_links(&pins).unwrap();
    assert_eq!(direct_only.len(), 1);
    assert_eq!(direct_only[0].1, "bridge-old");

    // verified_targets carries verification_kind + optimistic_bounds.
    let new_targets = store.verified_targets(&newer).unwrap();
    assert_eq!(new_targets.len(), 1);
    assert_eq!(new_targets[0].verification_kind, EvidenceKind::Optimistic);
    assert_eq!(
        new_targets[0].optimistic_bounds,
        Some(OptimisticBounds {
            low: "20.4.237".into(),
            high: "20.4.240".into()
        })
    );

    // Promoting optimistic -> direct supersedes optimistic cleanly.
    store
        .record_evidence(&newer.artifact_id, &newer.sha256, &mid_ok, true)
        .unwrap();
    let promoted = store.verified_targets(&newer).unwrap();
    assert_eq!(promoted[0].verification_kind, EvidenceKind::Direct);
    assert_eq!(promoted[0].optimistic_bounds, None);

    // Legacy DB without kind/source_low/source_high columns still reads cleanly as Direct.
    let legacy_dir = tempfile::tempdir().unwrap();
    let legacy_store =
        BridgeArtifactManager::new(BridgeArtifactConfig::new(legacy_dir.path().join("cas"))).unwrap();
    let m_path = legacy_dir.path().join("m.json");
    let j_path = legacy_dir.path().join(&older.file);
    fs::write(&m_path, serde_json::to_vec(&older).unwrap()).unwrap();
    fs::write(&j_path, &old_bytes).unwrap();
    legacy_store.import(&m_path, &j_path).unwrap();
    let db = rusqlite::Connection::open(legacy_store.config.store_dir.join("compatibility.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TABLE evidence(id TEXT NOT NULL, sha TEXT NOT NULL, mc TEXT NOT NULL, loader TEXT NOT NULL, build TEXT NOT NULL, criteria TEXT NOT NULL, passed INTEGER NOT NULL, PRIMARY KEY(id,sha,mc,loader,build));"
    ).unwrap();
    let crit = crate::bridge::validation_capabilities::catalog()
        .iter()
        .map(|c| format!("{}:{}", c.id, c.revision))
        .collect::<Vec<_>>()
        .join(";");
    db.execute(
        "INSERT INTO evidence VALUES(?,?,?,?,?,?,1)",
        rusqlite::params![&older.artifact_id, &older.sha256, "1.20.4", "neoforge", "20.4.237", crit],
    ).unwrap();
    drop(db);
    let legacy_targets = legacy_store.verified_targets(&older).unwrap();
    assert_eq!(legacy_targets.len(), 1);
    assert_eq!(legacy_targets[0].verification_kind, EvidenceKind::Direct);
    assert_eq!(
        legacy_store.direct_verified_artifact("1.20.4", "neoforge", "20.4.237").unwrap(),
        Some((older.artifact_id.clone(), older.sha256.clone()))
    );
}
