use super::*;
use std::io::Write;

const LOADER: &str = "libraries/net/neoforged/fancymodloader/loader/3.0.45/loader-3.0.45.jar";
const SECURE: &str = "libraries/cpw/mods/securejarhandler/3.0.8/securejarhandler-3.0.8.jar";
const ARGS: &str = "libraries/net/neoforged/neoforge/20.6.144/unix_args.txt";
fn jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
fn contract_fixture(name: &str) -> Vec<u8> {
    let mut archive = zip::ZipArchive::new(Cursor::new(include_bytes!("fixtures/contracts.zip").as_slice())).unwrap();
    let mut bytes = Vec::new();
    archive.by_name(name).unwrap().read_to_end(&mut bytes).unwrap();
    bytes
}
fn runtime(root: &Path) {
    let manifest = b"Manifest-Version: 1.0\nAutomatic-Module-Name: fml_loader\nFMLModType: LIBRARY\nBuild-Number: 3.0.45\nImplementation-Version: 3.0\n\n";
    let services = b"net.neoforged.fml.javafmlmod.FMLJavaModLanguageProvider\nnet.neoforged.fml.lowcodemod.LowCodeModLanguageProvider\n";
    let mut entries = vec![("META-INF/MANIFEST.MF", manifest.to_vec()), ("META-INF/services/net.neoforged.neoforgespi.language.IModLanguageLoader", services.to_vec())];
    entries.extend(FML_CONTRACT.iter().map(|(name, _)| (*name, contract_fixture(name))));
    let bytes = jar(&entries.iter().map(|(name, bytes)| (*name, bytes.as_slice())).collect::<Vec<_>>());
    let mut secure: Vec<_> = MODULE_CONTRACT.iter().map(|(name, _)| (*name, contract_fixture(name))).collect();
    secure.push(("module-info.class", contract_fixture("securejar/module-info.class")));
    let secure = jar(&secure.iter().map(|(name, bytes)| (*name, bytes.as_slice())).collect::<Vec<_>>());
    for (path, bytes) in [(LOADER, bytes), (SECURE, secure),
        (ARGS, format!("-p {SECURE}\n-DlegacyClassPath={LOADER}\ncpw.mods.bootstraplauncher.BootstrapLauncher\n--launchTarget forgeserver\n--fml.fmlVersion 3.0.45\n").into_bytes())] {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
}

#[tokio::test]
async fn selected_neoforge_module_version_is_not_manifest_or_distribution_and_is_context_bound() {
    let (app, _temp) = super::super::tests::application_fixture(ModLoaderType::NeoForge).await;
    let mut instance = app.get("instance").await.unwrap();
    let dir = instance.metadata.instance_dir.clone();
    runtime(&dir);
    instance.metadata.launch_spec.jvm_args = vec![format!("@{ARGS}")];
    let root = open_directory_nofollow(&dir).unwrap();
    let evidence = collect(&instance, &root).unwrap();
    assert_eq!(evidence.versions, [("javafml".into(), "3.0.45".into()), ("lowcodefml".into(), "3.0.45".into())]);
    // An unselected runtime never supplies evidence.
    instance.metadata.launch_spec.jvm_args.clear();
    assert!(collect(&instance, &root).unwrap().versions.is_empty());
    instance.metadata.launch_spec.jvm_args = vec![format!("@{ARGS}")];
    std::fs::write(dir.join(LOADER), b"invalid selected runtime").unwrap();
    let changed = collect(&instance, &root).unwrap();
    assert!(changed.versions.is_empty());
    assert_ne!(changed.fingerprint, evidence.fingerprint);
    runtime(&dir);
    std::fs::write(dir.join(SECURE), b"invalid module version provider").unwrap();
    assert!(collect(&instance, &root).unwrap().versions.is_empty());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn unknown_for_symlinks_hardlinks_missing_ambiguous_oversize_and_replaced_root() {
    let (app, _temp) = super::super::tests::application_fixture(ModLoaderType::NeoForge).await;
    let mut instance = app.get("instance").await.unwrap();
    let dir = instance.metadata.instance_dir.clone();
    runtime(&dir);
    instance.metadata.launch_spec.jvm_args = vec![format!("@{ARGS}")];
    let root = open_directory_nofollow(&dir).unwrap();
    let jar = dir.join(LOADER);
    let saved = dir.join("saved.jar");
    std::fs::rename(&jar, &saved).unwrap();
    assert!(collect(&instance, &root).unwrap().versions.is_empty());
    std::os::unix::fs::symlink(&saved, &jar).unwrap();
    assert!(collect(&instance, &root).unwrap().versions.is_empty());
    std::fs::remove_file(&jar).unwrap();
    std::fs::hard_link(&saved, &jar).unwrap();
    assert!(collect(&instance, &root).unwrap().versions.is_empty());
    std::fs::remove_file(&jar).unwrap();
    std::fs::rename(&saved, &jar).unwrap();
    instance.metadata.launch_spec.jvm_args.push(format!("-DlegacyClassPath={LOADER}"));
    assert!(collect(&instance, &root).unwrap().versions.is_empty());
    instance.metadata.launch_spec.jvm_args.pop();
    File::options().write(true).open(dir.join(ARGS)).unwrap().set_len(128 * 1024 + 1).unwrap();
    assert!(collect(&instance, &root).unwrap().versions.is_empty());
    runtime(&dir);
    let renamed = dir.with_file_name("old-instance");
    std::fs::rename(&dir, &renamed).unwrap();
    std::fs::create_dir(&dir).unwrap();
    assert!(collect(&instance, &root).is_err());
    std::fs::remove_dir(&dir).unwrap();
    std::fs::rename(&renamed, &dir).unwrap();
    app.shutdown().await.unwrap();
}

#[test]
fn bounded_reader_rejects_fifo_directory_parent_symlink_and_byte_overflow_without_workers() {
    use std::os::unix::ffi::OsStrExt;
    let temp = tempfile::tempdir().unwrap();
    let root = open_directory_nofollow(temp.path()).unwrap();
    let fifo = std::ffi::CString::new(temp.path().join("fifo.jar").as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let started = std::time::Instant::now();
    assert!(read_at(&root, "fifo.jar", 128).is_err());
    assert!(started.elapsed() < std::time::Duration::from_secs(1), "O_NONBLOCK must precede fstat");
    std::fs::create_dir(temp.path().join("directory.jar")).unwrap();
    assert!(read_at(&root, "directory.jar", 128).is_err());
    std::fs::write(temp.path().join("bytes"), [1; 129]).unwrap();
    assert!(read_at(&root, "bytes", 128).is_err());
    assert!(read_at(&root, "../bytes", 128).is_err());
    std::os::unix::fs::symlink(temp.path(), temp.path().join("link")).unwrap();
    assert!(read_at(&root, "link/bytes", 1024).is_err());
}

#[tokio::test]
async fn selected_custom_language_service_or_langprovider_is_unknown_not_latest_library_search() {
    let (app, _temp) = super::super::tests::application_fixture(ModLoaderType::NeoForge).await;
    let mut instance = app.get("instance").await.unwrap();
    let dir = instance.metadata.instance_dir.clone();
    runtime(&dir);
    instance.metadata.launch_spec.jvm_args = vec![format!("@{ARGS}")];
    let root = open_directory_nofollow(&dir).unwrap();
    for bytes in [jar(&[("META-INF/services/net.neoforged.neoforgespi.language.IModLanguageLoader", b"custom.Provider")]),
        jar(&[("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\nFMLModType: LANGPROVIDER\n\n")]), jar(&[("module-info.class", b"module references net/neoforged/neoforgespi/language/IModLanguageLoader")])] {
        std::fs::write(dir.join("custom.jar"), bytes).unwrap();
        assert!(!collect(&instance, &root).unwrap().versions.is_empty(), "unselected jar is not authority");
        let original = std::fs::read_to_string(dir.join(ARGS)).unwrap();
        std::fs::write(dir.join(ARGS), original.replace(&format!("-DlegacyClassPath={LOADER}"), &format!("-DlegacyClassPath={LOADER}:custom.jar"))).unwrap();
        assert!(collect(&instance, &root).unwrap().versions.is_empty());
        std::fs::write(dir.join(ARGS), original).unwrap();
    }
    app.shutdown().await.unwrap();
}

fn mod_jar(id: &str, range: &str) -> Vec<u8> {
    jar(&[("META-INF/neoforge.mods.toml", format!("modLoader=\"javafml\"\nloaderVersion=\"{range}\"\n[[mods]]\nmodId=\"{id}\"\nversion=\"1.0\"\n").as_bytes())])
}

async fn wait(svc: &super::super::Service, id: &str, root: &Path) -> super::super::types::Task {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            let task = svc.get_task("instance", id, root).unwrap();
            if !task.status.active() && !svc.busy("instance") { break task; }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.unwrap()
}
async fn upload(app: &std::sync::Arc<crate::application::Application>, name: &str, bytes: &[u8]) -> super::super::types::Plan {
    let svc = &app.mod_operations().additions;
    let root = app.get("instance").await.unwrap().metadata.instance_dir;
    let (task, admission) = svc.reserve_upload_slot("instance").await.unwrap();
    std::fs::write(admission.staging.as_ref().unwrap().file_path(name), bytes).unwrap();
    svc.launch_upload_inspect(admission, name.into(), bytes.len() as u64,
        format!("{:x}", sha1::Sha1::digest(bytes)), format!("{:x}", sha2::Sha512::digest(bytes)), Some("owner".into()));
    let done = wait(svc, &task.id, &root).await;
    assert_eq!(done.status, super::super::types::TaskStatus::Succeeded, "{:?}", done.error);
    done.plan.unwrap()
}

#[tokio::test]
async fn neoforge_version_override_requires_explicit_ack_before_publication() {
    use super::super::types::{CommitRequest, TaskStatus};
    let _fixture = super::super::community::lock_validation_fixture().await;
    let (app, _temp) = super::super::tests::application_fixture_with_launch(ModLoaderType::NeoForge,
        vec![format!("@{ARGS}")], Some(("1.20.6", "20.6.144"))).await;
    for provider in ["mods_modrinth_enabled", "mods_curseforge_enabled"] {
        app.config_store().set("fetcher", provider, crate::config::ConfigValue::Boolean(false)).await.unwrap();
    }
    let dir = app.get("instance").await.unwrap().metadata.instance_dir;
    runtime(&dir);
    let bytes = jar(&[("META-INF/neoforge.mods.toml", br#"modLoader="javafml"
loaderVersion="[2,)"
[[mods]]
modId="version_fixture"
version="1.0"
[[dependencies.version_fixture]]
modId="neoforge"
type="required"
versionRange="[20.6.115]"
"#)]);
    let plan = upload(&app, "version-fixture.jar", &bytes).await;
    assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
    let risk = plan.risks.iter().find(|r| r.code == "neoforge_version_mismatch").unwrap();
    assert!(risk.message.contains("20.6.144") && risk.message.contains("20.6.115"), "{}", risk.message);
    let commit = |acknowledge_risks| CommitRequest { plan_id: plan.plan_id.clone(), confirmation_token: plan.confirmation_token.clone(), acknowledge_risks };
    let svc = &app.mod_operations().additions;
    assert!(svc.commit_plan("instance", commit(vec![]), Some("owner".into())).await.is_err());
    assert!(!dir.join("mods/version-fixture.jar").exists());
    let task = svc.commit_plan("instance", commit(vec![risk.code.clone()]), Some("owner".into())).await.unwrap();
    let done = wait(svc, &task.id, &dir).await;
    assert_eq!(done.status, TaskStatus::Succeeded, "{:?}", done.error);
    assert_eq!(std::fs::read(dir.join("mods/version-fixture.jar")).unwrap(), bytes);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn neoforge_language_match_mismatch_unknown_install_again_migrates_facts_and_rejects_old_confirmation() {
    use super::super::types::{CommitRequest, TaskStatus};
    let _fixture = super::super::community::lock_validation_fixture().await;
    let (app, _temp) = super::super::tests::application_fixture_with_launch(ModLoaderType::NeoForge,
        vec![format!("@{ARGS}")], Some(("1.20.6", "20.6.144"))).await;
    for provider in ["mods_modrinth_enabled", "mods_curseforge_enabled"] {
        app.config_store().set("fetcher", provider, crate::config::ConfigValue::Boolean(false)).await.unwrap();
    }
    let dir = app.get("instance").await.unwrap().metadata.instance_dir;
    runtime(&dir);
    let svc = &app.mod_operations().additions;
    let commit = |plan: &super::super::types::Plan| CommitRequest { plan_id: plan.plan_id.clone(), confirmation_token: plan.confirmation_token.clone(), acknowledge_risks: vec![] };
    let first = upload(&app, "appleskin-fixture.jar", &mod_jar("appleskin_fixture", "[2,)")).await;
    assert!(first.risks.is_empty(), "{:?}", first.risks);
    assert!(first.blockers.is_empty(), "{:?}", first.blockers);
    let args = std::fs::read(dir.join(ARGS)).unwrap();
    std::fs::OpenOptions::new().append(true).open(dir.join(ARGS)).unwrap().write_all(b"# evidence changed\n").unwrap();
    assert!(svc.commit_plan("instance", commit(&first), Some("owner".into())).await.unwrap_err().contains("环境"));
    assert!(!dir.join("mods/appleskin-fixture.jar").exists());
    std::fs::write(dir.join(ARGS), args).unwrap();
    let task = svc.commit_plan("instance", commit(&first), Some("owner".into())).await.unwrap();
    let done = wait(svc, &task.id, &dir).await;
    assert_eq!(done.status, TaskStatus::Succeeded, "{:?}", done.error);
    assert!(done.refresh_error.is_none(), "{:?}", done.refresh_error);
    app.mod_operations().tasks.wait_idle().await;
    let root = app.pin_mod_write_instance("instance").await.unwrap();
    let (_, rows, _) = super::super::community::verified_snapshot(&app, "instance", &root).await.unwrap();
    assert_eq!(rows[0].metadata.language_requirements, Some(vec![("javafml".into(), "[2,)".into())]));
    assert_eq!(rows[0].metadata.server_language_requirements, rows[0].metadata.language_requirements);
    // Simulate an old full-facts report. New prepare may run Diagnose; commit may not.
    let report_path = dir.join(".mcs/mod-diagnostics/latest.json");
    let mut report: serde_json::Value = serde_json::from_slice(&std::fs::read(&report_path).unwrap()).unwrap();
    report["facts_parser_version"] = serde_json::json!(crate::mod_scanner::PARSER_VERSION - 1);
    report["local_facts"][0]["metadata"].as_object_mut().unwrap().remove("server_language_requirements");
    std::fs::write(&report_path, serde_json::to_vec(&report).unwrap()).unwrap();
    assert!(super::super::community::verified_snapshot(&app, "instance", &root).await.is_err());
    let second = upload(&app, "second.jar", &mod_jar("second", "[3.0.40,3.0.50)")).await;
    assert!(second.risks.is_empty(), "constraints must survive install/diagnosis/migration: {:?}", second.risks);
    assert!(second.blockers.is_empty(), "module version, not Implementation-Version: {:?}", second.blockers);
    let refreshed: serde_json::Value = serde_json::from_slice(&std::fs::read(&report_path).unwrap()).unwrap();
    assert_eq!(refreshed["facts_parser_version"], crate::mod_scanner::PARSER_VERSION);
    assert_eq!(refreshed["local_facts"][0]["metadata"]["server_language_requirements"], serde_json::json!([["javafml", "[2,)"]]));
    let selected_runtime = std::fs::read(dir.join(LOADER)).unwrap();
    std::fs::write(dir.join(LOADER), b"unknown-runtime").unwrap();
    assert!(svc.commit_plan("instance", commit(&second), Some("owner".into())).await.unwrap_err().contains("环境"));
    let unknown = upload(&app, "unknown.jar", &mod_jar("unknown", "[2,)")).await;
    assert!(unknown.risks.iter().any(|r| r.code == "loader_language_version_unknown"));
    assert!(!unknown.risks.iter().any(|r| r.code == "installed_language_requirements_unknown"));
    std::fs::write(dir.join(LOADER), selected_runtime).unwrap();
    let mismatch = upload(&app, "mismatch.jar", &mod_jar("mismatch", "[4,)")).await;
    assert!(mismatch.blockers.iter().any(|s| s.contains("javafml") && s.contains("不兼容")), "{:?}", mismatch.blockers);
    assert!(!dir.join("mods/second.jar").exists());
    app.shutdown().await.unwrap();
}

#[test]
fn same_manifest_with_changed_provider_code_is_unknown_and_ordinary_modules_are_not_providers() {
    let temp = tempfile::tempdir().unwrap();
    runtime(temp.path());
    let original = std::fs::read(temp.path().join(LOADER)).unwrap();
    assert!(provider_contract(&original, "3.0.45"));
    let mut archive = zip::ZipArchive::new(Cursor::new(&original)).unwrap();
    let mut changed = Vec::new();
    for index in 0..archive.len() {
        let mut file = archive.by_index(index).unwrap();
        let name = file.name().to_owned();
        let mut bytes = Vec::new(); file.read_to_end(&mut bytes).unwrap();
        if name == FML_CONTRACT[0].0 { bytes = b"different provider.version implementation".to_vec(); }
        changed.push((name, bytes));
    }
    let bytes = jar(&changed.iter().map(|(name, bytes)| (name.as_str(), bytes.as_slice())).collect::<Vec<_>>());
    assert!(!provider_contract(&bytes, "3.0.45"));
    for source in ["asm/module-info.class", "securejar/module-info.class"] {
        let module = contract_fixture(source);
        let bytes = jar(&[("module-info.class", &module)]);
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        assert!(!crate::modmeta::module_declares_language_provider(&mut archive), "ordinary module {source}");
    }
    let mut duplicate = jar(&[("one", b"a"), ("two", b"b")]);
    for index in (0..duplicate.len().saturating_sub(2)).collect::<Vec<_>>() {
        if &duplicate[index..index + 3] == b"two" { duplicate[index..index + 3].copy_from_slice(b"one"); }
    }
    assert!(runtime_archive(&duplicate, 4096).is_none(), "duplicate central names cannot be hidden by ZIP indexing");
}

#[tokio::test]
async fn bootstrap_ignore_and_merge_settings_cannot_change_the_proved_fml_module() {
    let (app, _temp) = super::super::tests::application_fixture(ModLoaderType::NeoForge).await;
    let mut instance = app.get("instance").await.unwrap();
    let dir = instance.metadata.instance_dir.clone();
    runtime(&dir);
    let root = open_directory_nofollow(&dir).unwrap();
    instance.metadata.launch_spec.jvm_args = vec!["-DignoreList=asm,securejarhandler,bootstraplauncher,".into(),
        "-DmergeModules=jna-5.14.0.jar,jna-platform-5.14.0.jar".into(), format!("@{ARGS}")];
    assert!(!collect(&instance, &root).unwrap().versions.is_empty(), "ordinary ASM ignores and JNA merges retain FML evidence");
    for setting in ["-DignoreList=loader", "-DignoreList=", "-DignoreList=asm,,securejarhandler",
        "-DmergeModules=other-99.jar,loader-3.0.45.jar", "-DmergeModules=loader-3.0.45.jar,other.jar", "-DlegacyClassPath.file=override.txt"] {
        instance.metadata.launch_spec.jvm_args = vec![setting.into(), format!("@{ARGS}")];
        audit::begin();
        let evidence = collect(&instance, &root).unwrap();
        let trace = audit::end();
        assert!(evidence.versions.is_empty(), "unsafe selection accepted: {setting}");
        assert!(trace.reasons.contains("bootstrap_ignores_merges_or_overrides_selected_fml"));
    }
    app.shutdown().await.unwrap();
}
