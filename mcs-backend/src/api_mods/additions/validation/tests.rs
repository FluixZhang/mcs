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
    ValidationEnvironment { mc_version: "1.20.1", loader: Some(ModLoaderType::Fabric), loader_version: Some("0.15.11"), java_version: Some("17.0.10"), language_versions: &[], language_providers_ambiguous: false }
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
fn wrong_mc_is_a_blocker_not_a_missing_mod() {
    let result = single(json!({"id":"consumer","version":"1","depends":{"minecraft":">=1.21"}}));
    assert!(result.blockers.iter().any(|b| b.contains("minecraft")));
    assert!(result.missing_server_dependencies.is_empty());
    assert!(result.ensure_publishable(&result.needed_risk_codes).is_err());
}

#[test]
fn wrong_descriptor_loader_and_loader_dependency_are_blocked() {
    let bytes = fabric(json!({"id":"consumer","version":"1"}));
    let wrong = ValidationEnvironment { loader: Some(ModLoaderType::NeoForge), loader_version: Some("21.1.1"), ..env() };
    let result = batch(&[("candidate.jar", bytes)], wrong, &[]).remove(0);
    assert!(result.blockers.iter().any(|b| b.contains("Loader")));
    let result = single(json!({"id":"consumer","version":"1","depends":{"forge":"*"}}));
    assert!(result.blockers.iter().any(|b| b.contains("forge")));
    let result = single(json!({"id":"consumer","version":"1","depends":{"fabricloader":">=0.16"}}));
    assert!(result.blockers.iter().any(|b| b.contains("fabricloader")));
}

#[test]
fn batch_dependency_uses_actual_provider_version_not_filename() {
    for (version, good) in [("1.9.0", false), ("2.1.0", true)] {
        let results = batch(&[
            ("consumer.jar", fabric(json!({"id":"consumer","version":"1","depends":{"actual_provider":">=2 <3"}}))),
            ("unrelated-name.jar", fabric(json!({"id":"actual_provider","version":version}))),
        ], env(), &[]);
        assert_eq!(results[0].blockers.is_empty(), good, "{:?}", results[0]);
        assert!(results[0].missing_server_dependencies.is_empty());
    }
}

#[test]
fn disabled_wrong_loader_and_wrong_mc_installed_providers_do_not_satisfy() {
    let bytes = fabric(json!({"id":"actual_provider","version":"2.1.0"}));
    let consumer = fabric(json!({"id":"consumer","version":"1","depends":{"actual_provider":">=2"}}));
    let enabled = cached(bytes.clone(), true);
    let result = batch(&[("consumer.jar", consumer.clone())], env(), &[enabled.clone()]).remove(0);
    assert!(result.blockers.is_empty() && result.missing_server_dependencies.is_empty());
    let disabled = cached(bytes, false);
    let mut wrong_loader = enabled.clone(); wrong_loader.metadata.descriptor = Some("META-INF/mods.toml".into());
    let mut wrong_mc = enabled; wrong_mc.metadata.mc_range = Some(">=1.21".into());
    for row in [disabled, wrong_loader, wrong_mc] {
        let result = batch(&[("consumer.jar", consumer.clone())], env(), &[row]).remove(0);
        assert!(result.missing_server_dependencies.contains(&"actual_provider".into()), "{:?}", result);
    }
}

#[test]
fn nested_provider_uses_own_version_and_alias_version() {
    let bundle = nested(json!({"id":"child","version":"1.2.0","provides":["alias_child"]}));
    for (range, good) in [(">=1 <2", true), (">=90", false)] {
        let results = batch(&[
            ("bundle.jar", bundle.clone()),
            ("consumer.jar", fabric(json!({"id":"consumer","version":"1","depends":{"alias_child":range}}))),
        ], env(), &[]);
        assert!(results[0].provided.iter().any(|p| p.id == "alias_child" && p.provider_version.as_deref() == Some("1.2.0") && p.depth == 2));
        assert_eq!(results[1].blockers.is_empty(), good, "{:?}", results[1]);
    }
    let installed = cached(bundle, true);
    let result = batch(&[("consumer.jar", fabric(json!({"id":"consumer","version":"1","depends":{"child":">=90"}})))], env(), &[installed]).remove(0);
    assert!(result.blockers.iter().any(|b| b.contains("child")));
    assert!(!has_risk(&result, "installed_nested_breaks_unknown"));
}

#[test]
fn checks_only_forward_root_and_nested_breaks_with_versions() {
    let target = fabric(json!({"id":"target","version":"2.0.0"}));
    for bad in [fabric(json!({"id":"bad","version":"1","breaks":{"target":">=2"}})),
        nested(json!({"id":"child","version":"1","breaks":{"target":">=2"}}))] {
        let results = batch(&[("bad.jar", bad), ("target.jar", target.clone())], env(), &[]);
        assert!(results[0].blockers.iter().any(|b| b.contains("breaks")), "{:?}", results);
    }
    let results = batch(&[("bad.jar", fabric(json!({"id":"bad","version":"1","breaks":{"target":"<2"}}))), ("target.jar", target.clone())], env(), &[]);
    assert!(results[0].blockers.is_empty(), "{:?}", results[0]);
    let installed = cached(fabric(json!({"id":"old_mod","version":"1","breaks":{"target":"[2,3)"}})), true);
    let result = batch(&[("target.jar", target)], env(), &[installed]).remove(0);
    assert!(result.blockers.is_empty(), "{:?}", result.blockers);
    let installed_target = cached(fabric(json!({"id":"target","version":"2.0.0"})), true);
    let result = batch(&[("bad.jar", nested(json!({"id":"child","version":"1","breaks":{"target":">=2"}})))], env(), &[installed_target]).remove(0);
    assert!(result.blockers.iter().any(|b| b.contains("breaks")));
}

#[test]
fn unsupported_constraints_are_unknown_risks_not_guessed_matches() {
    for relation in ["depends", "breaks"] {
        let mut consumer = json!({"id":"consumer","version":"1"});
        consumer[relation] = json!({"target":"this is not a supported predicate"});
        let results = batch(&[("consumer.jar", fabric(consumer)), ("target.jar", fabric(json!({"id":"target","version":"2"})))], env(), &[]);
        let code = if relation == "depends" { "dependency_version_unknown" } else { "breaks_version_unknown" };
        assert!(has_risk(&results[0], code), "{:?}", results[0]);
        assert!(results[0].blockers.is_empty());
        assert!(results[0].ensure_publishable(&[]).is_err());
    }
}

#[test]
fn client_only_cannot_publish_without_specific_preconfirmation_or_satisfy_server_dep() {
    let client = fabric(json!({"id":"client_mod","version":"1","environment":"client"}));
    let results = batch(&[("client.jar", client), ("consumer.jar", fabric(json!({"id":"consumer","version":"1","depends":{"client_mod":"*"}})))], env(), &[]);
    assert!(has_risk(&results[0], "client_only_environment"));
    assert!(results[0].ensure_publishable(&[]).is_err());
    assert!(results[0].ensure_publishable(&["client_only_environment".into()]).is_ok());
    assert!(results[1].missing_server_dependencies.contains(&"client_mod".into()));
}

#[test]
fn java_unknown_is_not_fabricated_as_21_and_known_incompatibility_blocks() {
    let bytes = fabric(json!({"id":"consumer","version":"1","depends":{"java":">=21"}}));
    let result = batch(&[("consumer.jar", bytes.clone())], ValidationEnvironment { java_version: None, ..env() }, &[]).remove(0);
    assert!(has_risk(&result, "java_version_unknown"));
    assert!(result.blockers.is_empty());
    let result = batch(&[("consumer.jar", bytes)], env(), &[]).remove(0);
    assert!(result.blockers.iter().any(|b| b.contains("java")));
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
    let result = validate_jar_file(file.path(), "consumer.jar", "1.20.1", Some(ModLoaderType::Fabric), Some("0.15.11"), &[], &["target".into(), "target.jar".into()]).unwrap();
    assert!(result.missing_server_dependencies.contains(&"target".into()));
    // Preserve the entire legacy projection, not just its missing-dependency field.
    let expected = validate_jar_batch(&[JarArtifact { path: file.path(), file_name: "consumer.jar" }],
        ValidationEnvironment { mc_version: "1.20.1", loader: Some(ModLoaderType::Fabric),
            loader_version: Some("0.15.11"), java_version: None, language_versions: &[],
            language_providers_ambiguous: false }, &[]).unwrap().remove(0);
    assert_eq!(result.file_name, "consumer.jar");
    assert_eq!(result.mod_id, "consumer");
    assert_eq!(result.name, expected.metadata.name.unwrap_or_else(|| "consumer".into()));
    assert_eq!(result.version, expected.metadata.version);
    assert_eq!(result.sha1, expected.sha1);
    assert_eq!(result.sha512, expected.sha512);
    assert!(!result.is_client_only);
    let mut expected_conflicts = expected.blockers;
    for risk in &expected.risks {
        if risk.code != "client_only_environment" && !risk.code.starts_with("missing_dependency_") {
            expected_conflicts.push(format!("旧上传接口无法确认此风险: {}", risk.message));
        }
    }
    assert_eq!(result.conflicts, expected_conflicts);
    assert_eq!(result.issues, expected.risks.iter().map(|risk| risk.message.clone()).collect::<Vec<_>>());
    assert_eq!(result.risks, expected.risks);
    assert_eq!(result.needed_risk_codes, expected.needed_risk_codes);
}

#[test]
fn forge_and_neoforge_dependency_ranges_use_actual_loader_versions() {
    for (loader, descriptor, id, version) in [
        (ModLoaderType::Forge, "META-INF/mods.toml", "forge", "47.2.0"),
        (ModLoaderType::NeoForge, "META-INF/neoforge.mods.toml", "neoforge", "20.1.10"),
    ] {
        let descriptor_text = |root: &str, dependency: &str, range: &str| format!(
            "modLoader=\"javafml\"\nloaderVersion=\"[1,)\"\n[[mods]]\nmodId=\"{root}\"\nversion=\"1\"\n\
             [[dependencies.{root}]]\nmodId=\"{dependency}\"\nmandatory=true\ntype=\"required\"\nversionRange=\"{range}\"\nside=\"BOTH\"\n"
        );
        let text = descriptor_text("consumer", id, "[99,)");
        let languages = [("javafml".into(), "1".into())];
        let environment = ValidationEnvironment { loader: Some(loader), loader_version: Some(version), language_versions: &languages, ..env() };
        let dependent = descriptor_text("downstream", "consumer", "[1,)");
        let files = |text: &str| [("consumer.jar", jar(&[(descriptor, text.as_bytes().to_vec())])), ("downstream.jar", jar(&[(descriptor, dependent.as_bytes().to_vec())]))];
        let results = batch(&files(&text), environment, &[]);
        let result = &results[0];
        if loader == ModLoaderType::NeoForge {
            let risk = result.risks.iter().find(|risk| risk.code == "neoforge_version_mismatch").unwrap();
            assert!(risk.message.contains(version) && risk.message.contains("[99,)"));
            assert!(result.ensure_publishable(&[]).is_err());
            assert!(result.ensure_publishable(&[risk.code.clone()]).is_ok());
            assert!(results[1].ensure_publishable(&[]).is_ok(), "{:?}", results[1]);
            let mixed = text + "\n[[dependencies.consumer]]\nmodId=\"minecraft\"\ntype=\"required\"\nversionRange=\"[99,)\"\n";
            let results = batch(&files(&mixed), environment, &[]);
            assert!(!results[0].blockers.is_empty());
            assert!(has_risk(&results[1], "missing_dependency_consumer"));
        } else {
            assert!(result.blockers.iter().any(|b| b.contains(id) && b.contains(version) && b.contains("[99,)")));
            assert!(!has_risk(result, "neoforge_version_mismatch"));
            assert!(has_risk(&results[1], "missing_dependency_consumer"));
        }
    }
}
#[test]
fn malformed_relation_shapes_cannot_become_unconstrained_dependencies() {
    for predicate in [json!(42), json!([]), json!([">=1", 42]), json!({"unexpected":true})] {
        let result = single(json!({"id":"consumer","version":"1","depends":{"target":predicate}}));
        assert!(result.blockers.iter().any(|b| b.contains("约束格式无效")), "{:?}", result);
    }
}

#[test]
fn forge_language_range_blocks_and_neoforge_language_version_is_not_guessed() {
    let text = b"modLoader=\"javafml\"\nloaderVersion=\"[99,)\"\n[[mods]]\nmodId=\"consumer\"\nversion=\"1\"\n".to_vec();
    let result = batch(&[("consumer.jar", jar(&[("META-INF/mods.toml", text.clone())]))],
        ValidationEnvironment { loader: Some(ModLoaderType::Forge), loader_version: Some("47.2.0"), ..env() }, &[]).remove(0);
    assert!(result.blockers.iter().any(|b| b.contains("javafml") && b.contains("不兼容")));
    let result = batch(&[("consumer.jar", jar(&[("META-INF/neoforge.mods.toml", text)]))],
        ValidationEnvironment { loader: Some(ModLoaderType::NeoForge), loader_version: Some("20.1.10"), ..env() }, &[]).remove(0);
    assert!(has_risk(&result, "loader_language_version_unknown"));
    assert!(result.ensure_publishable(&[]).is_err());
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
fn hundreds_of_installed_language_requirements_are_grouped_once_and_task_serialization_is_bounded() {
    let base = cached(fabric(json!({"id":"installed_base","version":"1"})), true);
    let rows: Vec<_> = (0..600).map(|index| {
        let mut row = base.clone();
        row.file = format!("installed-{index:04}-{}.jar", "模组".repeat(60));
        row.metadata.descriptor = Some("META-INF/neoforge.mods.toml".into());
        row.metadata.server_language_requirements = Some(vec![if index < 200 { ("javafml".into(), "[2,)".into()) }
            else if index < 400 { ("javafml".into(), "[99,)".into()) } else { (format!("custom_{index}"), "[1,)".into()) }]);
        row
    }).collect();
    let candidates = || (0..32).map(|index| ArtifactValidation { file_name: format!("candidate-{index}.jar"), ..Default::default() }).collect::<Vec<_>>();
    let environment = ValidationEnvironment { loader: Some(ModLoaderType::NeoForge), loader_version: Some("21.1.1"), ..env() };
    let mut unknown = candidates();
    resolution::resolve(&mut unknown, environment, &rows);
    let risks: Vec<_> = unknown.iter().flat_map(|r| &r.risks).filter(|r| r.code == "loader_language_version_unknown").collect();
    assert_eq!(risks.len(), 1, "installed constraints are not repeated for each candidate");
    assert!(risks[0].message.contains("202 项不同约束") && risks[0].message.contains("600 个文件"), "{}", risks[0].message);
    assert!(risks[0].message.contains("完整约束见详细分析记录"));
    assert!(risks[0].message.len() < 8192);
    let task: super::super::types::Task = serde_json::from_value(json!({
        "id":"bounded", "instance_id":"instance", "kind":"upload_inspect", "status":"succeeded", "phase":"plan_ready",
        "started_ms":1, "total":32, "completed":32, "cancel_requested":false, "log_id":"bounded",
        "plan":{"plan_id":"bounded", "confirmation_token":"token", "expires_at_ms":2, "include_dependencies":true,
            "target_mod":{"name":"candidate", "file_name":"candidate-0.jar", "size_bytes":1, "game_versions":[]},
            "install_items":(0..32).map(|i| json!({"file_name":format!("candidate-{i}.jar"),"size_bytes":1,"is_dependency":i!=0})).collect::<Vec<_>>(),
            "dependencies":[], "risks":risks.iter().map(|r| json!({"code":r.code,"message":r.message})).collect::<Vec<_>>(), "blockers":[], "warnings":[]}
    })).unwrap();
    assert!(serde_json::to_vec(&task).unwrap().len() < 16 * 1024, "far below the actual 128 KiB task limit");
    assert!(unknown[0].ensure_publishable(&[]).is_err());
    assert!(unknown[0].ensure_publishable(&["loader_language_version_unknown".into()]).is_ok());
    let known = vec![("javafml".into(), "3.0.45".into())];
    let mut mixed = candidates();
    resolution::resolve(&mut mixed, ValidationEnvironment { language_versions: &known, ..environment }, &rows);
    assert_eq!(mixed.iter().map(|r| r.blockers.len()).sum::<usize>(), 1);
    assert!(mixed[0].blockers[0].contains("1 项不同约束，影响 200 个文件"));
    assert!(mixed[0].blockers[0].contains("当前 3.0.45"));
    assert_eq!(mixed.iter().flat_map(|r| &r.risks).filter(|r| r.code == "loader_language_version_unknown").count(), 1);
    assert!(mixed[0].risks[0].message.contains("200 项不同约束，影响 200 个文件"));
    assert!(mixed[0].ensure_publishable(&["loader_language_version_unknown".into()]).is_err(), "acknowledgement cannot bypass a real incompatibility");
}

#[test]
fn installed_or_planned_custom_language_providers_do_not_inherit_the_builtin_version() {
    let versions = vec![("javafml".into(), "3.0.45".into())];
    let environment = ValidationEnvironment { loader: Some(ModLoaderType::NeoForge), loader_version: Some("20.6.144"), language_versions: &versions, ..env() };
    let text = b"modLoader=\"javafml\"\nloaderVersion=\"[2,)\"\n[[mods]]\nmodId=\"consumer\"\nversion=\"1\"\n".to_vec();
    let candidate = jar(&[("META-INF/neoforge.mods.toml", text)]);
    let custom = jar(&[("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\nFMLModType: LANGPROVIDER\n\n".to_vec())]);
    let inspected = batch(&[("consumer.jar", candidate.clone()), ("custom.jar", custom)], environment, &[]);
    assert!(inspected[1].metadata.server_has_language_providers);
    assert!(has_risk(&inspected[0], "loader_language_version_unknown"));
    let mut installed = cached(fabric(json!({"id":"custom","version":"1"})), true);
    installed.metadata = inspected[1].metadata.clone();
    let result = batch(&[("consumer.jar", candidate)], environment, &[installed]);
    assert!(has_risk(&result[0], "loader_language_version_unknown"));
}
