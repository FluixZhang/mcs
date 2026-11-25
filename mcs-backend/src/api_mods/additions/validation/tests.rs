//! Real in-memory ZIP fixtures written to independent temporary JAR paths.
//! Run by the parent with: cargo test --lib api_mods::additions::validation::tests
use super::*;
use crate::mod_scanner::{Enrichment, ModHashes};
use serde_json::{json, Value};
use std::io::{Cursor, Write};

#[test]
fn upload_and_publisher_accept_the_same_safe_names_as_the_resolver() {
    for name in ["模组 [NeoForge] 1.21.1.jar", "mod name (release)+1.jar", "normal.jar"] {
        assert!(validate_mod_file_name(name).is_ok(), "{name}");
    }
    for name in ["../escape.jar", "nested/mod.jar", "nested\\mod.jar", ".hidden.jar", "bad\nname.jar", "bad\0name.jar", "not-a-mod.zip"] {
        assert!(validate_mod_file_name(name).is_err(), "{name:?}");
    }
}

fn env() -> ValidationEnvironment<'static> {
    ValidationEnvironment { mc_version: "1.20.1", loader: Some(ModLoaderType::Fabric) }
}
fn jar(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        writer.start_file(*name, zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}
fn fabric(value: Value) -> Vec<u8> { jar(&[("fabric.mod.json", serde_json::to_vec(&value).unwrap())]) }
struct SavedJar {
    file: tempfile::NamedTempFile,
    _directory: tempfile::TempDir,
}
impl SavedJar {
    fn path(&self) -> &Path { self.file.path() }
}
fn saved(bytes: &[u8]) -> SavedJar {
    let directory = tempfile::tempdir().unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut file = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
    file.write_all(bytes).unwrap(); file.flush().unwrap();
    SavedJar { file, _directory: directory }
}
fn batch(bytes: &[(&str, Vec<u8>)], environment: ValidationEnvironment<'_>, installed: &[CachedFile]) -> Vec<ArtifactValidation> {
    let files: Vec<_> = bytes.iter().map(|(_, bytes)| saved(bytes)).collect();
    let inputs: Vec<_> = bytes.iter().zip(&files).map(|((name, _), file)| JarArtifact { path: file.path(), file_name: name }).collect();
    validate_jar_batch(&inputs, environment, installed).unwrap()
}
fn single(value: Value) -> ArtifactValidation {
    batch(&[("candidate.jar", fabric(value))], env(), &[]).remove(0)
}
fn cached(bytes: Vec<u8>, enabled: bool) -> CachedFile {
    let result = batch(&[("provider.jar", bytes)], env(), &[]).remove(0);
    assert!(result.blockers.is_empty(), "{:?}", result.blockers);
    CachedFile {
        file: if enabled { "provider.jar" } else { "provider.jar.disabled" }.into(),
        enabled_name: "provider.jar".into(), enabled, platform: false, size: result.size_bytes,
        mtime_ns: 0, ctime_ns: None, inode: None,
        hashes: ModHashes { sha1: result.sha1, sha512: result.sha512, ..Default::default() },
        metadata: result.metadata, provided: result.provided, enrichment: Enrichment::default(),
        is_bridge: false, missing_ms: None, first_seen_ms: 0, last_seen_ms: 0,
        parser_version: crate::mod_scanner::PARSER_VERSION, last_generation: 1,
    }
}
fn has_risk(result: &ArtifactValidation, code: &str) -> bool { result.needed_risk_codes.iter().any(|c| c == code) }
fn nested(child: Value) -> Vec<u8> {
    jar(&[
        ("fabric.mod.json", serde_json::to_vec(&json!({"schemaVersion":1,"id":"bundle","version":"99.0.0","jars":[{"file":"lib/child.jar"}]})).unwrap()),
        ("lib/child.jar", fabric(child)),
    ])
}

#[test]
fn descriptor_must_match_loader_but_local_dependency_sections_are_ignored() {
    let wrong = ValidationEnvironment { loader: Some(ModLoaderType::NeoForge), ..env() };
    let result = batch(&[("candidate.jar", fabric(json!({"id":"consumer","version":"1"})))], wrong, &[]).remove(0);
    assert!(result.blockers.iter().any(|b| b.contains("Loader")));
    let bundle = nested(json!({"id":"child","version":"1","breaks":{"target":"*"},"depends":{"absent":"*"}}));
    let results = batch(&[("bundle.jar", bundle), ("target.jar", fabric(json!({"id":"target","version":"1","depends":{"unknown":42}})))], env(), &[]);
    assert!(results.iter().all(|r| r.ensure_publishable(&[]).is_ok()), "{results:?}");
}

#[test]
fn client_only_still_requires_specific_preconfirmation_when_local_dependencies_are_ignored() {
    let client = fabric(json!({"id":"client_mod","version":"1","environment":"client"}));
    let results = batch(&[("client.jar", client), ("consumer.jar", fabric(json!({"id":"consumer","version":"1","depends":{"client_mod":"*"}})))], env(), &[]);
    assert!(has_risk(&results[0], "client_only_environment"));
    assert!(results[0].ensure_publishable(&[]).is_err());
    assert!(results[0].ensure_publishable(&["client_only_environment".into()]).is_ok());
    assert!(results[1].ensure_publishable(&[]).is_ok());
}

#[test]
fn missing_declared_nested_jar_blocks_instead_of_claiming_complete() {
    let result = single(json!({"id":"bundle","version":"1","jars":[{"file":"missing.jar"}]}));
    assert!(!result.blockers.is_empty());
    assert!(result.provided.is_empty());
}

#[test]
fn distinct_filenames_can_share_content_or_id_but_logical_names_cannot_collide() {
    let a = fabric(json!({"id":"same_id","version":"1"}));
    let b = fabric(json!({"id":"same_id","version":"2"}));
    let results = batch(&[("one.jar", a.clone()), ("two.jar", b)], env(), &[]);
    assert!(results.iter().all(|r| r.ensure_publishable(&[]).is_ok()));
    let installed = cached(a.clone(), true);
    let results = batch(&[("copy.jar", a.clone()), ("another-copy.jar", a.clone())], env(), &[installed]);
    assert!(results.iter().all(|r| r.ensure_publishable(&[]).is_ok()));
    let results = batch(&[("one.jar", a.clone()), ("ONE.jar", a.clone())], env(), &[]);
    assert!(results.iter().all(|r| r.blockers.iter().any(|b| b.contains("重复文件名"))));
    let installed = cached(a, false);
    let result = batch(&[("provider.jar", fabric(json!({"id":"new_id","version":"1"})))], env(), &[installed]).remove(0);
    assert!(result.blockers.iter().any(|b| b.contains("停用变体")));
}

#[test]
fn crc_corruption_in_non_metadata_payload_and_declared_nested_jar_is_rejected() {
    let mut bytes = jar(&[("fabric.mod.json", serde_json::to_vec(&json!({"id":"valid","version":"1"})).unwrap()), ("payload.bin", b"ordinary payload".to_vec())]);
    let offset = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap().by_name("payload.bin").unwrap().data_start() as usize;
    bytes[offset] ^= 1;
    let result = batch(&[("bad.jar", bytes)], env(), &[]).remove(0);
    assert!(result.blockers.iter().any(|b| b.contains("CRC")), "{:?}", result.blockers);
    let mut child = jar(&[("fabric.mod.json", serde_json::to_vec(&json!({"id":"child","version":"1"})).unwrap()), ("payload.bin", b"nested payload".to_vec())]);
    let offset = zip::ZipArchive::new(Cursor::new(&child)).unwrap().by_name("payload.bin").unwrap().data_start() as usize;
    child[offset] ^= 1;
    // Outer ZIP has a correct CRC for the already-corrupted nested JAR bytes.
    let outer = jar(&[("fabric.mod.json", serde_json::to_vec(&json!({"id":"bundle","version":"1","jars":[{"file":"child.jar"}]})).unwrap()), ("child.jar", child)]);
    let result = batch(&[("bad.jar", outer)], env(), &[]).remove(0);
    assert!(result.blockers.iter().any(|b| b.contains("CRC")), "{:?}", result.blockers);
}

#[test]
fn metadata_and_file_and_batch_budgets_are_hard_limits() {
    let bytes = jar(&[("fabric.mod.json", vec![b' '; crate::modmeta::MAX_MOD_METADATA_BYTES as usize + 1])]);
    let result = batch(&[("oversized-metadata.jar", bytes)], env(), &[]).remove(0);
    assert!(result.blockers.iter().any(|b| b.contains("元数据")));
    let directory = tempfile::tempdir().unwrap();
    let file = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
    file.as_file().set_len(MAX_SINGLE_FILE_BYTES + 1).unwrap();
    assert!(validate_jar_batch(&[JarArtifact { path: file.path(), file_name: "big.jar" }], env(), &[]).is_err());
    let files: Vec<_> = (0..3).map(|_| { let f = tempfile::NamedTempFile::new_in(directory.path()).unwrap(); f.as_file().set_len(180 * 1024 * 1024).unwrap(); f }).collect();
    let names = ["one.jar", "two.jar", "three.jar"];
    let inputs: Vec<_> = files.iter().zip(names).map(|(f, name)| JarArtifact { path: f.path(), file_name: name }).collect();
    assert!(validate_jar_batch(&inputs, env(), &[]).unwrap_err().contains("512"));
}

#[test]
fn legacy_plan_strings_are_not_dependency_evidence() {
    let file = saved(&fabric(json!({"id":"consumer","version":"1","depends":{"target":"*"}})));
    let result = validate_jar_file(file.path(), "consumer.jar", "1.20.1", Some(ModLoaderType::Fabric), &[], &["target".into(), "target.jar".into()]).unwrap();
    // Preserve the entire legacy projection, not just its missing-dependency field.
    let expected = validate_jar_batch(&[JarArtifact { path: file.path(), file_name: "consumer.jar" }],
        env(), &[]).unwrap().remove(0);
    assert_eq!(result.file_name, "consumer.jar");
    assert_eq!(result.mod_id, "consumer");
    assert_eq!(result.name, expected.metadata.name.unwrap_or_else(|| "consumer".into()));
    assert_eq!(result.version, expected.metadata.version);
    assert_eq!(result.sha1, expected.sha1);
    assert_eq!(result.sha512, expected.sha512);
    assert!(!result.is_client_only);
    let mut expected_conflicts = expected.blockers;
    for risk in &expected.risks {
        if risk.code != "client_only_environment" {
            expected_conflicts.push(format!("旧上传接口无法确认此风险: {}", risk.message));
        }
    }
    assert_eq!(result.conflicts, expected_conflicts);
    assert_eq!(result.issues, expected.risks.iter().map(|risk| risk.message.clone()).collect::<Vec<_>>());
    assert_eq!(result.risks, expected.risks);
    assert_eq!(result.needed_risk_codes, expected.needed_risk_codes);
}

#[test]
fn language_declarations_do_not_gate_publication() {
    for (loader, descriptor) in [(ModLoaderType::Forge, "META-INF/mods.toml"), (ModLoaderType::NeoForge, "META-INF/neoforge.mods.toml")] {
        for declaration in ["modLoader=42", "modLoader=\"custom\"", "modLoader=\"javafml\"\nloaderVersion=\"[99,)\""] {
            let text = format!("{declaration}\n[[mods]]\nmodId=\"consumer\"\nversion=\"1\"\n");
            let result = batch(&[("consumer.jar", jar(&[(descriptor, text.into_bytes())]))],
                ValidationEnvironment { loader: Some(loader), ..env() }, &[]).remove(0);
            assert!(result.ensure_publishable(&[]).is_ok(), "{result:?}");
        }
    }
}
#[test]
fn duplicate_central_directory_names_are_rejected_before_zip_indexing() {
    let mut bytes = jar(&[("fabric.mod.json", serde_json::to_vec(&json!({"id":"valid","version":"1"})).unwrap()),
        ("a.bin", b"a".to_vec()), ("b.bin", b"b".to_vec())]);
    // Change both central and local names without altering byte lengths. A ZIP
    // reader that deduplicates its index must not hide the earlier member.
    let positions: Vec<_> = bytes.windows(5).enumerate().filter_map(|(i, name)| (name == b"b.bin").then_some(i)).collect();
    assert_eq!(positions.len(), 2);
    for position in positions { bytes[position] = b'a'; }
    let result = batch(&[("duplicate.jar", bytes)], env(), &[]).remove(0);
    assert!(result.blockers.iter().any(|b| b.contains("重名")), "{:?}", result);
}

#[test]
fn symlink_input_is_rejected_without_following_it() {
    #[cfg(unix)] {
        let dir = tempfile::tempdir().unwrap();
        let file = saved(&fabric(json!({"id":"target","version":"1"})));
        let link = dir.path().join("link.jar");
        std::os::unix::fs::symlink(file.path(), &link).unwrap();
        assert!(validate_jar_batch(&[JarArtifact { path: &link, file_name: "link.jar" }], env(), &[]).is_err());
    }
}

#[test]
fn forge_dependency_tables_are_ignored_without_bypassing_filename_checks() {
    for (loader, descriptor) in [(ModLoaderType::Forge, "META-INF/mods.toml"),
        (ModLoaderType::NeoForge, "META-INF/neoforge.mods.toml")] {
        let text = br#"modLoader="javafml"
loaderVersion="[2,)"
[[mods]]
modId="consumer"
version="1"
[dependencies]
consumer=42
"#.to_vec();
        let bytes = jar(&[(descriptor, text)]);
        let environment = ValidationEnvironment { loader: Some(loader), ..env() };
        let result = batch(&[("consumer.jar", bytes.clone())], environment, &[]).remove(0);
        assert!(result.ensure_publishable(&[]).is_ok(), "{loader:?}: {result:?}");
        assert!(result.metadata.server_dependencies.is_none());
        assert!(result.metadata.depends.is_empty());
        let old = CachedFile { file: "consumer.jar.disabled".into(), enabled: false,
            ..cached(fabric(json!({"id":"old","version":"1"})), true) };
        let result = batch(&[("consumer.jar", bytes.clone())], environment, &[old]).remove(0);
        assert!(result.blockers.iter().any(|b| b.contains("停用变体")));
    }
}

#[test]
fn legacy_minecraft_version_still_blocks_without_resolving_legacy_dependencies() {
    let bytes = jar(&[("mcmod.info", serde_json::to_vec(&json!([{"modid":"legacy", "name":"Legacy", "version":"1", "mcversion":"1.7.10", "dependencies":["missing"]}])).unwrap())]);
    let result = batch(&[("legacy.jar", bytes)], ValidationEnvironment { loader: Some(ModLoaderType::Forge), ..env() }, &[]).remove(0);
    assert!(result.blockers.iter().any(|b| b.contains("Minecraft") && b.contains("1.7.10")), "{result:?}");
    assert!(!result.needed_risk_codes.iter().any(|code| code.contains("dependency")));
}
