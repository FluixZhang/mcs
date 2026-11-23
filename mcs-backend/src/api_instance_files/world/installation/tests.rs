use super::*;
use std::{fs::{self, File}, io::Write, path::Path};
use ModLoaderType::{Fabric, NeoForge};

fn jar(path: &Path, entries: &[(&str, &[u8])]) {
    let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
    for (name, data) in entries {
        zip.start_file(*name, zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();
}
fn mod_jar(path: &Path, loader: ModLoaderType, id: &str) {
    match loader {
        Fabric => jar(path, &[("fabric.mod.json", serde_json::json!({"id":id,"version":"1","schemaVersion":1}).to_string().as_bytes())]),
        NeoForge => jar(path, &[("META-INF/neoforge.mods.toml", format!("[[mods]]\nmodId = {id:?}\nversion = \"1\"\n").as_bytes())]),
        _ => unreachable!(),
    }
}
fn fixture() -> (tempfile::TempDir, Root) {
    let dir = tempfile::tempdir().unwrap();
    let root = Root::new(File::open(dir.path()).unwrap()).unwrap();
    (dir, root)
}

#[test]
fn both_loaders_distinguish_absent_disabled_and_enabled_by_identity() {
    for loader in [Fabric, NeoForge] {
        let (dir, root) = fixture();
        assert_eq!(scan(&root, Some(loader)), Installation::known(false, false));
        let mods = dir.path().join("mods");
        fs::create_dir(&mods).unwrap();
        // Publication and filenames alone are never installation evidence.
        fs::create_dir_all(dir.path().join("squaremap/web/tiles")).unwrap();
        mod_jar(&mods.join("squaremap.jar"), loader, "unrelated");
        assert_eq!(scan(&root, Some(loader)), Installation::known(false, false));
        for suffix in [".disabled", ".client-only-disabled"] {
            let disabled = mods.join(format!("renamed.jar{suffix}"));
            mod_jar(&disabled, loader, "squaremap");
            assert_eq!(scan(&root, Some(loader)), Installation::known(true, false));
            fs::write(mods.join("broken.jar"), "not zip").unwrap();
            assert_eq!(scan(&root, Some(loader)), Installation::unknown(Some(true)));
            mod_jar(&mods.join("manual.jar"), loader, "squaremap");
            assert_eq!(scan(&root, Some(loader)), Installation::known(true, true));
            fs::remove_file(mods.join("manual.jar")).unwrap();
            fs::remove_file(mods.join("broken.jar")).unwrap();
            fs::remove_file(disabled).unwrap();
        }
    }
}

#[test]
fn unsupported_loaders_and_unreadable_candidates_are_unknown() {
    let (dir, root) = fixture();
    for loader in [None, Some(ModLoaderType::Forge), Some(ModLoaderType::Quilt)] {
        assert_eq!(scan(&root, loader), Installation::unknown(None));
    }
    fs::write(dir.path().join("mods"), "not a directory").unwrap();
    assert_eq!(scan(&root, Some(Fabric)), Installation::unknown(None));
    fs::remove_file(dir.path().join("mods")).unwrap();
    fs::create_dir(dir.path().join("mods")).unwrap();
    for name in ["broken.jar", "broken.jar.disabled", "broken.jar.client-only-disabled"] {
        fs::write(dir.path().join("mods").join(name), "not zip").unwrap();
        for loader in [Fabric, NeoForge] {
            assert_eq!(scan(&root, Some(loader)), Installation::unknown(None));
        }
        fs::remove_file(dir.path().join("mods").join(name)).unwrap();
    }
}

#[test]
fn malformed_and_oversized_descriptors_never_mean_absent() {
    let (dir, root) = fixture();
    fs::create_dir(dir.path().join("mods")).unwrap();
    let path = dir.path().join("mods/manual.jar");
    for (loader, descriptor, invalid) in [
        (Fabric, "fabric.mod.json", vec!["{", "{}", "{\"id\":false}"]),
        (NeoForge, "META-INF/neoforge.mods.toml", vec!["[", "", "mods = []", "[[mods]]\nmodId = false"]),
    ] {
        for data in invalid {
            jar(&path, &[(descriptor, data.as_bytes())]);
            assert_eq!(scan(&root, Some(loader)), Installation::unknown(None));
        }
        jar(&path, &[(descriptor, &vec![b' '; 65537])]);
        assert_eq!(scan(&root, Some(loader)), Installation::unknown(None));
    }
}

#[test]
fn installed_fabric_api_and_neoforge_jarjar_do_not_hide_top_level_absence() {
    let (dir, root) = fixture();
    fs::create_dir(dir.path().join("mods")).unwrap();
    let path = dir.path().join("mods/fabric-api.jar");
    jar(&path, &[
        ("fabric.mod.json", br#"{"schemaVersion":1,"id":"fabric-api","version":"0.116.0+1.21.1","jars":[{"file":"META-INF/jars/fabric-api-base.jar"},{"file":"META-INF/jars/fabric-command-api-v2.jar"}]}"#),
        ("META-INF/jars/fabric-api-base.jar", b"not inspected by top-level scan"),
    ]);
    assert_eq!(scan(&root, Some(Fabric)), Installation::known(false, false));
    mod_jar(&dir.path().join("mods/renamed.jar"), Fabric, "squaremap");
    assert_eq!(scan(&root, Some(Fabric)), Installation::known(true, true));
    fs::remove_file(dir.path().join("mods/renamed.jar")).unwrap();
    jar(&path, &[("META-INF/jarjar/metadata.json", b"{\"jars\":[]}")]);
    assert_eq!(scan(&root, Some(NeoForge)), Installation::known(false, false));
    jar(&path, &[
        ("META-INF/neoforge.mods.toml", b"[[mods]]\nmodId='common_mod'"),
        ("META-INF/jarjar/metadata.json", b"{\"jars\":[{\"path\":\"META-INF/jarjar/library.jar\"}]}"),
    ]);
    assert_eq!(scan(&root, Some(NeoForge)), Installation::known(false, false));
}
#[test]
fn neoforge_legacy_descriptor_multiple_mods_and_precedence() {
    let (dir, root) = fixture();
    fs::create_dir(dir.path().join("mods")).unwrap();
    let path = dir.path().join("mods/renamed.jar");
    let ids = b"[[mods]]\nmodId='other'\n[[mods]]\nmodId='squaremap'\n";
    for name in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        jar(&path, &[(name, ids)]);
        assert_eq!(scan(&root, Some(NeoForge)), Installation::known(true, true));
        assert_eq!(scan(&root, Some(Fabric)), Installation::known(false, false));
    }
    jar(&path, &[("META-INF/neoforge.mods.toml", b"broken"), ("META-INF/mods.toml", ids)]);
    assert_eq!(scan(&root, Some(NeoForge)), Installation::unknown(None));
    jar(&path, &[("META-INF/neoforge.mods.toml", b"[[mods]]\nmodId='other'"), ("META-INF/mods.toml", ids)]);
    assert_eq!(scan(&root, Some(NeoForge)), Installation::known(false, false));
}

#[test]
fn scan_limits_do_not_turn_incomplete_scans_into_absence() {
    let (dir, root) = fixture();
    let mods = dir.path().join("mods");
    fs::create_dir(&mods).unwrap();
    File::create(mods.join("large.jar")).unwrap().set_len(16 * 1024 * 1024 + 1).unwrap();
    assert_eq!(scan(&root, Some(Fabric)), Installation::unknown(None));
    fs::remove_file(mods.join("large.jar")).unwrap();
    for n in 0..1025 {
        fs::write(mods.join(format!("note-{n}")), "").unwrap();
    }
    assert_eq!(scan(&root, Some(Fabric)), Installation::unknown(None));
}

#[test]
fn large_modpack_payloads_are_not_charged_as_metadata_reads() {
    for loader in [Fabric, NeoForge] {
        let (dir, root) = fixture();
        let mods = dir.path().join("mods");
        fs::create_dir(&mods).unwrap();
        for n in 0..300 {
            mod_jar(&mods.join(format!("mod-{n}.jar")), loader, "other");
        }
        let (descriptor, data): (_, &[u8]) = match loader {
            Fabric => ("fabric.mod.json", b"{\"id\":\"other\"}"),
            _ => ("META-INF/neoforge.mods.toml", b"[[mods]]\nmodId='other'"),
        };
        for n in 0..3 {
            jar(&mods.join(format!("large-{n}.jar")), &[
                (descriptor, data),
                ("textures/payload", &vec![0; 20 * 1024 * 1024]),
            ]);
        }
        assert_eq!(scan(&root, Some(loader)), Installation::known(false, false));
        mod_jar(&mods.join("renamed.jar.disabled"), loader, "squaremap");
        assert_eq!(scan(&root, Some(loader)), Installation::known(true, false));
        let squaremap: &[u8] = match loader {
            Fabric => b"{\"id\":\"squaremap\"}",
            _ => b"[[mods]]\nmodId='squaremap'",
        };
        jar(&mods.join("renamed-large.jar"), &[
            (descriptor, squaremap),
            ("textures/payload", &vec![0; 20 * 1024 * 1024]),
        ]);
        assert_eq!(scan(&root, Some(loader)), Installation::known(true, true));
    }
}

#[test]
fn actual_metadata_read_budget_exhaustion_remains_unknown() {
    let (dir, root) = fixture();
    fs::create_dir(dir.path().join("mods")).unwrap();
    mod_jar(&dir.path().join("mods/manual.jar"), Fabric, "squaremap");
    assert_eq!(inspect(&root, "mods/manual.jar", Fabric, &mut 1, Instant::now()), None);
    assert_eq!(inspect(&root, "mods/manual.jar", Fabric, &mut 1_000_000,
        Instant::now() - Duration::from_secs(6)), None);
}

#[test]
fn mutation_guard_rejects_in_place_writes_and_path_replacement() {
    let (dir, root) = fixture();
    fs::create_dir(dir.path().join("mods")).unwrap();
    let path = dir.path().join("mods/manual.jar");
    mod_jar(&path, Fabric, "squaremap");
    let file = root.open("mods/manual.jar").unwrap();
    let before = file.metadata().unwrap();
    assert!(unchanged(&root, "mods/manual.jar", &file, &before).is_some());
    fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"changed").unwrap();
    assert!(unchanged(&root, "mods/manual.jar", &file, &before).is_none());
    let before = file.metadata().unwrap();
    let replacement = dir.path().join("replacement.jar");
    mod_jar(&replacement, Fabric, "squaremap");
    fs::rename(replacement, &path).unwrap();
    assert!(unchanged(&root, "mods/manual.jar", &file, &before).is_none());
}

#[test]
fn linked_candidates_cannot_supply_identity_or_prove_absence() {
    use std::os::unix::fs::symlink;
    let (dir, root) = fixture();
    let mods = dir.path().join("mods");
    fs::create_dir(&mods).unwrap();
    mod_jar(&dir.path().join("outside.jar"), Fabric, "squaremap");
    symlink(dir.path().join("outside.jar"), mods.join("linked.jar")).unwrap();
    assert_eq!(scan(&root, Some(Fabric)), Installation::unknown(None));
    fs::remove_file(mods.join("linked.jar")).unwrap();
    fs::hard_link(dir.path().join("outside.jar"), mods.join("linked.jar")).unwrap();
    assert_eq!(scan(&root, Some(Fabric)), Installation::unknown(None));
    fs::remove_file(mods.join("linked.jar")).unwrap();
    fs::remove_dir(&mods).unwrap();
    symlink(dir.path(), &mods).unwrap();
    assert_eq!(scan(&root, Some(Fabric)), Installation::unknown(None));
}

#[test]
fn snapshot_exposes_installation_contract_independently_of_runtime_and_publication() {
    use crate::{application::StoredInstance, instance::{InstanceMetadata, InstanceState}, installer::types::LaunchSpec};
    for loader in [Fabric, NeoForge] {
        let (dir, root) = fixture();
        let instance = StoredInstance {
            metadata: InstanceMetadata {
                id: "world-status".into(), name: "fixture".into(), mc_version: "1.21.1".into(),
                loader: Some(loader), loader_version: None, instance_dir: dir.path().into(),
                launch_spec: LaunchSpec { working_dir: dir.path().into(), java_path: "java".into(), jvm_args: vec![], env: Default::default() },
                jvm_options: None, state: InstanceState::Stopped, pid: None, modpack_info: None,
                created_at: "fixture".into(), updated_at: "fixture".into(),
            },
            last_error: None, recovery_required: false,
        };
        let mods = dir.path().join("mods");
        fs::create_dir(&mods).unwrap();
        for (state, installed, enabled) in [
            ("absent", Some(false), Some(false)),
            ("disabled", Some(true), Some(false)),
            ("unknown", Some(true), None),
            ("enabled", Some(true), Some(true)),
        ] {
            match state {
                "disabled" => mod_jar(&mods.join("manual.jar.disabled"), loader, "squaremap"),
                "unknown" => fs::write(mods.join("unread.jar"), "not zip").unwrap(),
                "enabled" => mod_jar(&mods.join("manual.jar"), loader, "squaremap"),
                _ => (),
            }
            let view = super::super::status::snapshot(&root, &instance, None);
            assert_eq!(view["installation_state"], state);
            assert_eq!(view["installation_scope"], "top_level_mods");
            assert_eq!(view["installed"], serde_json::json!(installed));
            assert_eq!(view["enabled"], serde_json::json!(enabled));
            assert_eq!(view["squaremap_running"], false);
            assert_eq!(view["data_ready"], false);
            assert_eq!(view["runtime_evidence"], "unknown");
        }
    }
}
