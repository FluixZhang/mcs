use super::entries::{
    apply_hints_to_records, disabled_reason_label, platform_dependencies, PlatformInventory,
    PlatformProvider,
};
use super::types::resolve_fabric_loader_from_disk;
use super::*;
use crate::mod_scanner::{curseforge_fingerprint, murmur2_32};

#[test]
fn disabled_mod_intent_round_trips_at_existing_path() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join(".mcs/mods-state.json");
    std::fs::create_dir(path.parent().unwrap()).unwrap();
    std::fs::write(&path, br#"{"client.jar":{"by":"user","reason":"manual"}}"#).unwrap();
    let mut state = load_state(root.path());
    assert_eq!(state["client.jar"].reason, "manual");
    state.get_mut("client.jar").unwrap().reason = "updated".into();
    write_state(root.path(), &state).unwrap();
    let on_disk: ModsStateFile = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(on_disk["client.jar"].reason, "updated");
}

// Parser fixtures exercise the same cached-record conversion and pure
// diagnostic projection as current operations. No legacy mutation path.
struct ModsResponse { mods: Vec<ModEntry>, counts: Counts }

fn build_response(ctx: &ModsContext) -> Result<ModsResponse, ModsError> {
    let mut cached = Vec::new();
    for entry in std::fs::read_dir(ctx.mods_dir()).map_err(|e| ModsError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| ModsError::Io(e.to_string()))?;
        if !entry.file_type().unwrap().is_file() { continue; }
        let file = entry.file_name().to_string_lossy().into_owned();
        let Some((enabled_name, state)) = split_state(&file) else { continue; };
        if file.starts_with('.') { continue; }
        let path = entry.path();
        cached.push(CachedFile {
            file, enabled_name, enabled: state.enabled(), platform: state.platform(),
            size: entry.metadata().unwrap().len(), mtime_ns: 0, ctime_ns: None, inode: None,
            hashes: hash_file(&path).unwrap(),
            metadata: modmeta::read_mod_metadata_for_loader(&path, ctx.loader),
            provided: modmeta::read_mod_provided_ids_for_loader(&path, ctx.loader),
            enrichment: Enrichment::default(), is_bridge: false, missing_ms: None,
            first_seen_ms: 0, last_seen_ms: 0, parser_version: 0, last_generation: 0,
        });
    }
    let mut records = cached_to_records(ctx, cached, None);
    let hints = crate::installer::staging::read_mod_provider_hints(&ctx.dir);
    apply_hints_to_records(&mut records, hints.as_ref());
    let built = build_entries(ctx, &records, &load_state(&ctx.dir));
    Ok(ModsResponse { mods: built.entries, counts: built.counts })
}

fn get_entry(ctx: &ModsContext, file: &str) -> Result<ModEntry, ModsError> {
    build_response(ctx)?.mods.into_iter().find(|entry| entry.file == file).ok_or(ModsError::NotFound)
}
use std::io::Write;
use zip::write::SimpleFileOptions;

#[test]
fn platform_relations_use_verified_namespace_versions_and_never_guess_missing_jij() {
    use crate::{mod_platform::{ExactFileMetadata, PlatformDependency, DependencyKind}, mod_enrichment::{Provider, ProviderMatch}};
    let matched = ProviderMatch { provider: Provider::Modrinth, project_id: "root".into(), version_id: Some("root-v".into()), exact_file: Some(ExactFileMetadata { sha1: Some("a".repeat(40)), size: Some(100), dependencies: Some(vec![PlatformDependency { project_id: Some("dep-project".into()), version_id: Some("v1".into()), kind: DependencyKind::Required }]), ..Default::default() }), ..Default::default() };
    let assessment = crate::mod_platform::assess(&[&matched], &"a".repeat(40), "", 100, &ModMetadata::default(), "1.21.1", Some(ModLoaderType::NeoForge), None);
    let mut inventory = PlatformInventory::default();
    assert_eq!(platform_dependencies(&assessment, &inventory, true)[0].status, "unknown");
    inventory.complete = true;
    let unmatched = platform_dependencies(&assessment, &inventory, true);
    assert_eq!((unmatched[0].status, unmatched[0].status_label), ("missing", "未匹配到声明的依赖"));
    let item = PlatformProvider { file: "dep.jar".into(), enabled: true, version: Some("v2".into()), project: "dep-project".into() };
    inventory.projects.insert("dep-project".into(), vec![item.clone()]);
    let different = &platform_dependencies(&assessment, &inventory, true)[0];
    assert_eq!(different.status, "release_id_mismatch");
    assert!(!different.satisfied && different.satisfied_by.is_none());
    let mut optional = assessment.clone(); optional.platform.dependencies[0].kind = DependencyKind::Optional;
    assert_eq!(platform_dependencies(&optional, &inventory, true)[0].status, "release_id_mismatch");
    let mut incompatible = assessment.clone(); incompatible.platform.dependencies[0].kind = DependencyKind::Incompatible;
    let mismatched = platform_dependencies(&incompatible, &inventory, true);
    assert_eq!(mismatched[0].status, "no_problem"); assert!(mismatched[0].provider_file.is_none());
    let mut exact = item; exact.version = Some("v1".into()); exact.enabled = false;
    inventory.versions.insert("v1".into(), vec![exact.clone()]);
    assert_eq!(platform_dependencies(&assessment, &inventory, true)[0].status, "disabled");
    assert_eq!(platform_dependencies(&incompatible, &inventory, true)[0].status, "no_problem");
    exact.enabled = true; inventory.versions.insert("v1".into(), vec![exact]);
    assert_eq!(platform_dependencies(&incompatible, &inventory, true)[0].status, "conflict");
    let resolved = platform_dependencies(&assessment, &inventory, true);
    assert_eq!(resolved[0].status, "satisfied"); assert!(resolved[0].version_range.is_none());
    assert!(resolved[0].mod_id.starts_with("modrinth:"));
    inventory.projects.get_mut("dep-project").unwrap()[0].file = "other-version.jar".into();
    let resolved = platform_dependencies(&assessment, &inventory, true);
    assert_eq!(resolved[0].status, "ambiguous_provider");
    assert!(!resolved[0].satisfied && resolved[0].provider_file.is_none());
}

#[test]
fn absence_of_a_detected_conflict_is_not_an_issue_even_with_incomplete_inventory() {
    use crate::{mod_platform::{ExactFileMetadata, PlatformDependency, DependencyKind}, mod_enrichment::{Provider, ProviderMatch}};
    let matched = ProviderMatch { provider: Provider::Modrinth, project_id: "root".into(), version_id: Some("root-v".into()),
        exact_file: Some(ExactFileMetadata { sha1: Some("a".repeat(40)), size: Some(100),
            dependencies: Some(vec![PlatformDependency { project_id: Some("conflict".into()), version_id: None, kind: DependencyKind::Incompatible }]), ..Default::default() }),
        dependency_graph: Some(crate::platform_dependencies::Graph { complete: true, ..Default::default() }), ..Default::default() };
    let assessment = crate::mod_platform::assess(&[&matched], &"a".repeat(40), "", 100, &ModMetadata::default(), "1.21.1", Some(ModLoaderType::NeoForge), None);
    let mut inventory = PlatformInventory::default();
    let absent = platform_dependencies(&assessment, &inventory, true);
    assert_eq!(absent[0].status, "no_problem"); assert!(absent[0].satisfied);
    inventory.complete = true;
    assert_eq!(platform_dependencies(&assessment, &inventory, true)[0].status, "no_problem");
    inventory.projects.insert("conflict".into(), vec![PlatformProvider {
        file: "conflict.jar".into(), enabled: true, version: Some("v".into()), project: "conflict".into(),
    }]);
    assert_eq!(platform_dependencies(&assessment, &inventory, true)[0].status, "conflict");
    let inactive = platform_dependencies(&assessment, &inventory, false);
    assert_eq!((inactive[0].status, inactive[0].status_label), ("no_problem", "声明冲突的模组已停用"));
    assert_eq!(inactive[0].provider_file.as_deref(), Some("conflict.jar"));
    assert!(inactive[0].satisfied_by.is_none());
}
fn build_jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buffer = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
        for (name, bytes) in entries {
            zip.start_file(name.to_string(), SimpleFileOptions::default())
                .unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }
    buffer
}

fn write_jar(dir: &FsPath, name: &str, entries: &[(&str, &[u8])]) {
    std::fs::write(dir.join(name), build_jar(entries)).unwrap();
}

struct Fixture {
    dir: std::path::PathBuf,
    _temp: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_path_buf();
    std::fs::create_dir_all(dir.join("mods")).unwrap();
    Fixture { dir, _temp: temp }
}

fn context(dir: &FsPath, mc_version: &str, stopped: bool) -> ModsContext {
    ModsContext {
        id: "test".into(),
        dir: dir.to_path_buf(),
        mc_version: mc_version.into(),
        loader: Some(ModLoaderType::Fabric),
        loader_version: Some("0.15.7".into()),
        java_version: None,
        state: if stopped { InstanceState::Stopped } else { InstanceState::Running },
        recovery_required: false,
        has_pack_provenance: false,
    }
}

/// A context with an explicit lifecycle state and recovery flag.
fn context_state(
    dir: &FsPath,
    mc_version: &str,
    state: InstanceState,
    recovery_required: bool,
) -> ModsContext {
    let mut ctx = context(dir, mc_version, false);
    ctx.state = state;
    ctx.recovery_required = recovery_required;
    ctx
}

/// The raw `fabric.mod.json` bytes for a minimal Fabric mod. Callers pass
/// this to `write_jar`, which actually builds the jar.
fn fabric(id: &str, version: &str, extra: &str) -> Vec<u8> {
    format!(
        r#"{{"schemaVersion":1,"id":"{id}","name":"{id}","version":"{version}"{extra}}}"#
    )
    .into_bytes()
}

// ---- suffix round-trip ------------------------------------------------

#[test]
fn suffix_classification_is_exact() {
    assert_eq!(split_state("a.jar"), Some(("a.jar".into(), FileState::Enabled)));
    assert_eq!(split_state("a.jar.disabled"), Some(("a.jar".into(), FileState::DisabledUser)));
    assert_eq!(
        split_state("a.jar.client-only-disabled"),
        Some(("a.jar".into(), FileState::DisabledPlatform))
    );
    assert_eq!(split_state("a.jar.bak"), None);
    assert_eq!(split_state("notes.txt"), None);
    // The platform suffix ends with `-disabled`, never `.disabled`.
    assert_ne!(
        split_state("a.jar.client-only-disabled").map(|(_, state)| state),
        Some(FileState::DisabledUser)
    );
}

#[test]
fn crashed_entries_are_deletable_and_toggleable_but_bridge_is_not() {
    let fixture = fixture();
    let mods = fixture.dir.join("mods");
    write_jar(&mods, "a.jar", &[("fabric.mod.json", fabric("a", "1.0.0", "").as_slice())]);
    write_jar(&mods, BRIDGE_COMPANION, &[("fabric.mod.json", fabric("mcs_bridge", "0.1.0", "").as_slice())]);
    let ctx = context_state(&fixture.dir, "1.20.1", InstanceState::Crashed, false);
    let response = build_response(&ctx).unwrap();
    let a = response.mods.iter().find(|entry| entry.file == "a.jar").unwrap();
    assert!(a.deletable);
    assert!(a.toggleable);
    let bridge = response.mods.iter().find(|entry| entry.file == BRIDGE_COMPANION).unwrap();
    assert!(bridge.is_bridge);
    assert!(!bridge.deletable);
    assert!(!bridge.toggleable);

    // The detail endpoint reports the same flags as the list.
    let detail = get_entry(&ctx, "a.jar").unwrap();
    assert!(detail.deletable && detail.toggleable);
    let bridge_detail = get_entry(&ctx, BRIDGE_COMPANION).unwrap();
    assert!(!bridge_detail.deletable && !bridge_detail.toggleable);

    // A crashed-but-unknown instance locks every control.
    let locked = context_state(&fixture.dir, "1.20.1", InstanceState::Crashed, true);
    let response = build_response(&locked).unwrap();
    assert!(response.mods.iter().all(|entry| !entry.deletable && !entry.toggleable));
}

#[test]
fn local_declarations_do_not_produce_dependency_verdicts_or_counts() {
    let fixture = fixture();
    let mods = fixture.dir.join("mods");
    write_jar(&mods, "root.jar", &[("fabric.mod.json", br#"{"id":"root","version":"1","depends":{"missing":"*","java":">=99"},"breaks":{"target":"*"}}"#)]);
    write_jar(&mods, "target.jar", &[("fabric.mod.json", br#"{"id":"target","version":"1"}"#)]);
    let response = build_response(&context(&fixture.dir,"1.20.1",true)).unwrap();
    for row in &response.mods {
        assert!(row.dependencies.is_empty());
        assert_eq!(row.metadata_assessment.dependency_source, "unknown");
        assert!(!row.metadata_assessment.platform.dependencies_complete);
    }
    assert_eq!(response.counts.missing_deps, 0);
    assert_eq!(response.counts.conflicts, 0);
}

#[test]
fn disabled_reason_label_maps_every_known_reason() {
    assert_eq!(disabled_reason_label("client_only"), Some("客户端专属模组"));
    assert_eq!(disabled_reason_label("missing_dependency"), Some("缺少前置依赖"));
    assert_eq!(disabled_reason_label("incompatible"), Some("与当前版本不兼容"));
    assert_eq!(disabled_reason_label("user"), Some("用户手动禁用"));
    assert_eq!(disabled_reason_label("override"), None);
}


/// Opt-in smoke check against a real instance directory. Skipped unless
/// `MCS_BMC2_INSTANCE_DIR` points at one, so it is never a hard dependency.
#[test]
fn real_instance_smoke_check_when_configured() {
    let Ok(dir) = std::env::var("MCS_BMC2_INSTANCE_DIR") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    if !dir.join("mods").is_dir() {
        return;
    }
    let mut ctx = context_state(&dir, "1.20.1", InstanceState::Stopped, false);
    ctx.loader_version = resolve_fabric_loader_from_disk(&dir).or_else(|| Some("0.19.3".into()));
    ctx.java_version = Some("17".into());
    let response = build_response(&ctx).unwrap();
    eprintln!("BMC2 counts: {:?}", response.counts);
    for entry in &response.mods {
        if !entry.compatible {
            eprintln!(
                "  INCOMPAT {} mc_range={:?} loader_range={:?} reason={:?}",
                entry.file, entry.mc_range, entry.loader_range, entry.incompatible_reason
            );
        }
        if entry.enabled {
            for dep in &entry.dependencies {
                if dep.status != "satisfied" && dep.status != "no_problem" {
                    eprintln!(
                        "  ENABLED-DEP {} {} {} range={:?} -> {} by={:?} provider={:?}@{:?}",
                        entry.file, dep.kind, dep.mod_id, dep.version_range, dep.status,
                        dep.satisfied_by, dep.provider_file, dep.provider_version
                    );
                }
            }
        }
        if entry.file.contains("bclib") {
            for dep in &entry.dependencies {
                eprintln!(
                    "  bclib {} {} range={:?} -> {} by={:?} provider={:?}@{:?}",
                    dep.kind, dep.mod_id, dep.version_range, dep.status, dep.satisfied_by,
                    dep.provider_file, dep.provider_version
                );
            }
        }
    }
}

#[test]
fn ignored_fabric_dependency_cannot_establish_minecraft_incompatibility() {
    let fixture = fixture();
    let mods = fixture.dir.join("mods");
    let json = br#"{"id":"modern","version":"1.0.0","depends":{"minecraft":">=1.20.1"}}"#;
    write_jar(&mods, "modern.jar", &[("fabric.mod.json", json)]);
    let legacy = context(&fixture.dir, "1.7.10", true);
    let response = build_response(&legacy).unwrap();
    let entry = response.mods.iter().find(|entry| entry.file == "modern.jar").unwrap();
    assert_eq!(entry.metadata_assessment.minecraft_compatible, None);
    assert_eq!(entry.metadata_assessment.minecraft_source, "unknown");
    assert_eq!(response.counts.incompatible, 0);
}

#[test]
fn counts_add_up_and_duplicates_are_flagged() {
    let fixture = fixture();
    let mods = fixture.dir.join("mods");
    write_jar(&mods, "a-one.jar", &[("fabric.mod.json", fabric("shared", "1.0.0", "").as_slice())]);
    write_jar(&mods, "a-two.jar", &[("fabric.mod.json", fabric("shared", "1.0.1", "").as_slice())]);
    write_jar(&mods, "b.jar", &[("fabric.mod.json", fabric("b", "1.0.0", "").as_slice())]);
    std::fs::write(mods.join("b.jar.disabled"), std::fs::read(mods.join("b.jar")).unwrap()).unwrap();
    std::fs::remove_file(mods.join("b.jar")).unwrap();
    write_jar(&mods, "unknown.jar", &[("README.txt", b"x")]);

    let ctx = context(&fixture.dir, "1.20.1", true);
    let response = build_response(&ctx).unwrap();
    assert_eq!(response.counts.total, 4);
    assert_eq!(response.counts.enabled, 3);
    assert_eq!(response.counts.disabled_user, 1);
    assert_eq!(response.counts.duplicate, 1);
    assert_eq!(response.counts.unparsed, 1);
    let duplicate = response
        .mods
        .iter()
        .find(|entry| entry.duplicate_of.is_some())
        .unwrap();
    assert!(duplicate.duplicate_of.as_deref().unwrap().starts_with("a-"));
    assert!(response
        .mods
        .iter()
        .any(|entry| { entry.file == "unknown.jar" && entry.parse_error.is_some() }));
}

#[test]
fn traversal_and_symlinks_are_rejected() {
    let fixture = fixture();
    let mods = fixture.dir.join("mods");
    write_jar(&mods, "safe.jar", &[("fabric.mod.json", fabric("safe", "1.0.0", "").as_slice())]);
    let ctx = context(&fixture.dir, "1.20.1", true);

    for bad in ["", ".", "..", "../evil.jar", "sub/evil.jar", "/abs.jar", "a.txt"] {
        assert!(matches!(sanitize_file(bad), Err(ModsError::Invalid(_))), "should reject {bad:?}");
    }

    #[cfg(unix)]
    {
        let outside = fixture.dir.join("outside.jar");
        write_jar(&fixture.dir, "outside.jar", &[("fabric.mod.json", fabric("outside", "1.0.0", "").as_slice())]);
        std::os::unix::fs::symlink(&outside, mods.join("evil.jar")).unwrap();
        // Listing must not follow the symlink.
        let response = build_response(&ctx).unwrap();
        assert!(response.mods.iter().all(|entry| entry.file != "evil.jar"));
        // Mutating it is rejected outright.
        assert!(matches!(
            resolve_mod_file(&ctx, "evil.jar").unwrap_err(),
            ModsError::Invalid(_)
        ));
    }
}

#[test]
fn curseforge_fingerprint_matches_reference_values() {
    // Regression guard for the MurmurHash2(seed=1) finalisation on empty
    // input (it is NOT `seed` because of the trailing avalanche mix).
    assert_eq!(curseforge_fingerprint(b""), 1540447798);
    // Whitespace bytes are ignored, so these two hash identically.
    let with_ws = b"hello world\r\n\t";
    let without_ws = b"helloworld";
    assert_eq!(curseforge_fingerprint(with_ws), curseforge_fingerprint(without_ws));
    // A BOM is stripped.
    let bom = [0xEF, 0xBB, 0xBF, b'h', b'i'];
    assert_eq!(curseforge_fingerprint(&bom), curseforge_fingerprint(b"hi"));
    // Non-empty data changes the value.
    assert_ne!(curseforge_fingerprint(b"a"), curseforge_fingerprint(b"b"));
    // Known MurmurHash2 32-bit value for "hello" with seed 1.
    assert_eq!(murmur2_32(b"hello"), 0xa631_918e);
}

#[test]
fn hashes_include_all_provider_algorithms() {
    let fixture = fixture();
    let mods = fixture.dir.join("mods");
    write_jar(&mods, "hashed.jar", &[("fabric.mod.json", fabric("hashed", "1.0.0", "").as_slice())]);
    let ctx = context(&fixture.dir, "1.20.1", true);
    let entry = get_entry(&ctx, "hashed.jar").unwrap();
    assert_eq!(entry.hashes.sha1.len(), 40);
    assert_eq!(entry.hashes.sha256.len(), 64);
    assert_eq!(entry.hashes.sha512.len(), 128);
    assert_eq!(entry.hashes.sha256, entry.sha256);
    assert!(entry.hashes.murmur2 != 0);
    // Reserved provider fields stay null/empty.
    assert!(entry.provider.is_none());
    assert!(entry.icon_url.is_none());
    assert!(entry.categories.is_empty());
}

#[test]
fn role_metadata_is_reported_and_origin_info_is_ignored_for_ids() {
    // A pack-provenance instance reports `pack`; a plain one reports `manual`.
    let fixture = fixture();
    let mods = fixture.dir.join("mods");
    write_jar(&mods, "a.jar", &[("fabric.mod.json", fabric("a", "1.0.0", "").as_slice())]);
    let mut ctx = context(&fixture.dir, "1.20.1", true);
    assert_eq!(get_entry(&ctx, "a.jar").unwrap().source, "manual");
    ctx.has_pack_provenance = true;
    let entry = get_entry(&ctx, "a.jar").unwrap();
    assert_eq!(entry.source, "pack");
    assert!(entry.pack_project_id.is_none());
}

#[test]
fn unsupported_disable_suffixes_are_not_mods() {
    assert!(sanitize_file("mod.jar.old").is_err());
    assert!(sanitize_file("mod.JAR").is_err());
    assert!(sanitize_file("mod.jar").is_ok());
    assert!(sanitize_file("mod.jar.disabled").is_ok());
    assert!(sanitize_file("mod.jar.client-only-disabled").is_ok());
}

// ---- HTTP layer: honest status codes ---------------------------------

struct NoopInspector;
impl crate::application::ProcessInspector for NoopInspector {
    fn ensure_stopped(&self, _: &FsPath) -> Result<(), AppError> {
        Ok(())
    }
    fn identity(&self, _: u32) -> Option<String> {
        None
    }
}

struct StubAuth;
#[async_trait::async_trait]
impl Authenticator for StubAuth {
    async fn authenticate(&self, _session: &str) -> Result<crate::auth::Actor, crate::auth::AuthError> {
        Ok(crate::auth::Actor {
            sub: "user:test".into(),
            username: "test".into(),
        })
    }
}

pub(super) async fn http_fixture() -> (String, Arc<crate::application::Application>, Arc<dyn crate::application::ApplicationStore>, tempfile::TempDir) {
    use crate::application::{ApplicationConfig, ApplicationStore, SqliteStore, StoredInstance};
    use crate::installer::types::LaunchSpec;
    let temp = match std::env::var_os("MCS_MOD_CACHE_FIXTURE_ROOT") {
        Some(path) => tempfile::tempdir_in(path).unwrap(),
        None => tempfile::tempdir().unwrap(),
    };
    let root = temp.path().canonicalize().unwrap();
    let instances_root = root.join("instances");
    let java_root = root.join("java");
    std::fs::create_dir_all(&instances_root).unwrap();
    std::fs::create_dir_all(&java_root).unwrap();
    let java = java_root.join("java");
    std::fs::write(&java, b"#!/bin/sh\n").unwrap();
    let config = ApplicationConfig {
        database_path: root.join("state/db.sqlite"),
        instances_root: instances_root.clone(),
        java_roots: vec![java_root],
    };
    let store: Arc<dyn ApplicationStore> =
        Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let dir = instances_root.join("inst");
    std::fs::create_dir_all(dir.join("mods")).unwrap();
    write_jar(&dir.join("mods"), "client.jar", &[("fabric.mod.json", fabric("client", "1.0.0", "").as_slice())]);
    std::fs::rename(dir.join("mods/client.jar"), dir.join("mods/client.jar.client-only-disabled")).unwrap();
    write_jar(&dir.join("mods"), "plain.jar", &[("fabric.mod.json", fabric("plain", "1.0.0", "").as_slice())]);
    write_jar(&dir.join("mods"), BRIDGE_COMPANION, &[("fabric.mod.json", fabric("mcs_bridge", "0.1.0", "").as_slice())]);
    let metadata = crate::instance::InstanceMetadata {
        id: "inst".into(),
        name: "inst".into(),
        mc_version: "1.20.1".into(),
        loader: Some(ModLoaderType::Fabric),
        loader_version: Some("0.15.7".into()),
        instance_dir: dir.clone(),
        launch_spec: LaunchSpec {
            working_dir: dir.clone(),
            java_path: java.clone(),
            jvm_args: vec!["-jar".into(), "server.jar".into()],
            env: HashMap::new(),
        },
        jvm_options: None,
        state: InstanceState::Stopped,
        pid: None,
        modpack_info: None,
        created_at: "1".into(),
        updated_at: "1".into(),
    };
    store
        .insert_instance(StoredInstance {
            metadata,
            last_error: None,
            recovery_required: false,
        })
        .await
        .unwrap();
    let app = crate::application::Application::initialize_with_inspector(
        config,
        store.clone(),
        Arc::new(NoopInspector),
    )
    .await
    .unwrap();
    let router = router(app.clone(), Arc::new(StubAuth), "http://localhost:3000".into());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}"), app, store, temp)
}

async fn seed_info(app: &Arc<Application>) {
    let ctx = load_context(app, "inst").await.unwrap();
    let cache = app.mod_operations().native.cache(&ctx, true).await.unwrap().unwrap();
    cache.scanner.scan_now(ScanRequest { loader: ctx.loader, instance_id: ctx.id.clone(), mods_dir: ctx.mods_dir(), instance_dir: ctx.dir, mode: ScanMode::Sync, trigger: ScanTrigger::Manual }).await.unwrap();
}

#[tokio::test]
async fn duplicate_files_list_separately_and_diagnose_active_providers() {
    let (base, app, _store, _temp) = http_fixture().await;
    operations::mutations::impact::install_test_transport(&app).await;
    let ctx = load_context(&app, "inst").await.unwrap();
    let dir = ctx.mods_dir();
    std::fs::copy(dir.join("plain.jar"), dir.join("copy.jar")).unwrap();
    write_jar(&dir, "old.jar.disabled", &[("fabric.mod.json", &fabric("plain", "0.2", ""))]);
    let nested = build_jar(&[("fabric.mod.json", &fabric("sharedlib", "1", ""))]);
    for id in ["hosta", "hostb"] {
        write_jar(&dir, &format!("{id}.jar"), &[("fabric.mod.json", &fabric(id, "1", r#", "provides":["sharedalias"], "jars":[{"file":"lib.jar"}]"#)), ("lib.jar", &nested)]);
    }
    write_jar(&dir, "consumer.jar", &[("fabric.mod.json", &fabric("consumer", "1", r#", "depends":{"plain":"*","sharedlib":"*","sharedalias":"*"}"#))]);
    app.request_mod_operation("inst", crate::mod_operations::Kind::Diagnose, "test").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), app.mod_operations().tasks.wait_idle()).await.unwrap();
    let info: serde_json::Value = reqwest::Client::new().get(format!("{base}/api/instances/inst/mods/information"))
        .header("Cookie", "mcs_session=test").send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let rows = info["mods"].as_array().unwrap();
    assert_eq!(rows.iter().filter(|r| r["mod_id"] == "plain").count(), 3);
    let groups = info["diagnostic"]["duplicate_groups"].as_array().unwrap();
    assert!(groups.iter().any(|g| g["kind"] == "sha512" && g["files"] == json!(["copy.jar", "plain.jar"])));
    assert!(groups.iter().any(|g| g["kind"] == "mod_id" && g["key"] == "plain" && g["enabled_count"] == 2 && g["files"] == json!(["copy.jar", "old.jar.disabled", "plain.jar"])));
    let consumer = rows.iter().find(|r| r["file"] == "consumer.jar").unwrap();
    assert!(!groups.iter().any(|g| g["key"] == "sharedlib" || g["key"] == "sharedalias"));
    assert!(consumer["dependencies"].as_array().unwrap().is_empty(), "Jar dependencies and aliases must not create platform dependency verdicts");
    assert_eq!(consumer["metadata_assessment"]["dependency_source"], "unknown");
    assert_eq!(consumer["metadata_assessment"]["platform"]["dependencies_complete"], false);
}

#[tokio::test]
async fn explicit_diagnosis_syncs_first_and_keeps_information_separate() {
    let (base, app, _store, _temp) = http_fixture().await;
    let ctx = load_context(&app, "inst").await.unwrap();
    // Only disposable fixture files, never a registered production instance.
    for item in std::fs::read_dir(ctx.mods_dir()).unwrap() { std::fs::remove_file(item.unwrap().path()).unwrap(); }
    let ops = app.mod_operations();
    assert!(ops.native.records(&ctx).await.unwrap().is_empty());
    assert!(!ctx.dir.join(".mcs/mod-metadata").exists(), "a GET must not manufacture metadata");
    let requested = app.request_mod_operation("inst", crate::mod_operations::Kind::Diagnose, "test").await.unwrap();
    assert!(requested.depends_on.is_some());
    tokio::time::timeout(std::time::Duration::from_secs(10), ops.tasks.wait_idle()).await.unwrap();
    let sync = ops.tasks.current("inst", crate::mod_operations::Kind::Sync).unwrap();
    let diagnosis = ops.tasks.current("inst", crate::mod_operations::Kind::Diagnose).unwrap();
    assert_eq!(sync.status, crate::mod_operations::Status::Succeeded, "{sync:?}");
    assert_eq!(diagnosis.status, crate::mod_operations::Status::Succeeded, "{diagnosis:?}");
    assert!(!app.syncing_mod_info("inst"));
    let events = app.events("inst", 100).await.unwrap();
    assert_eq!(events.iter().filter(|event| event.kind == "mod_sync").count(), 1);
    assert_eq!(events.iter().filter(|event| event.kind == "mod_diagnose").count(), 1);
    assert!(events.iter().filter(|event| event.kind.starts_with("mod_")).all(|event| event.details["log_kind"] == "scan"));
    assert!(ctx.dir.join(".mcs/mod-metadata/index.sqlite3").exists());
    assert!(ctx.dir.join(".mcs/operations/diagnose/report.json").exists());
    let report = ops.native.diagnostic(&ctx).await.unwrap().unwrap();
    assert_eq!(report["candidates"], json!([]));
    assert_eq!(report["counts"]["total"], 0);
    let response = reqwest::Client::new().delete(format!("{base}/api/instances/inst/mods/metadata"))
        .header("Cookie", "mcs_session=test").header("Origin", "http://localhost:3000").header("X-MCS-Request", "1").send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK, "{}", response.text().await.unwrap());
    assert!(!ctx.dir.join(".mcs/mod-metadata").exists());
    assert!(!ctx.dir.join(".mcs/operations/diagnose/report.json").exists());
    assert!(ctx.dir.join(".mcs/operations/diagnose").exists());
    assert!(ctx.dir.join(".mcs/operations/sync").exists());
    assert!(ctx.mods_dir().exists());
    assert_eq!(app.events("inst", 100).await.unwrap().iter().filter(|event| event.kind == "mod_metadata_clear").count(), 1);
}

#[tokio::test]
async fn http_layer_returns_honest_status_codes() {
    let _fixture_guard = operations::mutations::impact::lock_impact_http_fixture().await;
    let (base, app, store, _temp) = http_fixture().await;
    operations::mutations::impact::install_test_transport(&app).await;
    seed_info(&app).await;
    let client = reqwest::Client::new();
    let url = |path: &str| format!("{base}{path}");

    // GET list is read-only: no CSRF headers required.
    let list = client
        .get(url("/api/instances/inst/mods"))
        .header("Cookie", "mcs_session=test")
        .send()
        .await
        .unwrap();
    assert_eq!(list.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = list.json().await.unwrap();
    assert_eq!(body["counts"]["total"], 3);
    assert_eq!(body["mods_dir_exists"], true);
    let bridge = body["mods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["file"] == BRIDGE_COMPANION)
        .unwrap();
    assert_eq!(bridge["is_bridge"], true);
    assert_eq!(bridge["deletable"], false);
    let platform = body["mods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["file"] == "client.jar.client-only-disabled")
        .unwrap();
    assert_eq!(platform["disabled_by"], "platform");
    assert_eq!(platform["disabled_reason"], "platform");
    assert!(platform["hashes"]["sha1"].as_str().unwrap().len() == 40);

    // Enabling a platform-disabled mod without force is a 409.
    let blocked = client
        .post(url("/api/instances/inst/mods/client.jar.client-only-disabled/enable"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({"force": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), reqwest::StatusCode::CONFLICT);
    let body: serde_json::Value = blocked.json().await.unwrap();
    assert_eq!(body["error"], "force_required");

    // With force:true it succeeds and the mod becomes enabled.
    let forced = client
        .post(url("/api/instances/inst/mods/client.jar.client-only-disabled/enable"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({"force": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(forced.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = forced.json().await.unwrap();
    assert_eq!(body["enabled"], true);

    // Bridge deletion is refused with an honest Chinese message.
    let bridge_delete = client
        .delete(url("/api/instances/inst/mods/mcs-bridge-companion.jar"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(bridge_delete.status(), reqwest::StatusCode::CONFLICT);
    let body: serde_json::Value = bridge_delete.json().await.unwrap();
    assert_eq!(body["error"], "bridge_protected");
    assert!(body["message"].as_str().unwrap().contains("禁止"));

    // Unconfirmed delete without confirmation body is refused with 409.
    let unconfirmed = client
        .delete(url("/api/instances/inst/mods/plain.jar"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(unconfirmed.status(), reqwest::StatusCode::CONFLICT);
    let unconfirmed_body: serde_json::Value = unconfirmed.json().await.unwrap();
    assert_eq!(unconfirmed_body["error"], "state_conflict");
    assert!(unconfirmed_body["message"].as_str().unwrap().contains("请先预览依赖影响并确认"));

    // Running preview -> diagnose -> confirmed delete flow.
    let preview_del = client
        .post(url("/api/instances/inst/mods/impact/preview"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({"action": "delete", "file": "plain.jar"}))
        .send()
        .await
        .unwrap();
    if preview_del.status() == reqwest::StatusCode::ACCEPTED {
        tokio::time::timeout(std::time::Duration::from_secs(10), app.mod_operations().tasks.wait_idle()).await.unwrap();
    }
    let preview_ready = client
        .post(url("/api/instances/inst/mods/impact/preview"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({"action": "delete", "file": "plain.jar"}))
        .send()
        .await
        .unwrap();
    assert_eq!(preview_ready.status(), reqwest::StatusCode::OK, "delete preview: {}", preview_ready.text().await.unwrap());
    let plan: serde_json::Value = preview_ready.json().await.unwrap();
    let token = plan["confirmation_token"].as_str().unwrap();

    // Calling legacy delete with confirmation body forwards to impact commit.
    let deleted = client
        .delete(url("/api/instances/inst/mods/plain.jar"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({
            "action": "delete",
            "file": "plain.jar",
            "confirmation_token": token,
            "acknowledge_risks": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), reqwest::StatusCode::OK, "delete commit: {}; busy={}; diagnose={:?}", deleted.text().await.unwrap(), app.mod_operations().tasks.busy("inst"), app.mod_operations().tasks.current("inst", crate::mod_operations::Kind::Diagnose));
    let deleted_body: serde_json::Value = deleted.json().await.unwrap();
    assert!(deleted_body["changed"].as_array().unwrap().contains(&serde_json::json!("plain.jar")));
    let log_id = deleted_body["log_id"].as_str().unwrap();
    assert!(log_id.starts_with("moddel-"));
    let event = app.events("inst", 100).await.unwrap().into_iter().find(|event| event.kind == "mod_impact_delete").unwrap();
    assert_eq!(event.log_id.as_deref(), Some(log_id));

    // Detail view for a missing file is 404.
    let missing = client
        .get(url("/api/instances/inst/mods/nope.jar"))
        .header("Cookie", "mcs_session=test")
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);

    // While the instance is running, every write is a 409 (no queuing).
    let mut running = store.get_instance("inst").await.unwrap();
    running.metadata.state = InstanceState::Running;
    running.metadata.pid = Some(4242);
    store.save_instance(running).await.unwrap();

    // 1. Unconfirmed disable is rejected with 409
    let unconfirmed_dis = client
        .post(url("/api/instances/inst/mods/client.jar/disable"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(unconfirmed_dis.status(), reqwest::StatusCode::CONFLICT);

    // Preview client.jar for disable
    let preview_dis = client
        .post(url("/api/instances/inst/mods/impact/preview"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({"action": "disable", "file": "client.jar"}))
        .send()
        .await
        .unwrap();
    if preview_dis.status() == reqwest::StatusCode::ACCEPTED {
        tokio::time::timeout(std::time::Duration::from_secs(10), app.mod_operations().tasks.wait_idle()).await.unwrap();
    }
    let preview_dis_ready = client
        .post(url("/api/instances/inst/mods/impact/preview"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({"action": "disable", "file": "client.jar"}))
        .send()
        .await
        .unwrap();
    assert_eq!(preview_dis_ready.status(), reqwest::StatusCode::OK, "disable preview: {}", preview_dis_ready.text().await.unwrap());
    let plan_dis: serde_json::Value = preview_dis_ready.json().await.unwrap();
    let dis_token = plan_dis["confirmation_token"].as_str().unwrap();

    // 2. Confirmed disable while running is rejected by lifecycle gate
    let refused = client
        .post(url("/api/instances/inst/mods/client.jar/disable"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({
            "action": "disable",
            "file": "client.jar",
            "confirmation_token": dis_token,
            "acknowledge_risks": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), reqwest::StatusCode::CONFLICT);
    let body: serde_json::Value = refused.json().await.unwrap();
    assert_eq!(body["error"], "state_conflict");
    assert!(body["message"].as_str().unwrap().contains("正在运行中"));

    // A genuinely dead crashed instance (recovery not required) is writable.
    let mut crashed = store.get_instance("inst").await.unwrap();
    crashed.metadata.state = InstanceState::Crashed;
    crashed.metadata.pid = None;
    crashed.recovery_required = false;
    store.save_instance(crashed).await.unwrap();

    let preview_cr = client
        .post(url("/api/instances/inst/mods/impact/preview"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({"action": "disable", "file": "client.jar"}))
        .send()
        .await
        .unwrap();
    if preview_cr.status() == reqwest::StatusCode::ACCEPTED {
        tokio::time::timeout(std::time::Duration::from_secs(10), app.mod_operations().tasks.wait_idle()).await.unwrap();
    }
    let preview_cr_ready = client
        .post(url("/api/instances/inst/mods/impact/preview"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({"action": "disable", "file": "client.jar"}))
        .send()
        .await
        .unwrap();
    assert_eq!(preview_cr_ready.status(), reqwest::StatusCode::OK, "crashed preview: {}", preview_cr_ready.text().await.unwrap());
    let plan_cr: serde_json::Value = preview_cr_ready.json().await.unwrap();
    let cr_token = plan_cr["confirmation_token"].as_str().unwrap();

    let accepted = client
        .post(url("/api/instances/inst/mods/client.jar/disable"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({
            "action": "disable",
            "file": "client.jar",
            "confirmation_token": cr_token,
            "acknowledge_risks": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), reqwest::StatusCode::OK, "crashed commit: {}", accepted.text().await.unwrap());

    // A crashed instance whose old process may still exist is refused with
    // an honest Chinese message telling the operator to recover first.
    let mut unknown = store.get_instance("inst").await.unwrap();
    unknown.recovery_required = true;
    store.save_instance(unknown).await.unwrap();
    let refused = client
        .delete(url("/api/instances/inst/mods/client.jar.disabled"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({
            "action": "delete",
            "file": "client.jar.disabled",
            "confirmation_token": "dummy_token",
            "acknowledge_risks": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), reqwest::StatusCode::CONFLICT);
    let body: serde_json::Value = refused.json().await.unwrap();
    assert_eq!(body["error"], "state_conflict");
    assert!(body["message"].as_str().unwrap().contains("恢复"));
}

#[tokio::test]
async fn http_impact_enforces_tokens_risk_ack_and_stale_hash() {
    let _fixture_guard = operations::mutations::impact::lock_impact_http_fixture().await;
    let (base, app, _store, _temp) = http_fixture().await;
    operations::mutations::impact::install_test_transport(&app).await;
    let ctx = load_context(&app, "inst").await.unwrap();
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(10)).build().unwrap();
    let url = |path: &str| format!("{base}{path}");

    // Add a dependent mod so we can test residual risks and acknowledge_risks
    write_jar(
        &ctx.mods_dir(),
        "dep_mod.jar",
        &[("fabric.mod.json", fabric("dep_mod", "1.0.0", r#", "depends": {"plain": "*"}"#).as_slice())],
    );

    operations::mutations::impact::install_platform_transport(&app, &ctx, json!({
        "dep_mod.jar":{"dependencies":[{"project_id":"plain","dependency_type":"required"}]}
    })).await;
    // Diagnose so that the instance report includes dep_mod.jar
    app.request_mod_operation("inst", crate::mod_operations::Kind::Diagnose, "test").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), app.mod_operations().tasks.wait_idle()).await.unwrap();
    let diagnosis = app.mod_operations().tasks.current("inst", crate::mod_operations::Kind::Diagnose).unwrap();
    assert_eq!(diagnosis.status, crate::mod_operations::Status::Succeeded, "{diagnosis:?}");

    // 1. Commit without token -> 409 Conflict, files unchanged
    let no_token_resp = client
        .post(url("/api/instances/inst/mods/impact/commit"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({
            "action": "disable",
            "file": "plain.jar",
            "confirmation_token": "",
            "acknowledge_risks": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_token_resp.status(), reqwest::StatusCode::CONFLICT);
    assert!(ctx.mods_dir().join("plain.jar").exists());
    assert!(!ctx.mods_dir().join("plain.jar.disabled").exists());

    // 2. Preview plain.jar with dep_mod.jar unselected (cascade_files: [])
    let preview_resp = client
        .post(url("/api/instances/inst/mods/impact/preview"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({
            "action": "disable",
            "file": "plain.jar",
            "cascade_files": []
        }))
        .send().await.unwrap();
    assert_eq!(preview_resp.status(), reqwest::StatusCode::OK, "impact preview: {}", preview_resp.text().await.unwrap());
    let plan: serde_json::Value = preview_resp.json().await.unwrap();
    assert!(plan["requires_ack"] == true);
    assert!(!plan["residual_risks"].as_array().unwrap().is_empty());
    let token = plan["confirmation_token"].as_str().unwrap();

    // Commit without acknowledging risks -> 409 Conflict, files unchanged
    let unack_resp = client
        .post(url("/api/instances/inst/mods/impact/commit"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({
            "action": "disable",
            "file": "plain.jar",
            "cascade_files": [],
            "confirmation_token": token,
            "acknowledge_risks": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unack_resp.status(), reqwest::StatusCode::CONFLICT);
    let unack_err: serde_json::Value = unack_resp.json().await.unwrap();
    assert!(unack_err["message"].as_str().unwrap().contains("确认风险"), "unack commit: {unack_err}; busy={}; sync={:?}; diagnose={:?}", app.mod_operations().tasks.busy("inst"), app.mod_operations().tasks.current("inst", crate::mod_operations::Kind::Sync), app.mod_operations().tasks.current("inst", crate::mod_operations::Kind::Diagnose));
    assert!(ctx.mods_dir().join("plain.jar").exists());
    assert!(!ctx.mods_dir().join("plain.jar.disabled").exists());

    // 3. Stale hash: modify file on disk before committing
    let path = ctx.mods_dir().join("plain.jar");
    let orig_plain = std::fs::read(&path).unwrap();
    let before = std::fs::metadata(&path).unwrap();
    let mut tampered = orig_plain.clone();
    *tampered.last_mut().unwrap() ^= 1;
    std::fs::write(&path, tampered).unwrap();
    std::fs::File::options().write(true).open(&path).unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(before.modified().unwrap())).unwrap();
    let after = std::fs::metadata(&path).unwrap();
    assert_eq!(after.len(), before.len());
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());

    let stale_commit = client
        .post(url("/api/instances/inst/mods/impact/commit"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({
            "action": "disable",
            "file": "plain.jar",
            "cascade_files": [],
            "confirmation_token": token,
            "acknowledge_risks": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_commit.status(), reqwest::StatusCode::CONFLICT);
    let stale_err: serde_json::Value = stale_commit.json().await.unwrap();
    assert!(stale_err["message"].as_str().unwrap().contains("校验失败"), "{stale_err}");
    // plain.jar must not be disabled
    assert!(ctx.mods_dir().join("plain.jar").exists());
    assert!(!ctx.mods_dir().join("plain.jar.disabled").exists());

    // Restore file, now commit with acknowledged risks succeeds!
    std::fs::write(ctx.mods_dir().join("plain.jar"), orig_plain).unwrap();
    let ok_commit = client
        .post(url("/api/instances/inst/mods/impact/commit"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&serde_json::json!({
            "action": "disable",
            "file": "plain.jar",
            "cascade_files": [],
            "confirmation_token": token,
            "acknowledge_risks": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_commit.status(), reqwest::StatusCode::OK, "impact commit: {}", ok_commit.text().await.unwrap());
    assert!(!ctx.mods_dir().join("plain.jar").exists());
    assert!(ctx.mods_dir().join("plain.jar.disabled").exists());
    // dep_mod.jar was not selected, so it remains enabled
    assert!(ctx.mods_dir().join("dep_mod.jar").exists());
}

#[tokio::test]
async fn explicit_information_replaces_scan_refresh_and_cold_get_stays_read_only() {
    let (base, app, _store, _temp) = http_fixture().await;
    let ctx = load_context(&app, "inst").await.unwrap();
    let client = reqwest::Client::new();
    let body: serde_json::Value = client.get(format!("{base}/api/instances/inst/mods")).header("Cookie", "mcs_session=test").send().await.unwrap().json().await.unwrap();
    assert_eq!(body["mods"], json!([]));
    assert_eq!(body["counts"]["pending"], 3);
    assert!(!ctx.dir.join(".mcs/mod-metadata").exists());
    assert!(app.events("inst", 100).await.unwrap().is_empty());
    let old = client.post(format!("{base}/api/instances/inst/mods/scan")).header("Cookie", "mcs_session=test").header("Origin", "http://localhost:3000").header("X-MCS-Request", "1").json(&json!({"mode":"full"})).send().await.unwrap();
    assert_eq!(old.status(), reqwest::StatusCode::GONE);
    seed_info(&app).await;
    let body: serde_json::Value = client.get(format!("{base}/api/instances/inst/mods")).header("Cookie", "mcs_session=test").send().await.unwrap().json().await.unwrap();
    assert_eq!(body["mods"].as_array().unwrap().len(), 3);
    assert!(body["diagnostic"].is_null());
    assert!(body["mods"].as_array().unwrap().iter().all(|row| row["diagnosis"].is_null()));
    let desc = client.get(format!("{base}/api/instances/inst/mods/plain.jar/description?provider=modrinth")).header("Cookie", "mcs_session=test").send().await.unwrap();
    assert_eq!(desc.status(), reqwest::StatusCode::NOT_FOUND);
}
