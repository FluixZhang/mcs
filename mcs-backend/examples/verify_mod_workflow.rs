//! Real-mod workflow acceptance, confined to a new verification directory.
//! Usage: WORK_ROOT SOURCE_INSTANCE JAVA. Never starts Minecraft; registration
//! may run the trusted Java executable's version probe.
//! Copies real source jars (normalising disable suffixes only in the new copy),
//! checks source hashes again at the end, and uses the production protected APIs
//! in-process: no listening HTTP port, browser or frontend verification.
use std::{collections::{BTreeMap, HashMap}, path::{Path, PathBuf}, sync::Arc};
use mcs_backend::{application::{Application, ApplicationConfig, SqliteStore}, auth::{Actor, AuthError, Authenticator}, installer::{InstallResult, InstallReceipt, LaunchSpec}, modpack::ModLoaderType};
use axum::{Router, body::Body, http::{Request}};
use serde_json::{json, Value};
use tower::ServiceExt;

struct VerificationAuth;
#[async_trait::async_trait]
impl Authenticator for VerificationAuth {
    async fn authenticate(&self, _: &str) -> Result<Actor, AuthError> { Ok(Actor { sub: "verification".into(), username: "verification".into() }) }
}
// The host UID also owns container processes whose /proc/cwd is intentionally
// unreadable. Production's fail-closed inspector is not weakened: this embedded
// metadata-only fixture injects evidence ONLY for its fresh, owned directory.
struct OwnedNoLaunchInspector(PathBuf);
impl mcs_backend::application::ProcessInspector for OwnedNoLaunchInspector {
    fn ensure_stopped(&self, directory: &Path) -> Result<(), mcs_backend::application::AppError> {
        if directory.starts_with(&self.0) { Ok(()) } else { Err(mcs_backend::application::AppError::Invalid("verification inspector cannot inspect another instance".into())) }
    }
    fn identity(&self, _: u32) -> Option<String> { None }
}
fn enabled_name(name: &str) -> Option<String> {
    if name.ends_with(".jar.disabled") { Some(name.trim_end_matches(".disabled").into()) }
    else if name.ends_with(".jar.client-only-disabled") { Some(name.trim_end_matches(".client-only-disabled").into()) }
    else if name.ends_with(".jar") { Some(name.into()) } else { None }
}
fn inventory(dir: &Path) -> Result<BTreeMap<String, String>, Box<dyn std::error::Error>> {
    let mut rows = BTreeMap::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() { continue; }
        let name = entry.file_name().to_string_lossy().to_string();
        if enabled_name(&name).is_some() { rows.insert(name, mcs_backend::mod_scanner::hash_file(&entry.path())?.sha512); }
    }
    Ok(rows)
}
async fn call(router: &Router, method: &str, path: &str) -> Result<Value, Box<dyn std::error::Error>> {
    call_json(router, method, path, json!({})).await
}
async fn call_json(router: &Router, method: &str, path: &str, body: Value) -> Result<Value, Box<dyn std::error::Error>> {
    let request = Request::builder().method(method).uri(path).header("Cookie", "auth_session=verification").header("Origin", "http://verification.invalid").header("X-MCS-Request", "1").header("Content-Type", "application/json").body(Body::from(serde_json::to_vec(&body)?))?;
    let response = router.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024 * 1024).await?;
    let body: Value = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes)? };
    if !status.is_success() { return Err(format!("{method} {path}: {status}: {}", body["message"]).into()); }
    Ok(body)
}
async fn wait(router: &Router) -> Result<Value, Box<dyn std::error::Error>> {
    let mut last = String::new();
    loop {
        let status = call(router, "GET", "/api/instances/homestead-verification/mods/sync").await?;
        let view = json!({"sync":status["sync"]["status"],"phase":status["sync"]["phase"],"hashes":status["sync"]["hashed"],"completed":status["sync"]["completed"],"total":status["sync"]["total"],"failed":status["sync"]["failed"],"diagnosis":status["diagnosis"]["status"]}).to_string();
        if view != last { println!("{view}"); last = view; }
        let active = ["sync", "diagnosis"].iter().any(|key| matches!(status[*key]["status"].as_str(), Some("queued" | "running")));
        if !active { return Ok(status); }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}
async fn workflow(root: &Path, source: &Path, java: &Path, before: &BTreeMap<String, String>) -> Result<Value, Box<dyn std::error::Error>> {
    let instances = root.join("instances");
    let target = instances.join("homestead-verification");
    std::fs::create_dir_all(target.join("mods"))?;
    for name in before.keys() {
        let dest = target.join("mods").join(enabled_name(name).ok_or("bad source name")?);
        if dest.exists() { return Err("duplicate logical source filename; refusing to overwrite".into()); }
        std::fs::copy(source.join("mods").join(name), dest)?;
    }
    std::fs::copy(source.join("fabric-server-launch.jar"), target.join("fabric-server-launch.jar"))?;
    let java = java.canonicalize()?;
    let config = ApplicationConfig { database_path: root.join("state/mcs.sqlite3"), instances_root: instances, java_roots: vec![java.parent().and_then(Path::parent).ok_or("bad Java path")?.to_path_buf()] };
    let store = Arc::new(SqliteStore::open(&config.database_path).await?);
    eprintln!("verification: source copied; initializing isolated application");
    let app = Application::initialize_with_inspector(config, store, Arc::new(OwnedNoLaunchInspector(target.clone()))).await.map_err(|error| format!("verification application initialization: {error}"))?;
    eprintln!("verification: isolated application ready; registering stopped copy");
    if !["CURSE_FORGE_API_KEY", "CURSEFORGE_API_KEY"].iter().any(|name| std::env::var(name).ok().is_some_and(|value| !value.trim().is_empty())) {
        return Err("CurseForge key must be supplied privately through the environment".into());
    }
    app.register_install_result("Homestead isolated verification".into(), InstallResult {
        instance_id: "homestead-verification".into(),
        launch_spec: LaunchSpec { working_dir: target.clone(), java_path: java, jvm_args: vec!["-jar".into(), "fabric-server-launch.jar".into(), "nogui".into()], env: HashMap::new() },
        receipt: InstallReceipt { instance_id: "homestead-verification".into(), mc_version: "1.20.1".into(), loader: Some(ModLoaderType::Fabric), loader_version: Some("0.19.5".into()), server_jar_path: target.join("fabric-server-launch.jar"), installed_at: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis().to_string(), modpack_origin: None }, warnings: Vec::new(),
    }).await.map_err(|error| format!("verification instance registration: {error}"))?;
    let router = mcs_backend::api_mods::router(app.clone(), Arc::new(VerificationAuth), "http://verification.invalid".into());
    let initial = call(&router, "GET", "/api/instances/homestead-verification/mods").await?;
    assert_eq!(initial["mods"], json!([]));
    assert_eq!(initial["counts"]["pending"].as_u64(), Some(before.len() as u64));
    assert!(!target.join(".mcs/mod-metadata").exists());
    let mut status = Value::Null;
    for attempt in 1..=2 {
        println!("{}", json!({"action":"direct_diagnosis","attempt":attempt}));
        call(&router, "POST", "/api/instances/homestead-verification/mods/diagnostics").await?;
        status = wait(&router).await?;
        if status["diagnosis"]["status"] == "succeeded" { break; }
        println!("{}", json!({"action":"attempt_failed","sync_error":status["sync"]["error"],"diagnostic_error":status["diagnosis"]["error"]}));
    }
    if status["diagnosis"]["status"] != "succeeded" {
        std::fs::write(root.join("failed-status.json"), serde_json::to_vec_pretty(&status)?)?;
        return Err("real sync/diagnosis did not succeed; inspect isolated operation logs".into());
    }
    let inspected = call(&router, "GET", "/api/instances/homestead-verification/mods").await?;
    assert_eq!(inspected["counts"]["pending"], 0);
    let rows = inspected["mods"].as_array().ok_or("missing mods")?;
    let athena = rows.iter().find(|row| row["file"].as_str().unwrap_or("").to_lowercase().contains("athena")).ok_or("Athena missing")?;
    let skin = rows.iter().find(|row| row["file"].as_str().unwrap_or("").to_lowercase().contains("skinlayers")).ok_or("Skin Layers missing")?;
    assert!(!athena["diagnosis"]["metadata_assessment"]["required_by"].as_array().ok_or("Athena required_by missing")?.is_empty());
    let candidates = inspected["diagnostic"]["candidates"].as_array().ok_or("missing candidates")?;
    assert!(!candidates.contains(&athena["file"]));
    assert!(candidates.contains(&skin["file"]));
    std::fs::write(root.join("diagnosed-information.json"), serde_json::to_vec_pretty(&inspected)?)?;
    assert_eq!(inventory(&target.join("mods"))?.len(), before.len());
    assert!(inventory(&target.join("mods"))?.keys().all(|name| name.ends_with(".jar")), "read-only sync/diagnosis cannot toggle copied files");
    let preview = call(&router, "GET", "/api/instances/homestead-verification/mods/disable-clients/preview").await?;
    let confirmed_count = preview["total_count"].as_u64().ok_or("missing preview count")? as usize;
    let token = preview["confirmation_token"].as_str().ok_or("missing confirmation token")?;
    let disabled = call_json(&router, "POST", "/api/instances/homestead-verification/mods/disable-clients", json!({"confirmation_token":token})).await?;
    assert_eq!(disabled["disabled"].as_array().ok_or("missing disabled files")?.len(), confirmed_count);
    assert_eq!(inventory(&target.join("mods"))?.len(), before.len());
    assert!(target.join("mods").join(athena["file"].as_str().unwrap()).exists());
    let after_bulk = inventory(&target.join("mods"))?;
    let events = app.events("homestead-verification", 100).await?;
    let sync_events = events.iter().filter(|event| event.kind == "mod_sync").count();
    let diagnostic_events = events.iter().filter(|event| event.kind == "mod_diagnose").count();
    assert_eq!(sync_events, diagnostic_events);
    assert!(events.iter().filter(|event| event.kind.starts_with("mod_")).all(|event| event.log_id.is_some() && event.details["log_kind"] == "scan"));
    call(&router, "DELETE", "/api/instances/homestead-verification/mods/metadata").await?;
    let cleared = call(&router, "GET", "/api/instances/homestead-verification/mods").await?;
    assert_eq!(cleared["mods"], json!([])); assert!(cleared["diagnostic"].is_null());
    assert_eq!(after_bulk, inventory(&target.join("mods"))?, "clearing metadata cannot change mod files");
    let stored = app.get("homestead-verification").await?;
    assert_eq!(stored.metadata.state, mcs_backend::instance::InstanceState::Stopped); assert!(stored.metadata.pid.is_none());
    app.shutdown().await?;
    Ok(json!({"success":true,"real_jars":before.len(),"synced":rows.len(),"disabled_in_isolated_copy":confirmed_count,"athena":athena,"skin_layers":skin,"sync_events":sync_events,"diagnostic_events":diagnostic_events,"metadata_clear_preserved_jars":true,"game_started":false}))
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 3 { return Err("expected WORK_ROOT SOURCE_INSTANCE JAVA".into()); }
    let requested = PathBuf::from(&args[0]); let source = PathBuf::from(&args[1]); let java = PathBuf::from(&args[2]);
    let verification = Path::new("/data/srv/mcs/data/verification").canonicalize()?;
    if !requested.is_absolute() || requested.components().any(|part| matches!(part, std::path::Component::ParentDir | std::path::Component::CurDir)) { return Err("WORK_ROOT must be an absolute, non-traversing path".into()); }
    let parent = requested.parent().ok_or("missing parent")?.canonicalize()?;
    let root = parent.join(requested.file_name().ok_or("missing directory name")?);
    if !parent.starts_with(&verification) || root.exists() { return Err("WORK_ROOT must be a new directory under the verification root".into()); }
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(&root)?;
    let before = inventory(&source.join("mods"))?;
    std::fs::write(root.join("source-before.json"), serde_json::to_vec_pretty(&before)?)?;
    let result = workflow(&root, &source, &java, &before).await;
    let after = inventory(&source.join("mods"))?;
    std::fs::write(root.join("source-after.json"), serde_json::to_vec_pretty(&after)?)?;
    assert_eq!(before, after, "registered source instance must remain untouched");
    let summary = result?;
    std::fs::write(root.join("acceptance.json"), serde_json::to_vec_pretty(&summary)?)?;
    println!("{}", json!({"success":true,"real_jars":summary["real_jars"],"disabled_in_isolated_copy":summary["disabled_in_isolated_copy"],"source_unchanged":true,"game_started":false}));
    Ok(())
}
