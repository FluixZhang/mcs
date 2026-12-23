//! Isolated backend API verification harness (not browser/game/full acceptance).
//!
//! Confined entirely to an isolated WORK_ROOT under /data/srv/build/mcs/.test-data/verification/mod-management/.
//! Never starts Minecraft; tests in-process via axum Router oneshot without external HTTP listening ports.
//! Run only with explicit authorization: TMPDIR=WORK_ROOT/tmp must be set before
//! process startup; WORK_ROOT itself must not exist. Java is confined to the managed
//! runtimes/java tree. Fixture mode may still use backend metadata-enrichment network
//! calls; --community additionally downloads real Chipped/dependency artifacts.
//! Verifies:
//! 1. Authentication (401 on missing session) and CSRF protection (403 on missing X-MCS-Request or bad Origin).
//! 2. Custom Fabric (0.16.x) and NeoForge (21.1.x) single-file multipart jar upload, plan review, confirmation,
//!    filesystem commitment into mods/, and timeline event logs.
//! 3. Rejection invariants: wrong loader mismatch, duplicate filename, duplicate hash with distinct name,
//!    corrupt/invalid ZIP archives, and directory traversal filenames. Supports 3 valid rejection paths
//!    (direct 400/409, async task failed, or plan blockers + commit 409); never treats 404 as rejected.
//! 4. Token validation: rejection of real post-select old tokens and stale tokens, expired plans without write.
//! 5. Cancellation invariants: avoids false cancellation on already-completed tasks (must return 409),
//!    and verifies active task cancellation sets cancel_requested with terminal state and zero filesystem mutations.
//! 6. Dependency-aware impact preview: target/provider fixture relationship, rejection on unacknowledged risk,
//!    cascading disable and cascading delete execution, followed by state scans.
//! 7. Auto-synchronization: initial baseline sampling before external write, verifies new task with
//!    source `filesystem_change` and succeeded diagnosis status.
//! 8. Lifecycle invariants: instances strictly maintain Stopped state with PID none throughout.
//! 9. Real Modrinth Chipped integration (--community) with dynamic canonical BAscRYKm + MC 1.21.1 + loader
//!    version resolution for BOTH Fabric and NeoForge, dependency preview, strict nlink == 1, and sha512 verification.

// The verification harness mirrors the router helpers it exercises and takes
// their explicit parameters on purpose; both lints are style-only here.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{
    collections::{BTreeMap, HashMap},
    io::{Cursor, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use mcs_backend::{
    application::{Application, ApplicationConfig, SqliteStore},
    auth::{Actor, AuthError, Authenticator},
    installer::{InstallReceipt, InstallResult, LaunchSpec},
    instance::InstanceState,
    modpack::ModLoaderType,
};
use serde_json::{json, Value};
use tower::ServiceExt;
use zip::write::SimpleFileOptions;

const DEFAULT_ORIGIN: &str = "http://verification.invalid";
const DEFAULT_COOKIE: &str = "mcs_session=verification";
const DEFAULT_CSRF: &str = "1";

// ---------------------------------------------------------------------------
// Security & Process Fixtures
// ---------------------------------------------------------------------------

struct VerificationAuth;

#[async_trait::async_trait]
impl Authenticator for VerificationAuth {
    async fn authenticate(&self, _: &str) -> Result<Actor, AuthError> {
        Ok(Actor {
            sub: "verification-actor".into(),
            username: "verification-user".into(),
        })
    }
}

/// Test-only no-launch inspector, confined to the two newly registered fixtures.
/// No production router or lifecycle start handler is mounted by this example.
struct OwnedNoLaunchInspector(PathBuf);

impl mcs_backend::application::ProcessInspector for OwnedNoLaunchInspector {
    fn ensure_stopped(&self, directory: &Path) -> Result<(), mcs_backend::application::AppError> {
        if directory.parent() == Some(self.0.as_path())
            && matches!(directory.file_name().and_then(|n| n.to_str()), Some("verify-fabric-1211" | "verify-neoforge-1211"))
            && directory.canonicalize().ok().as_deref() == Some(directory)
        {
            Ok(())
        } else {
            Err(mcs_backend::application::AppError::Invalid(
                "verification inspector cannot inspect another instance".into(),
            ))
        }
    }

    fn identity(&self, _: u32) -> Option<String> {
        None
    }
}

// ---------------------------------------------------------------------------
// Synthetic Mod Jar Builders
// ---------------------------------------------------------------------------

fn create_jar(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut buffer = Vec::new();
    let mut zip = zip::ZipWriter::new(Cursor::new(&mut buffer));
    for (name, bytes) in entries {
        zip.start_file(name.to_string(), SimpleFileOptions::default())?;
        zip.write_all(bytes)?;
    }
    zip.finish()?;
    Ok(buffer)
}

fn fixture_fabric_mod(
    id: &str,
    name: &str,
    version: &str,
    extra_deps: Option<HashMap<&str, &str>>,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut dep_map = json!({
        "minecraft": ">=1.21.1",
        "fabricloader": ">=0.16.0"
    });
    if let Some(extra) = extra_deps {
        for (k, v) in extra {
            dep_map[k] = json!(v);
        }
    }
    let manifest = json!({
        "schemaVersion": 1,
        "id": id,
        "version": version,
        "name": name,
        "environment": "*",
        "depends": dep_map
    });
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    create_jar(&[("fabric.mod.json", &manifest_bytes)])
}

fn fixture_neoforge_mod(
    id: &str,
    name: &str,
    version: &str,
    extra_deps: Option<HashMap<&str, &str>>,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut toml = format!(
        "modLoader=\"javafml\"\nloaderVersion=\"[2,)\"\nlicense=\"MIT\"\n\n[[mods]]\nmodId=\"{id}\"\nversion=\"{version}\"\ndisplayName=\"{name}\"\n\n[[dependencies.{id}]]\nmodId=\"neoforge\"\ntype=\"required\"\nversionRange=\"[21.1,)\"\nordering=\"NONE\"\nside=\"BOTH\"\n"
    );
    if let Some(extra) = extra_deps {
        for (dep_id, dep_ver) in extra {
            toml.push_str(&format!(
                "\n[[dependencies.{id}]]\nmodId=\"{dep_id}\"\ntype=\"required\"\nversionRange=\"{dep_ver}\"\nordering=\"NONE\"\nside=\"BOTH\"\n"
            ));
        }
    }
    create_jar(&[("META-INF/neoforge.mods.toml", toml.as_bytes())])
}

// ---------------------------------------------------------------------------
// HTTP Request Helpers
// ---------------------------------------------------------------------------

struct HttpResponse {
    status: StatusCode,
    body: Value,
    #[allow(dead_code)]
    raw: Vec<u8>,
}

async fn raw_request(
    router: &Router,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    origin: Option<&str>,
    csrf: Option<&str>,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(c) = cookie {
        builder = builder.header("Cookie", c);
    }
    if let Some(o) = origin {
        builder = builder.header("Origin", o);
    }
    if let Some(t) = csrf {
        builder = builder.header("X-MCS-Request", t);
    }
    if let Some(ct) = content_type {
        builder = builder.header("Content-Type", ct);
    }
    let req = builder.body(Body::from(body))?;
    let resp = tokio::time::timeout(Duration::from_secs(180), router.clone().oneshot(req)).await??;
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024 * 1024).await?.to_vec();
    let val: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok(HttpResponse {
        status,
        body: val,
        raw: bytes,
    })
}

async fn api_get(router: &Router, uri: &str) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    raw_request(
        router,
        "GET",
        uri,
        Some(DEFAULT_COOKIE),
        Some(DEFAULT_ORIGIN),
        Some(DEFAULT_CSRF),
        None,
        Vec::new(),
    )
    .await
}

async fn api_post_json(
    router: &Router,
    uri: &str,
    payload: &Value,
) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    let body = serde_json::to_vec(payload)?;
    raw_request(
        router,
        "POST",
        uri,
        Some(DEFAULT_COOKIE),
        Some(DEFAULT_ORIGIN),
        Some(DEFAULT_CSRF),
        Some("application/json"),
        body,
    )
    .await
}

fn format_multipart(field_name: &str, filename: &str, file_bytes: &[u8]) -> (String, Vec<u8>) {
    let boundary = "----VerificationMultipartBoundary9876543210";
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"{field_name}\"; filename=\"{filename}\"\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(b"Content-Type: application/java-archive\r\n\r\n");
    body.extend_from_slice(file_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

async fn api_post_multipart(
    router: &Router,
    uri: &str,
    field_name: &str,
    filename: &str,
    data: &[u8],
) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    let (content_type, body) = format_multipart(field_name, filename, data);
    raw_request(
        router,
        "POST",
        uri,
        Some(DEFAULT_COOKIE),
        Some(DEFAULT_ORIGIN),
        Some(DEFAULT_CSRF),
        Some(&content_type),
        body,
    )
    .await
}

// ---------------------------------------------------------------------------
// Polling & Asynchronous Synchronization Helpers
// ---------------------------------------------------------------------------

async fn wait_sync_idle(
    router: &Router,
    instance_id: &str,
    timeout_secs: u64,
) -> Result<Value, Box<dyn std::error::Error>> {
    let start = Instant::now();
    let url = format!("/api/instances/{instance_id}/mods/sync");
    loop {
        if start.elapsed() > Duration::from_secs(timeout_secs) {
            return Err(format!("timeout waiting for sync idle on {instance_id}").into());
        }
        let res = api_get(router, &url).await?;
        assert_eq!(res.status, StatusCode::OK, "sync status: {}", res.body);
        let mut active = false;
        for kind in ["sync", "diagnosis"] {
            match res.body[kind]["status"].as_str() {
                Some("queued" | "running") => active = true,
                Some("succeeded") => {},
                None if res.body[kind].is_null() => {},
                _ => return Err(format!("unexpected/failed {kind} task: {}", res.body[kind]).into()),
            }
        }
        if !active { return Ok(res.body); }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

async fn wait_addition_task(
    router: &Router,
    instance_id: &str,
    task_id: &str,
    timeout_secs: u64,
) -> Result<Value, Box<dyn std::error::Error>> {
    let start = Instant::now();
    let url = format!("/api/instances/{instance_id}/mods/additions/tasks/{task_id}");
    loop {
        if start.elapsed() > Duration::from_secs(timeout_secs) {
            return Err(format!("timeout waiting for additions task {task_id}").into());
        }
        let res = api_get(router, &url).await?;
        assert_eq!(res.status, StatusCode::OK, "addition task lookup {task_id}: {}", res.body);
        assert_eq!(res.body["id"], task_id);
        match res.body["status"].as_str() {
            Some("succeeded" | "failed" | "cancelled") => {
                if res.body["status"] != "succeeded" {
                    eprintln!("verification: terminal additions task {task_id}: status={} phase={} error={} blockers={}",
                        res.body["status"], res.body["phase"], res.body["error"], res.body["plan"]["blockers"]);
                }
                if res.body["status"] == "succeeded" && res.body["kind"] == "install" {
                    assert!(res.body["refresh_error"].is_null(), "install refresh failed: {}", res.body);
                    assert!(!res.body["changed_files"].as_array().ok_or("successful install missing changed_files")?.is_empty());
                    let native = api_get(router, &format!("/api/instances/{instance_id}/mods/sync")).await?;
                    assert_eq!(native.status, StatusCode::OK, "{}", native.body);
                    let followup = &native.body["diagnosis"];
                    assert_eq!(followup["source"], "additions_install_followup", "missing install follow-up: {}", native.body);
                    let followup_id = followup["id"].as_str().ok_or("install follow-up missing id")?;
                    let completed = wait_operation(router, instance_id, "diagnosis", followup_id, 120).await?;
                    eprintln!("verification: install {task_id} follow-up completed: {}", completed);
                }
                return Ok(res.body);
            }
            Some("queued" | "running") => {},
            _ => return Err(format!("invalid additions task status: {}", res.body).into()),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn wait_operation(
    router: &Router,
    instance_id: &str,
    kind: &str,
    task_id: &str,
    timeout_secs: u64,
) -> Result<Value, Box<dyn std::error::Error>> {
    let start = Instant::now();
    loop {
        let res = api_get(router, &format!("/api/instances/{instance_id}/mods/sync")).await?;
        assert_eq!(res.status, StatusCode::OK, "operation status: {}", res.body);
        let task = &res.body[kind];
        if task["id"].as_str() == Some(task_id) {
            match task["status"].as_str() {
                Some("succeeded") => return Ok(task.clone()),
                Some("failed" | "cancelled") => return Err(format!("operation {task_id}: {task}").into()),
                Some("queued" | "running") => {},
                _ => return Err(format!("invalid operation status: {task}").into()),
            }
        }
        if start.elapsed() >= Duration::from_secs(timeout_secs) {
            return Err(format!("timeout waiting for exact {kind} task {task_id}; latest={}", res.body).into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn wait_impact_preview(
    router: &Router,
    instance_id: &str,
    body: &Value,
    timeout_secs: u64,
) -> Result<Value, Box<dyn std::error::Error>> {
    // Prepare a fresh diagnosis ONCE, then poll that exact task, never replay a write.
    wait_sync_idle(router, instance_id, timeout_secs).await?;
    let diagnosis = api_post_json(router, &format!("/api/instances/{instance_id}/mods/diagnostics"), &json!({})).await?;
    assert_eq!(diagnosis.status, StatusCode::ACCEPTED, "{}", diagnosis.body);
    let id = diagnosis.body["id"].as_str().ok_or("diagnosis response missing id")?;
    wait_operation(router, instance_id, "diagnosis", id, timeout_secs).await?;
    let res = api_post_json(router, &format!("/api/instances/{instance_id}/mods/impact/preview"), body).await?;
    if res.status == StatusCode::ACCEPTED {
        let id = res.body["task"]["id"].as_str().ok_or("preparing preview missing task.id")?;
        wait_operation(router, instance_id, "diagnosis", id, timeout_secs).await?;
        // This API has no GET plan endpoint. Do not silently submit the POST again.
        return Err("impact preview unexpectedly required another diagnosis after a completed fresh diagnosis; polled to completion without replaying POST".into());
    }
    assert_eq!(res.status, StatusCode::OK, "impact preview: {}", res.body);
    Ok(res.body)
}

fn inventory(dir: &Path) -> Result<BTreeMap<String, String>, Box<dyn std::error::Error>> {
    use std::os::unix::fs::MetadataExt;
    fn visit(root: &Path, dir: &Path, rows: &mut BTreeMap<String, String>) -> Result<(), Box<dyn std::error::Error>> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            let meta = std::fs::symlink_metadata(&path)?;
            let name = path.strip_prefix(root)?.to_str().ok_or("non-UTF8 inventory path")?.to_owned();
            let identity = format!("{}:{}:{}:{}:{}", meta.dev(), meta.ino(), meta.mode(), meta.nlink(), meta.len());
            if meta.is_file() {
                rows.insert(name, format!("file:{identity}:{}", mcs_backend::mod_scanner::hash_file(&path)?.sha512));
            } else if meta.is_dir() {
                rows.insert(name, format!("directory:{identity}"));
                visit(root, &path, rows)?;
            } else {
                return Err(format!("unexpected symlink/special file in physical inventory: {path:?}").into());
            }
        }
        Ok(())
    }
    let mut rows = BTreeMap::new();
    visit(dir, dir, &mut rows)?;
    Ok(rows)
}

fn require_error(response: &HttpResponse, status: StatusCode, keywords: &[&str]) {
    assert_eq!(response.status, status, "{}", response.body);
    let message = response.body["message"].as_str().expect("error response missing message");
    assert!(!message.is_empty() && keywords.iter().any(|k| message.contains(k)),
        "error {message:?} lacks expected specifics {keywords:?}");
}

async fn verify_log(router: &Router, instance: &str, log_id: &str) -> Result<Value, Box<dyn std::error::Error>> {
    let res = api_get(router, &format!("/api/instances/{instance}/mod-scans/{log_id}/log")).await?;
    assert_eq!(res.status, StatusCode::OK, "scan log {log_id}: {}", res.body);
    assert_eq!(res.body["scan_id"], log_id);
    assert!(!res.body["lines"].as_array().ok_or("log missing lines")?.is_empty());
    assert!(res.body["size_bytes"].as_u64().ok_or("log missing size_bytes")? > 0);
    Ok(res.body)
}

// This harness verifies publication APIs, not runtime compatibility. Only explicitly
// understood unknown-metadata risks may be acknowledged. Missing dependencies,
// client-only declarations, conflicts, and new/unreviewed codes fail closed.
fn reviewed_risks(plan: &Value) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    assert!(plan["blockers"].as_array().ok_or("plan missing blockers")?.is_empty(), "blocked plan: {plan}");
    let mut codes = Vec::new();
    for risk in plan["risks"].as_array().ok_or("plan missing risks")? {
        let code = risk["code"].as_str().ok_or("risk missing code")?;
        let message = risk["message"].as_str().ok_or("risk missing message")?;
        assert!(!message.is_empty());
        assert!(matches!(code, "java_version_unknown" | "environment_version_unknown"
            | "dependency_version_unknown" | "breaks_version_unknown"),
            "unreviewed risk {code}: {message}");
        eprintln!("verification: API-only risk acknowledged: {code}: {message}");
        codes.push(code.to_owned());
    }
    Ok(codes)
}
// Read-only observation of the scanner's actual effective policy, not a fabricated
// cache or a second scanner. Policy is an attempted provider scope, never a match proof.
fn verify_provider_policy(instance_dir: &Path, instance_id: &str, modrinth: bool) -> Result<Value, Box<dyn std::error::Error>> {
    let connection = rusqlite::Connection::open_with_flags(
        instance_dir.join(".mcs/mod-metadata/index.sqlite3"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut query = connection.prepare("SELECT path, enrichment_json FROM mod_file WHERE instance_id = ?1 AND missing_ms IS NULL ORDER BY path")?;
    let rows = query.query_map([instance_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
    let mut observed = Vec::new();
    for row in rows {
        let (file, raw) = row?;
        let enrichment: Value = serde_json::from_str(&raw)?;
        assert_eq!(enrichment["provider_policy"], json!(if modrinth { 1 } else { 0 }), "provider settings not effective for {file}: {enrichment}");
        assert!(enrichment["fetch_error"].is_null(), "enrichment failed for {file}: {enrichment}");
        assert!(enrichment["checked_ms"].as_u64().is_some(), "unattempted metadata row {file}");
        for key in ["platforms", "file_metadata"] {
            for fact in enrichment[key].as_array().ok_or("missing enrichment fact list")? {
                assert_ne!(fact["provider"], "curseforge", "disabled provider unexpectedly matched");
            }
        }
        if !modrinth {
            assert!(enrichment["platforms"].as_array().unwrap().is_empty());
            assert!(enrichment["file_metadata"].as_array().unwrap().is_empty());
        }
        observed.push(json!({"file": file, "provider_policy": enrichment["provider_policy"], "checked_ms": enrichment["checked_ms"], "fetch_error": enrichment["fetch_error"]}));
    }
    assert!(!observed.is_empty(), "provider policy has no real scanned files");
    Ok(json!(observed))
}
fn verify_install_items(plan: &Value, mods: &Path) -> Result<Value, Box<dyn std::error::Error>> {
    use std::os::unix::fs::MetadataExt;
    let items = plan["install_items"].as_array().ok_or("missing install_items")?;
    assert!(!items.is_empty(), "empty install_items is not an installation");
    let mut verified = Vec::new();
    for item in items {
        let name = item["file_name"].as_str().ok_or("install item missing file_name")?;
        assert_eq!(Path::new(name).components().count(), 1, "unsafe item filename");
        assert!(name.ends_with(".jar"));
        let expected = item["sha512"].as_str().ok_or("install item missing expected sha512; cannot skip checksum verification")?;
        assert!(expected.len() == 128 && expected.bytes().all(|c| c.is_ascii_hexdigit()), "invalid expected sha512 for {name}");
        let path = mods.join(name);
        let meta = std::fs::symlink_metadata(&path)?;
        assert!(meta.is_file() && !meta.file_type().is_symlink(), "installed file is not a regular file: {name}");
        assert_eq!(meta.nlink(), 1, "installed file must not be hardlinked: {name}");
        assert_eq!(Some(meta.len()), item["size_bytes"].as_u64(), "size mismatch: {name}");
        let actual = mcs_backend::mod_scanner::hash_file(&path)?.sha512;
        assert_eq!(actual.to_lowercase(), expected.to_lowercase(), "sha512 mismatch: {name}");
        verified.push(json!({"file_name": name, "expected_sha512": expected, "actual_sha512": actual, "nlink": meta.nlink(), "size_bytes": meta.len()}));
    }
    Ok(json!(verified))
}

/// Verifies that an upload is rejected via one of the 3 legal paths:
/// 1. Synchronous HTTP 400 or 409.
/// 2. Asynchronous Task failed with error details.
/// 3. Plan generated with non-empty blockers and subsequent commit rejected with 409.
///
/// Strictly asserts status != 404, specific error keywords are present, and mods/ directory is unmodified.
async fn assert_upload_rejected(
    router: &Router,
    instance_id: &str,
    mods_dir: &Path,
    filename: &str,
    data: &[u8],
    expected_error_keywords: &[&str],
) -> Result<String, Box<dyn std::error::Error>> {
    let inventory_before = inventory(mods_dir)?;

    let res = api_post_multipart(
        router,
        &format!("/api/instances/{instance_id}/mods/additions/upload"),
        "file",
        filename,
        data,
    )
    .await?;

    assert_ne!(
        res.status,
        StatusCode::NOT_FOUND,
        "upload rejection returned 404 Not Found: route or instance missing"
    );

    let rejection_detail;
    if res.status == StatusCode::BAD_REQUEST || res.status == StatusCode::CONFLICT {
        let msg = res.body["message"].as_str().unwrap_or("");
        assert!(
            expected_error_keywords.iter().any(|k| msg.contains(k)),
            "direct rejection message {:?} missing expected keywords {:?}",
            msg,
            expected_error_keywords
        );
        rejection_detail = format!("sync_http_{}: {}", res.status, msg);
    } else if res.status == StatusCode::ACCEPTED {
        let task_id = res.body["id"]
            .as_str()
            .ok_or("missing task id in 202 response")?;
        let task = wait_addition_task(router, instance_id, task_id, 30).await?;
        let task_status = task["status"].as_str().unwrap_or("");

        if task_status == "failed" {
            let err = task["error"].as_str().unwrap_or("");
            assert!(
                expected_error_keywords.iter().any(|k| err.contains(k)),
                "task failed error {:?} missing expected keywords {:?}",
                err,
                expected_error_keywords
            );
            rejection_detail = format!("async_task_failed: {}", err);
        } else if task_status == "succeeded" {
            let blockers = task["plan"]["blockers"]
                .as_array()
                .ok_or("succeeded rejection task missing plan.blockers")?;
            assert!(
                !blockers.is_empty(),
                "expected non-empty blockers in rejection plan"
            );
            let blockers_text: Vec<_> = blockers.iter().filter_map(|b| b.as_str()).collect();
            let joined_blockers = blockers_text.join(" ; ");
            assert!(
                expected_error_keywords.iter().any(|k| joined_blockers.contains(k)),
                "plan blockers {:?} missing expected keywords {:?}",
                joined_blockers,
                expected_error_keywords
            );

            let plan_id = task["plan"]["plan_id"].as_str().ok_or("missing plan_id")?;
            let token = task["plan"]["confirmation_token"]
                .as_str()
                .ok_or("missing confirmation_token")?;
            let res_commit = api_post_json(
                router,
                &format!("/api/instances/{instance_id}/mods/additions/commit"),
                &json!({
                    "plan_id": plan_id,
                    "confirmation_token": token,
                    "acknowledge_risks": []
                }),
            )
            .await?;
            require_error(&res_commit, StatusCode::CONFLICT, &["计划存在阻断项"]);
            rejection_detail = format!("plan_blockers_and_commit_409: {}", joined_blockers);
        } else {
            return Err(format!("unexpected task status for rejection test: {}", task_status).into());
        }
    } else {
        return Err(format!("unexpected response status for rejection test: {}", res.status).into());
    }

    // Compare the complete physical inventory, including non-jar files and inode identity.
    // Do not join an intentionally-invalid filename (e.g. '..') and mistake the
    // pre-existing parent directory for a successfully written upload.
    let inventory_after = inventory(mods_dir)?;
    assert_eq!(
        inventory_before, inventory_after,
        "mods inventory must be byte-for-byte identical before and after rejected upload"
    );

    Ok(rejection_detail)
}

// ---------------------------------------------------------------------------
// Entrypoint & Test Pipeline
// ---------------------------------------------------------------------------

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Fail closed on inherited overrides; never print their potentially sensitive values.
    for name in ["MCS_MODS_ENRICH", "JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "_JAVA_OPTIONS"] {
        if std::env::var_os(name).is_some() {
            return Err(format!("unset {name} before isolated verification").into());
        }
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut work_root_arg: Option<PathBuf> = None;
    let mut java_arg: Option<PathBuf> = None;
    let mut community_enabled = false;

    for arg in &args {
        if arg == "--community" {
            community_enabled = true;
        } else if work_root_arg.is_none() {
            work_root_arg = Some(PathBuf::from(arg));
        } else if java_arg.is_none() {
            java_arg = Some(PathBuf::from(arg));
        } else {
            return Err(format!("unexpected argument: {arg}; expected WORK_ROOT JAVA [--community]").into());
        }
    }

    let requested = work_root_arg.ok_or("missing WORK_ROOT; usage: verify_mod_additions <WORK_ROOT> <JAVA> [--community]")?;
    let java_path = java_arg.ok_or("missing JAVA; usage: verify_mod_additions <WORK_ROOT> <JAVA> [--community]")?;

    // 1. Strict containment verification: WORK_ROOT must be brand new under /data/srv/build/mcs/.test-data/verification/mod-management/
    if !requested.is_absolute()
        || requested.components().any(|part| matches!(part, std::path::Component::ParentDir | std::path::Component::CurDir))
    {
        return Err("WORK_ROOT must be an absolute, non-traversing path".into());
    }

    let base_dir = Path::new("/data/srv/build/mcs/.test-data/verification/mod-management");
    if requested.parent() != Some(base_dir) {
        return Err("WORK_ROOT must be a brand new directory strictly under /data/srv/build/mcs/.test-data/verification/mod-management/".into());
    }
    if requested.exists() {
        return Err(format!("WORK_ROOT already exists: refusing to reuse {:?}", requested).into());
    }
    if !base_dir.is_dir() {
        return Err("verification base must already exist; refusing to create ancestors".into());
    }
    if base_dir.canonicalize()? != base_dir {
        return Err("verification base must not contain symlink aliases".into());
    }
    // Backend ZIP inspection uses tempfile; keep its scratch bytes in this run too.
    let scratch = requested.join("tmp");
    if std::env::var_os("TMPDIR").as_deref() != Some(scratch.as_os_str()) {
        return Err("set TMPDIR to WORK_ROOT/tmp (not pre-created) before starting verification".into());
    }
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(&requested)?;
    let root = requested.canonicalize()?;
    std::fs::DirBuilder::new().mode(0o700).create(&scratch)?;
    eprintln!("verification: initialized isolated root at {:?}", root);

    // 2. Validate and configure trusted Java binary with version probing
    let java = java_path.canonicalize()?;
    if !java.is_file() {
        return Err(format!("JAVA executable not found at {:?}", java).into());
    }
    let trusted_java_root = ApplicationConfig::from_env()?.java_roots.remove(0);
    if trusted_java_root.canonicalize()? != trusted_java_root {
        return Err("trusted Java root must not contain symlink aliases".into());
    }
    if !java.starts_with(&trusted_java_root)
        || java.file_name().and_then(|n| n.to_str()) != Some("java")
        || java.parent().and_then(Path::file_name).and_then(|n| n.to_str()) != Some("bin")
    {
        return Err("JAVA must be a trusted runtimes/java/**/bin/java; arbitrary executables are forbidden".into());
    }
    // Registration performs its trusted Java version probe, not a game launch.
    let java_roots = vec![trusted_java_root];

    let instances = root.join("instances");
    std::fs::create_dir_all(&instances)?;

    let config = ApplicationConfig {
        database_path: root.join("state/mcs.sqlite3"),
        instances_root: instances.clone(),
        java_roots,
    };
    std::fs::create_dir_all(root.join("state"))?;

    let store = Arc::new(SqliteStore::open(&config.database_path).await?);
    let inspector = Arc::new(OwnedNoLaunchInspector(instances.clone()));
    let app = Application::initialize_with_inspector(config, store, inspector)
        .await
        .map_err(|e| format!("application initialization failed: {e}"))?;

    // Configure the real store before registration/router construction can create
    // any per-instance metadata service (provider policy is snapshotted there).
    let settings = app.config_store();
    for (key, enabled) in [("mods_modrinth_enabled", community_enabled), ("mods_curseforge_enabled", false)] {
        settings.set("fetcher", key, mcs_backend::config::ConfigValue::Boolean(enabled)).await?;
        assert_eq!(settings.get("fetcher", key).await?, mcs_backend::config::ConfigValue::Boolean(enabled));
    }
    let provider_scope = if community_enabled { "Modrinth-only" } else { "local-only" };
    let provider_config = json!({"namespace": "fetcher", "mods_modrinth_enabled": community_enabled,
        "mods_curseforge_enabled": false, "provider_scope": provider_scope,
        "CF_live": "not_run", "CF_live_reason": "no credentials configured; provider explicitly disabled",
        "CF_API_live": "not_run", "CF_full_transfer": "not_run",
        "catalog": "real Modrinth endpoints, unchanged", "set_before_metadata_service_creation": true});
    std::fs::write(root.join("provider-config.json"), serde_json::to_vec_pretty(&provider_config)?)?;
    // 3. Register two isolated stopped instances (MC 1.21.1):
    //    - verify-fabric-1211: Fabric 0.16.9
    //    - verify-neoforge-1211: NeoForge 21.1.65
    let fabric_dir = instances.join("verify-fabric-1211");
    std::fs::create_dir_all(fabric_dir.join("mods"))?;
    let fabric_server_jar = fabric_dir.join("server.jar");
    let dummy_server = create_jar(&[("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\nMain-Class: Server\n")])?;
    std::fs::write(&fabric_server_jar, &dummy_server)?;

    app.register_install_result(
        "Fabric 1.21.1 Verification".into(),
        InstallResult {
            instance_id: "verify-fabric-1211".into(),
            launch_spec: LaunchSpec {
                working_dir: fabric_dir.clone(),
                java_path: java.clone(),
                jvm_args: vec!["-jar".into(), "server.jar".into(), "nogui".into()],
                env: HashMap::new(),
            },
            receipt: InstallReceipt {
                instance_id: "verify-fabric-1211".into(),
                mc_version: "1.21.1".into(),
                loader: Some(ModLoaderType::Fabric),
                loader_version: Some("0.16.9".into()),
                server_jar_path: fabric_server_jar.clone(),
                installed_at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_millis()
                    .to_string(),
                modpack_origin: None,
            },
            warnings: Vec::new(),
        },
    )
    .await
    .map_err(|e| format!("failed to register fabric instance: {e}"))?;

    let neoforge_dir = instances.join("verify-neoforge-1211");
    std::fs::create_dir_all(neoforge_dir.join("mods"))?;
    let neoforge_server_jar = neoforge_dir.join("server.jar");
    std::fs::write(&neoforge_server_jar, &dummy_server)?;

    app.register_install_result(
        "NeoForge 1.21.1 Verification".into(),
        InstallResult {
            instance_id: "verify-neoforge-1211".into(),
            launch_spec: LaunchSpec {
                working_dir: neoforge_dir.clone(),
                java_path: java.clone(),
                jvm_args: vec!["-jar".into(), "server.jar".into(), "nogui".into()],
                env: HashMap::new(),
            },
            receipt: InstallReceipt {
                instance_id: "verify-neoforge-1211".into(),
                mc_version: "1.21.1".into(),
                loader: Some(ModLoaderType::NeoForge),
                loader_version: Some("21.1.65".into()),
                server_jar_path: neoforge_server_jar.clone(),
                installed_at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_millis()
                    .to_string(),
                modpack_origin: None,
            },
            warnings: Vec::new(),
        },
    )
    .await
    .map_err(|e| format!("failed to register neoforge instance: {e}"))?;

    eprintln!("verification: registered isolated Fabric and NeoForge instances");

    let auth: Arc<dyn Authenticator> = Arc::new(VerificationAuth);
    let mods_router = mcs_backend::api_mods::router(
        app.clone(),
        auth.clone(),
        DEFAULT_ORIGIN.into(),
    );
    let catalog_router = mcs_backend::api_catalog::router(
        app.config_store(),
        auth.clone(),
        DEFAULT_ORIGIN.into(),
    );
    let logs_router = mcs_backend::api_scan_logs::router(app.clone(), auth.clone(), DEFAULT_ORIGIN.into());
    let router = mods_router.merge(catalog_router).merge(logs_router);

    // -----------------------------------------------------------------------
    // Evidence collection
    // -----------------------------------------------------------------------
    let mut evidence = json!({});
    evidence["provider_config"] = provider_config.clone();
    std::fs::write(root.join("run-scope.json"), serde_json::to_vec_pretty(&json!({
        "status": "started_not_verified", "scope": "isolated_backend_API_only",
        "browser": false, "game_launch": false, "community_requested": community_enabled,
        "provider_config": provider_config,
        "work_root": root, "java": java
    }))?)?;

    evidence["execution_constraints"] = json!({"transport": "axum Router oneshot", "http_listener_started": false, "game_launch": false, "browser": false, "java": java, "java_usage": "registration version probe only"});
    let initial_fabric_inventory = inventory(&fabric_dir.join("mods"))?;
    let initial_neoforge_inventory = inventory(&neoforge_dir.join("mods"))?;
    // STEP 1: Process isolation & Auth / CSRF protection
    eprintln!("verification: checking initial lifecycle state and security gates");
    let init_fab = app.get("verify-fabric-1211").await?;
    assert_eq!(init_fab.metadata.state, InstanceState::Stopped);
    assert!(init_fab.metadata.pid.is_none());

    let init_neo = app.get("verify-neoforge-1211").await?;
    assert_eq!(init_neo.metadata.state, InstanceState::Stopped);
    assert!(init_neo.metadata.pid.is_none());

    // 401 Unauthorized check
    let res_no_auth = raw_request(&router, "GET", "/api/instances/verify-fabric-1211/mods", None, Some(DEFAULT_ORIGIN), Some(DEFAULT_CSRF), None, Vec::new()).await?;
    assert_eq!(res_no_auth.status, StatusCode::UNAUTHORIZED, "unauthenticated access must return 401");
    evidence["auth_401_rejected"] = json!(true);

    // 403 Forbidden check (missing CSRF)
    let res_no_csrf = raw_request(&router, "POST", "/api/instances/verify-fabric-1211/mods/sync", Some(DEFAULT_COOKIE), Some(DEFAULT_ORIGIN), None, Some("application/json"), Vec::new()).await?;
    assert_eq!(res_no_csrf.status, StatusCode::FORBIDDEN, "missing CSRF token on mutating request must return 403");
    evidence["csrf_missing_403_rejected"] = json!(true);

    // 403 Forbidden check (wrong Origin)
    let res_bad_origin = raw_request(&router, "POST", "/api/instances/verify-fabric-1211/mods/sync", Some(DEFAULT_COOKIE), Some("http://attacker.invalid"), Some(DEFAULT_CSRF), Some("application/json"), Vec::new()).await?;
    assert_eq!(res_bad_origin.status, StatusCode::FORBIDDEN, "origin mismatch on mutating request must return 403");
    evidence["csrf_bad_origin_403_rejected"] = json!(true);
    assert_eq!(res_no_auth.body["error"], "unauthorized");
    assert_eq!(res_no_csrf.body["error"], "forbidden");
    assert_eq!(res_bad_origin.body["error"], "forbidden");
    assert_eq!(initial_fabric_inventory, inventory(&fabric_dir.join("mods"))?);
    assert_eq!(initial_neoforge_inventory, inventory(&neoforge_dir.join("mods"))?);

    // STEP 2: Fabric & NeoForge single-file multipart upload, plan generation, and commitment
    eprintln!("verification: validating valid multipart upload -> plan -> commit cycle for Fabric");
    let fabric_base_jar = fixture_fabric_mod("fabric_base", "Fabric Base Mod", "1.0.0", None)?;
    let res_upload_fab = api_post_multipart(&router, "/api/instances/verify-fabric-1211/mods/additions/upload", "file", "织物 基础 (验证).jar", &fabric_base_jar).await?;
    assert_eq!(res_upload_fab.status, StatusCode::ACCEPTED, "upload must return 202 ACCEPTED");
    let upload_task_id = res_upload_fab.body["id"].as_str().ok_or("missing task id")?.to_string();

    let task_fab = wait_addition_task(&router, "verify-fabric-1211", &upload_task_id, 30).await?;
    assert_eq!(task_fab["status"], "succeeded", "upload inspection task must succeed");
    assert_eq!(task_fab["phase"], "plan_ready");
    let plan = &task_fab["plan"];
    assert!(plan["blockers"].as_array().is_some_and(|b| b.is_empty()), "valid mod must have zero blockers");
    let plan_id = plan["plan_id"].as_str().ok_or("missing plan_id")?;
    let token = plan["confirmation_token"].as_str().ok_or("missing confirmation_token")?;

    // Commit Fabric mod
    evidence["fabric_reviewed_plan"] = plan.clone();
    let res_commit = api_post_json(&router, "/api/instances/verify-fabric-1211/mods/additions/commit", &json!({
        "plan_id": plan_id,
        "confirmation_token": token,
        "acknowledge_risks": reviewed_risks(plan)?
    })).await?;
    assert_eq!(res_commit.status, StatusCode::ACCEPTED, "commit must return 202 ACCEPTED");
    let install_task_id = res_commit.body["id"].as_str().ok_or("missing install task id")?;

    let install_task = wait_addition_task(&router, "verify-fabric-1211", install_task_id, 30).await?;
    assert_eq!(install_task["status"], "succeeded", "mod install task must succeed");
    assert!(fabric_dir.join("mods/织物 基础 (验证).jar").is_file(), "physical jar must exist in mods directory");
    assert_eq!(std::fs::read(fabric_dir.join("mods/织物 基础 (验证).jar"))?, fabric_base_jar);
    evidence["fabric_installed_files"] = verify_install_items(plan, &fabric_dir.join("mods"))?;
    assert_eq!(plan["target_mod"]["file_name"], "织物 基础 (验证).jar");
    evidence["unicode_space_parentheses_filename_verified"] = json!({
        "file_name": "织物 基础 (验证).jar", "exact_filename_preserved": true,
        "fixture_bytes_equal": true, "sha512_size_nlink_verified": true
    });
    evidence["fabric_effective_provider_policy"] = verify_provider_policy(&fabric_dir, "verify-fabric-1211", community_enabled)?;
    evidence["fabric_upload_log"] = verify_log(&router, "verify-fabric-1211", task_fab["log_id"].as_str().ok_or("missing upload log_id")?).await?;
    evidence["fabric_install_log"] = verify_log(&router, "verify-fabric-1211", install_task["log_id"].as_str().ok_or("missing install log_id")?).await?;

    let events_fab = app.events("verify-fabric-1211", 50).await?;
    assert!(events_fab.iter().any(|e| e.kind == "mod_upload_inspect" && e.log_id.as_deref() == task_fab["log_id"].as_str() && e.details["actor"] == "verification-actor"), "missing matching upload audit event");
    assert!(events_fab.iter().any(|e| e.kind == "mod_install" && e.log_id.as_deref() == install_task["log_id"].as_str() && e.details["actor"] == "verification-actor" && e.details["plan_id"] == plan_id), "missing matching install audit event");
    evidence["fabric_events"] = json!(events_fab);
    evidence["fabric_upload_plan_commit_verified"] = json!(true);

    eprintln!("verification: validating valid multipart upload -> plan -> commit cycle for NeoForge");
    let neoforge_base_jar = fixture_neoforge_mod("neoforge_base", "NeoForge Base Mod", "1.0.0", None)?;
    let res_upload_neo = api_post_multipart(&router, "/api/instances/verify-neoforge-1211/mods/additions/upload", "file", "neoforge_base.jar", &neoforge_base_jar).await?;
    assert_eq!(res_upload_neo.status, StatusCode::ACCEPTED);
    let neo_task_id = res_upload_neo.body["id"].as_str().unwrap();

    let task_neo = wait_addition_task(&router, "verify-neoforge-1211", neo_task_id, 30).await?;
    assert_eq!(task_neo["status"], "succeeded");
    let plan_neo = &task_neo["plan"];
    let plan_neo_id = plan_neo["plan_id"].as_str().unwrap();
    let token_neo = plan_neo["confirmation_token"].as_str().unwrap();
    evidence["neoforge_reviewed_plan"] = plan_neo.clone();

    let res_commit_neo = api_post_json(&router, "/api/instances/verify-neoforge-1211/mods/additions/commit", &json!({
        "plan_id": plan_neo_id,
        "confirmation_token": token_neo,
        "acknowledge_risks": reviewed_risks(plan_neo)?
    })).await?;
    assert_eq!(res_commit_neo.status, StatusCode::ACCEPTED);
    let install_neo_id = res_commit_neo.body["id"].as_str().unwrap();

    let install_task_neo = wait_addition_task(&router, "verify-neoforge-1211", install_neo_id, 30).await?;
    assert_eq!(install_task_neo["status"], "succeeded");
    assert!(neoforge_dir.join("mods/neoforge_base.jar").is_file());
    assert_eq!(std::fs::read(neoforge_dir.join("mods/neoforge_base.jar"))?, neoforge_base_jar);
    evidence["neoforge_installed_files"] = verify_install_items(plan_neo, &neoforge_dir.join("mods"))?;
    evidence["neoforge_effective_provider_policy"] = verify_provider_policy(&neoforge_dir, "verify-neoforge-1211", community_enabled)?;
    evidence["neoforge_install_log"] = verify_log(&router, "verify-neoforge-1211", install_task_neo["log_id"].as_str().ok_or("missing install log_id")?).await?;
    evidence["neoforge_upload_plan_commit_verified"] = json!(true);

    // STEP 3: Rejections across the 3 legal paths (never accepting 404, strictly verifying mods unchanged)
    eprintln!("verification: verifying upload rejection invariants");

    // 3.1 Wrong loader: upload NeoForge jar to Fabric instance
    let reject_loader = assert_upload_rejected(
        &router,
        "verify-fabric-1211",
        &fabric_dir.join("mods"),
        "neo_in_fabric.jar",
        &neoforge_base_jar,
        &["Loader", "loader", "加载器"],
    )
    .await?;
    evidence["wrong_loader_rejected"] = json!(reject_loader);

    // 3.2 Duplicate filename check
    let fabric_dup_name_jar = fixture_fabric_mod("fabric_other", "Fabric Other", "2.0.0", None)?;
    let reject_dup_name = assert_upload_rejected(
        &router,
        "verify-fabric-1211",
        &fabric_dir.join("mods"),
        "织物 基础 (验证).jar",
        &fabric_dup_name_jar,
        &["同名", "已存在", "duplicate"],
    )
    .await?;
    evidence["duplicate_filename_rejected"] = json!(reject_dup_name);

    // 3.3 Duplicate hash with distinct filename
    let reject_dup_hash = assert_upload_rejected(
        &router,
        "verify-fabric-1211",
        &fabric_dir.join("mods"),
        "fabric_base_alias.jar",
        &fabric_base_jar,
        &["哈希", "SHA-512", "hash"],
    )
    .await?;
    evidence["duplicate_hash_rejected"] = json!(reject_dup_hash);

    // 3.4 Corrupt / Invalid ZIP bytes
    let corrupt_bytes = b"CORRUPTED_NON_ZIP_BYTES_0123456789";
    let reject_corrupt = assert_upload_rejected(
        &router,
        "verify-fabric-1211",
        &fabric_dir.join("mods"),
        "corrupt.jar",
        corrupt_bytes,
        &["zip", "Zip", "ZIP", "元数据", "不是有效", "corrupt"],
    )
    .await?;
    evidence["corrupt_zip_rejected"] = json!(reject_corrupt);

    // 3.5 Traversal and illegal filename rejection
    evidence["traversal_filename_rejected"] = json!(assert_upload_rejected(
        &router, "verify-fabric-1211", &fabric_dir.join("mods"), "..", &fabric_base_jar,
        &["文件名不合法"]).await?);
    evidence["non_jar_extension_rejected"] = json!(assert_upload_rejected(
        &router, "verify-fabric-1211", &fabric_dir.join("mods"), "not_a_mod.txt", &fabric_base_jar,
        &["文件名不合法", ".jar 结尾"]).await?);

    // STEP 4: Token security & Cancellation invariants
    eprintln!("verification: verifying token security, cancellation, and expiration protection");

    // 4.1 Real select changed old-token rejection
    let select_fixture_jar = fixture_fabric_mod("fabric_select", "Fabric Select Test", "1.0.0", None)?;
    let res_sel_upload = api_post_multipart(&router, "/api/instances/verify-fabric-1211/mods/additions/upload", "file", "fabric_select.jar", &select_fixture_jar).await?;
    assert_eq!(res_sel_upload.status, StatusCode::ACCEPTED);
    let sel_task = wait_addition_task(&router, "verify-fabric-1211", res_sel_upload.body["id"].as_str().unwrap(), 30).await?;
    let sel_plan_id = sel_task["plan"]["plan_id"].as_str().unwrap();
    let old_token = sel_task["plan"]["confirmation_token"].as_str().unwrap().to_string();

    // Call select_plan to toggle include_dependencies and generate fresh token
    let res_select = api_post_json(&router, &format!("/api/instances/verify-fabric-1211/mods/additions/plans/{sel_plan_id}/select"), &json!({
        "include_dependencies": false
    })).await?;
    assert_eq!(res_select.status, StatusCode::OK, "plan selection must return 200 OK");
    let new_token = res_select.body["confirmation_token"].as_str().unwrap().to_string();
    assert_ne!(old_token, new_token, "select_plan must regenerate confirmation token");

    // Attempt commit with old token: MUST be rejected with 409 CONFLICT and NOT write files
    let before_token_refusals = inventory(&fabric_dir.join("mods"))?;
    let commit_old_token = api_post_json(&router, "/api/instances/verify-fabric-1211/mods/additions/commit", &json!({
        "plan_id": sel_plan_id,
        "confirmation_token": old_token,
        "acknowledge_risks": []
    })).await?;
    assert_eq!(commit_old_token.status, StatusCode::CONFLICT, "committing with pre-select old token must return 409 CONFLICT");
    assert!(commit_old_token.body["message"].as_str().unwrap_or("").contains("确认令牌不匹配或已失效"));
    assert!(!fabric_dir.join("mods/fabric_select.jar").exists(), "rejected commit with old token must not write files");
    assert_eq!(before_token_refusals, inventory(&fabric_dir.join("mods"))?);
    evidence["old_token_after_select_rejected"] = json!(true);

    // Commit with random invalid token: MUST also fail with 409 CONFLICT
    let commit_fake_token = api_post_json(&router, "/api/instances/verify-fabric-1211/mods/additions/commit", &json!({
        "plan_id": sel_plan_id,
        "confirmation_token": "random_fake_token_0123456789abcdef0123456789abcdef",
        "acknowledge_risks": []
    })).await?;
    require_error(&commit_fake_token, StatusCode::CONFLICT, &["确认令牌不匹配或已失效"]);
    assert_eq!(before_token_refusals, inventory(&fabric_dir.join("mods"))?);
    evidence["random_fake_token_rejected"] = json!(true);

    // Commit with valid new token: MUST succeed
    let commit_valid_new = api_post_json(&router, "/api/instances/verify-fabric-1211/mods/additions/commit", &json!({
        "plan_id": sel_plan_id,
        "confirmation_token": new_token,
        "acknowledge_risks": reviewed_risks(&res_select.body)?
    })).await?;
    assert_eq!(commit_valid_new.status, StatusCode::ACCEPTED);
    let select_install_task = wait_addition_task(&router, "verify-fabric-1211", commit_valid_new.body["id"].as_str().unwrap(), 30).await?;
    assert_eq!(select_install_task["status"], "succeeded");
    assert!(fabric_dir.join("mods/fabric_select.jar").is_file());

    // 4.2 Cancellation: avoid false cancellation on already-completed tasks
    // Calling cancel on completed task MUST return 409 CONFLICT, not claim cancelled: true
    let before_completed_cancel = inventory(&fabric_dir.join("mods"))?;
    let res_cancel_completed = api_post_json(&router, &format!("/api/instances/verify-fabric-1211/mods/additions/tasks/{}/cancel", select_install_task["id"].as_str().unwrap()), &json!({})).await?;
    require_error(&res_cancel_completed, StatusCode::CONFLICT, &["操作不存在或已结束"]);
    assert_eq!(before_completed_cancel, inventory(&fabric_dir.join("mods"))?);
    evidence["cancel_on_completed_task_rejected"] = json!(true);

    // A controlled body sends multipart headers and some bytes, but never EOF.
    // Cancellation is only issued after observing its NEW receiving_upload task.
    let before_cancel = inventory(&fabric_dir.join("mods"))?;
    let tasks_url = "/api/instances/verify-fabric-1211/mods/additions/tasks";
    let before_tasks = api_get(&router, tasks_url).await?;
    assert_eq!(before_tasks.status, StatusCode::OK);
    let old_ids: Vec<String> = before_tasks.body["tasks"].as_array().ok_or("missing tasks")?
        .iter().map(|t| t["id"].as_str().expect("task id").to_owned()).collect();
    let (sender, receiver) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(2);
    let prefix = b"--cancel-boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"cancel_pending.jar\"\r\nContent-Type: application/java-archive\r\n\r\nPK-pending";
    sender.send(Ok(axum::body::Bytes::from_static(prefix))).await?;
    let stream = futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|chunk| (chunk, receiver))
    });
    let request = Request::builder().method("POST")
        .uri("/api/instances/verify-fabric-1211/mods/additions/upload")
        .header("Cookie", DEFAULT_COOKIE).header("Origin", DEFAULT_ORIGIN)
        .header("X-MCS-Request", DEFAULT_CSRF)
        .header("Content-Type", "multipart/form-data; boundary=cancel-boundary")
        .body(Body::from_stream(stream))?;
    let upload_router = router.clone();
    let upload = tokio::spawn(async move { upload_router.oneshot(request).await });
    let started = Instant::now();
    let cancel_target_id = loop {
        let listed = api_get(&router, tasks_url).await?;
        assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
        let tasks = listed.body["tasks"].as_array().ok_or("missing tasks")?;
        if let Some(task) = tasks.iter().find(|t| t["status"] == "running" && t["phase"] == "receiving_upload"
            && t["id"].as_str().is_some_and(|id| !old_ids.iter().any(|old| old == id))) {
            break task["id"].as_str().unwrap().to_owned();
        }
        assert!(!upload.is_finished(), "pending upload ended before cancellation");
        assert!(started.elapsed() < Duration::from_secs(10), "receiving_upload task never observed");
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(!upload.is_finished(), "controlled upload unexpectedly finished before cancel");
    assert!(fabric_dir.join(".mcs/mod-additions/staging").join(&cancel_target_id).is_dir(), "active upload has no staging directory");
    let res_cancel_active = api_post_json(&router, &format!("/api/instances/verify-fabric-1211/mods/additions/tasks/{cancel_target_id}/cancel"), &json!({})).await?;
    assert_eq!(res_cancel_active.status, StatusCode::OK, "{}", res_cancel_active.body);
    assert_eq!(res_cancel_active.body["cancelled"], true);
    // Keep sender alive: only cancellation, not EOF/client disconnect, may unblock the upload.
    let upload_response = tokio::time::timeout(Duration::from_secs(10), upload).await???;
    assert_eq!(upload_response.status(), StatusCode::BAD_REQUEST);
    let bytes = axum::body::to_bytes(upload_response.into_body(), 1024 * 1024).await?;
    let cancelled_body: Value = serde_json::from_slice(&bytes)?;
    assert!(cancelled_body["message"].as_str().ok_or("cancel response missing message")?.contains("取消"));
    tokio::time::timeout(Duration::from_secs(2), sender.closed()).await?;
    drop(sender);
    let final_cancelled_task = wait_addition_task(&router, "verify-fabric-1211", &cancel_target_id, 10).await?;
    assert_eq!(final_cancelled_task["cancel_requested"], true);
    assert_eq!(final_cancelled_task["status"], "cancelled", "{}", final_cancelled_task);
    assert!(final_cancelled_task["error"].as_str().ok_or("cancelled task missing error details")?.contains("取消"));
    // The handler has returned and staging must be gone; the next upload below
    // additionally proves that admission is reusable via the protected API.
    assert!(!fabric_dir.join(".mcs/mod-additions/staging").join(&cancel_target_id).exists(), "cancelled staging remains after drain");
    assert_eq!(before_cancel, inventory(&fabric_dir.join("mods"))?);
    evidence["active_task_cancellation"] = json!({"task": final_cancelled_task, "upload_response": cancelled_body, "drained": true, "physical_inventory_unchanged": true});

    // 4.3 Expired plan rejection without writing files
    let expire_jar = fixture_fabric_mod("fabric_expire", "Fabric Expire", "1.0.0", None)?;
    let res_expire = api_post_multipart(&router, "/api/instances/verify-fabric-1211/mods/additions/upload", "file", "fabric_expire.jar", &expire_jar).await?;
    assert_eq!(res_expire.status, StatusCode::ACCEPTED);
    evidence["cancel_admission_reusable"] = json!({"new_upload_id": res_expire.body["id"], "status": 202});
    assert_ne!(res_expire.body["id"], cancel_target_id);
    let task_expire = wait_addition_task(&router, "verify-fabric-1211", res_expire.body["id"].as_str().unwrap(), 30).await?;
    let plan_exp_id = task_expire["plan"]["plan_id"].as_str().unwrap();
    let token_exp = task_expire["plan"]["confirmation_token"].as_str().unwrap();

    let plan_file_path = fabric_dir.join(".mcs/mod-additions").join(format!("plan-{plan_exp_id}.json"));
    assert!(plan_file_path.is_file(), "plan JSON file must exist on disk");
    let mut disk_plan: Value = serde_json::from_str(&std::fs::read_to_string(&plan_file_path)?)?;
    disk_plan["plan"]["expires_at_ms"] = json!(1000); // 1970 timestamp
    std::fs::write(&plan_file_path, serde_json::to_vec(&disk_plan)?)?;

    let before_expiry_refusal = inventory(&fabric_dir.join("mods"))?;
    let commit_exp = api_post_json(&router, "/api/instances/verify-fabric-1211/mods/additions/commit", &json!({
        "plan_id": plan_exp_id,
        "confirmation_token": token_exp,
        "acknowledge_risks": []
    })).await?;
    assert_eq!(commit_exp.status, StatusCode::CONFLICT, "expired plan commit must fail with 409");
    assert!(commit_exp.body["message"].as_str().unwrap_or("").contains("过期"), "error message must indicate plan expiration");
    assert!(!fabric_dir.join("mods/fabric_expire.jar").exists(), "expired plan must not write files to mods directory");
    assert_eq!(before_expiry_refusal, inventory(&fabric_dir.join("mods"))?);
    evidence["expired_plan_rejected"] = json!(true);

    // STEP 5: Impact preview, unacknowledged risk refusal, cascading disable/delete, and status scans
    eprintln!("verification: establishing real dependency chain for impact preview and cascading mutations");

    // 5.1 Upload provider mod
    let provider_jar = fixture_fabric_mod("dep_provider_mod", "Dep Provider Mod", "1.0.0", None)?;
    let res_prov = api_post_multipart(&router, "/api/instances/verify-fabric-1211/mods/additions/upload", "file", "dep_provider.jar", &provider_jar).await?;
    assert_eq!(res_prov.status, StatusCode::ACCEPTED);
    let prov_task = wait_addition_task(&router, "verify-fabric-1211", res_prov.body["id"].as_str().unwrap(), 30).await?;
    let res_prov_commit = api_post_json(&router, "/api/instances/verify-fabric-1211/mods/additions/commit", &json!({
        "plan_id": prov_task["plan"]["plan_id"],
        "confirmation_token": prov_task["plan"]["confirmation_token"],
        "acknowledge_risks": reviewed_risks(&prov_task["plan"])?
    })).await?;
    assert_eq!(res_prov_commit.status, StatusCode::ACCEPTED);
    let prov_inst_task = wait_addition_task(&router, "verify-fabric-1211", res_prov_commit.body["id"].as_str().unwrap(), 30).await?;
    assert_eq!(prov_inst_task["status"], "succeeded");
    assert!(fabric_dir.join("mods/dep_provider.jar").is_file());

    // 5.2 Upload target mod with required dependency on provider
    let mut target_deps = HashMap::new();
    target_deps.insert("dep_provider_mod", ">=1.0.0");
    let target_jar = fixture_fabric_mod("dep_target_mod", "Dep Target Mod", "1.0.0", Some(target_deps))?;
    let res_target = api_post_multipart(&router, "/api/instances/verify-fabric-1211/mods/additions/upload", "file", "dep_target.jar", &target_jar).await?;
    assert_eq!(res_target.status, StatusCode::ACCEPTED);
    let target_task = wait_addition_task(&router, "verify-fabric-1211", res_target.body["id"].as_str().unwrap(), 30).await?;
    let res_target_commit = api_post_json(&router, "/api/instances/verify-fabric-1211/mods/additions/commit", &json!({
        "plan_id": target_task["plan"]["plan_id"],
        "confirmation_token": target_task["plan"]["confirmation_token"],
        "acknowledge_risks": reviewed_risks(&target_task["plan"])?
    })).await?;
    assert_eq!(res_target_commit.status, StatusCode::ACCEPTED);
    let target_inst_task = wait_addition_task(&router, "verify-fabric-1211", res_target_commit.body["id"].as_str().unwrap(), 30).await?;
    assert_eq!(target_inst_task["status"], "succeeded");
    assert!(fabric_dir.join("mods/dep_target.jar").is_file());

    // wait_impact_preview submits diagnosis once and polls its exact task ID.

    // 5.3 Impact preview disabling provider without cascade
    let preview_disable = wait_impact_preview(&router, "verify-fabric-1211", &json!({
        "action": "disable",
        "file": "dep_provider.jar",
        "cascade_files": []
    }), 30).await?;

    assert_eq!(preview_disable["action"], "disable");
    assert_eq!(preview_disable["file"], "dep_provider.jar");
    let dependents = preview_disable["dependents"].as_array().ok_or("missing dependents array")?;
    assert!(dependents.iter().any(|d| d["file"] == "dep_target.jar"), "impact preview dependents must include dependent target mod");
    assert_eq!(preview_disable["requires_ack"], true, "requires_ack must be true when broken dependents remain");
    let token_no_cascade = preview_disable["confirmation_token"].as_str().ok_or("missing confirmation token")?;
    evidence["dependency_impact_preview_has_dependents"] = json!(true);

    // 5.4 Reject commit without risk acknowledgment
    let before_unacknowledged = inventory(&fabric_dir.join("mods"))?;
    let res_unack_commit = api_post_json(&router, "/api/instances/verify-fabric-1211/mods/impact/commit", &json!({
        "action": "disable",
        "file": "dep_provider.jar",
        "cascade_files": [],
        "confirmation_token": token_no_cascade,
        "acknowledge_risks": false
    })).await?;
    assert_eq!(res_unack_commit.status, StatusCode::CONFLICT, "committing without risk acknowledgment must fail with 409");
    assert!(res_unack_commit.body["message"].as_str().unwrap_or("").contains("存在未确认的依赖风险或警告"));
    assert!(fabric_dir.join("mods/dep_provider.jar").is_file(), "unconfirmed operation must not mutate files");
    assert_eq!(before_unacknowledged, inventory(&fabric_dir.join("mods"))?);
    evidence["unacknowledged_risk_rejected"] = json!(true);

    // 5.5 Cascading disable with cascade_files and acknowledge_risks
    let preview_cascade = wait_impact_preview(&router, "verify-fabric-1211", &json!({
        "action": "disable",
        "file": "dep_provider.jar",
        "cascade_files": ["dep_target.jar"]
    }), 30).await?;
    let token_cascade = preview_cascade["confirmation_token"].as_str().unwrap();

    let res_cascade_commit = api_post_json(&router, "/api/instances/verify-fabric-1211/mods/impact/commit", &json!({
        "action": "disable",
        "file": "dep_provider.jar",
        "cascade_files": ["dep_target.jar"],
        "confirmation_token": token_cascade,
        "acknowledge_risks": true
    })).await?;
    assert_eq!(res_cascade_commit.status, StatusCode::OK, "cascading disable commit must succeed with 200 OK");
    assert_eq!(res_cascade_commit.body["partial"], false);
    let changed_files = res_cascade_commit.body["changed"].as_array().unwrap();
    assert!(changed_files.iter().any(|f| f == "dep_provider.jar.disabled"));
    assert!(changed_files.iter().any(|f| f == "dep_target.jar.disabled"));
    let disable_refresh_id = res_cascade_commit.body["refresh_task"]["id"].as_str().ok_or("disable commit missing refresh_task.id")?;
    let disable_refresh = wait_operation(&router, "verify-fabric-1211", "diagnosis", disable_refresh_id, 60).await?;
    let disable_log_id = res_cascade_commit.body["log_id"].as_str().ok_or("disable commit missing log_id")?;
    evidence["disable_result"] = json!({"response": res_cascade_commit.body, "refresh_task": disable_refresh,
        "log": verify_log(&router, "verify-fabric-1211", disable_log_id).await?});

    let events_after_disable = app.events("verify-fabric-1211", 50).await?;
    assert!(events_after_disable.iter().any(|e| e.kind == "mod_impact_disable" && e.log_id.as_deref() == Some(disable_log_id) && e.details["log_kind"] == "scan"), "missing matching disable audit event");
    evidence["cascading_disable_verified"] = json!(true);

    // 5.6 Status scan verification
    assert!(fabric_dir.join("mods/dep_provider.jar.disabled").is_file());
    assert!(fabric_dir.join("mods/dep_target.jar.disabled").is_file());
    assert!(!fabric_dir.join("mods/dep_provider.jar").exists());
    assert!(!fabric_dir.join("mods/dep_target.jar").exists());

    let _ = wait_sync_idle(&router, "verify-fabric-1211", 30).await?;
    let mods_info = api_get(&router, "/api/instances/verify-fabric-1211/mods").await?;
    let mods_arr = mods_info.body["mods"].as_array().unwrap();
    let prov_row = mods_arr.iter().find(|m| m["file"] == "dep_provider.jar.disabled").ok_or("dep_provider.jar.disabled missing in info")?;
    assert_eq!(prov_row["enabled"], false, "status scan must show disabled mod");
    evidence["status_scan_verified"] = json!(true);

    // Disabled targets intentionally have no running reverse-dependency impact.
    // Re-enable via protected APIs (no force), polling each native follow-up once,
    // so the delete case really exercises a two-file cascade rather than two unrelated deletes.
    let mut enable_evidence = Vec::new();
    for file in ["dep_provider.jar.disabled", "dep_target.jar.disabled"] {
        let response = api_post_json(&router, &format!("/api/instances/verify-fabric-1211/mods/{file}/enable"), &json!({"force": false})).await?;
        assert_eq!(response.status, StatusCode::OK, "enable {file}: {}", response.body);
        assert_eq!(response.body["enabled"], true);
        let refresh_id = response.body["refresh_task"]["id"].as_str().ok_or("enable missing refresh_task.id")?;
        let refresh = wait_operation(&router, "verify-fabric-1211", "diagnosis", refresh_id, 60).await?;
        assert!(fabric_dir.join("mods").join(file.trim_end_matches(".disabled")).is_file());
        assert!(!fabric_dir.join("mods").join(file).exists());
        enable_evidence.push(json!({"response": response.body, "refresh": refresh}));
    }
    evidence["reenable_before_cascade_delete"] = json!(enable_evidence);
    // 5.7 Cascading delete execution
    let preview_del = wait_impact_preview(&router, "verify-fabric-1211", &json!({
        "action": "delete",
        "file": "dep_provider.jar",
        "cascade_files": ["dep_target.jar"]
    }), 30).await?;
    assert_eq!(preview_del["cascade_files"], json!(["dep_target.jar"]));
    assert_eq!(preview_del["total"], 2);
    let token_del = preview_del["confirmation_token"].as_str().unwrap();

    let res_del_commit = api_post_json(&router, "/api/instances/verify-fabric-1211/mods/impact/commit", &json!({
        "action": "delete",
        "file": "dep_provider.jar",
        "cascade_files": ["dep_target.jar"],
        "confirmation_token": token_del,
        "acknowledge_risks": true
    })).await?;
    assert_eq!(res_del_commit.status, StatusCode::OK);
    assert_eq!(res_del_commit.body["partial"], false, "{}", res_del_commit.body);
    assert_eq!(res_del_commit.body["changed"].as_array().ok_or("delete missing changed")?.len(), 2);
    assert!(!fabric_dir.join("mods/dep_provider.jar").exists());
    assert!(!fabric_dir.join("mods/dep_target.jar").exists());
    let delete_refresh_id = res_del_commit.body["refresh_task"]["id"].as_str().ok_or("delete commit missing refresh_task.id")?;
    let delete_refresh = wait_operation(&router, "verify-fabric-1211", "diagnosis", delete_refresh_id, 60).await?;
    let delete_log_id = res_del_commit.body["log_id"].as_str().ok_or("delete commit missing log_id")?;
    evidence["delete_result"] = json!({"response": res_del_commit.body, "refresh_task": delete_refresh,
        "log": verify_log(&router, "verify-fabric-1211", delete_log_id).await?});
    assert!(!fabric_dir.join("mods/dep_provider.jar.disabled").exists());
    assert!(!fabric_dir.join("mods/dep_target.jar.disabled").exists());

    let events_after_del = app.events("verify-fabric-1211", 50).await?;
    assert!(events_after_del.iter().any(|e| e.kind == "mod_impact_delete" && e.log_id.as_deref() == Some(delete_log_id) && e.details["log_kind"] == "scan"), "missing matching delete audit event");
    evidence["cascading_delete_verified"] = json!(true);

    // STEP 6: Observe a NEW watcher task after one controlled external write.
    wait_sync_idle(&router, "verify-neoforge-1211", 60).await?;
    let watcher = app.spawn_mod_watcher();
    // Watcher has no baseline-ready API. Allow two sampling intervals, but never
    // count that delay as evidence: task identity + report contents below are required.
    tokio::time::sleep(Duration::from_secs(12)).await;
    let before_watch = api_get(&router, "/api/instances/verify-neoforge-1211/mods/sync").await?;
    assert_eq!(before_watch.status, StatusCode::OK);
    let old_diagnosis_id = before_watch.body["diagnosis"]["id"].as_str().map(str::to_owned);
    let old_events = app.events("verify-neoforge-1211", 100).await?;
    let last_event_id = old_events.iter().map(|e| e.id).max().unwrap_or(0);
    let external_mod = fixture_neoforge_mod("external_neo_mod", "External Neo Mod", "1.0.0", None)?;
    std::fs::write(neoforge_dir.join("mods/external_neo.jar"), &external_mod)?;
    let start_watch = Instant::now();
    let watcher_task = loop {
        assert!(start_watch.elapsed() < Duration::from_secs(90), "no new filesystem_change diagnosis completed");
        let res = api_get(&router, "/api/instances/verify-neoforge-1211/mods/sync").await?;
        assert_eq!(res.status, StatusCode::OK, "{}", res.body);
        let task = &res.body["diagnosis"];
        if let Some(id) = task["id"].as_str() {
            if Some(id) != old_diagnosis_id.as_deref() && task["source"] == "filesystem_change" {
                break wait_operation(&router, "verify-neoforge-1211", "diagnosis", id, 90).await?;
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let watcher_id = watcher_task["id"].as_str().ok_or("watch task missing id")?;
    let events_watch = app.events("verify-neoforge-1211", 100).await?;
    assert!(events_watch.iter().any(|e| e.id > last_event_id && e.kind == "mod_diagnose"
        && e.details["source"] == "filesystem_change" && e.details["operation_id"] == watcher_id
        && e.log_id.as_deref() == Some(watcher_id)), "watcher task has no matching NEW audit event");
    let report_watch = api_get(&router, "/api/instances/verify-neoforge-1211/mods/diagnostics").await?;
    assert_eq!(report_watch.status, StatusCode::OK);
    assert_eq!(report_watch.body["report"]["operation_id"], watcher_id);
    assert!(report_watch.body["report"]["files"].as_array().ok_or("missing report files")?
        .iter().any(|f| f["file"] == "external_neo.jar"), "new diagnosis did not include external fixture");
    evidence["watcher_task"] = json!({"before": before_watch.body, "after": watcher_task,
        "log": verify_log(&router, "verify-neoforge-1211", watcher_id).await?, "report": report_watch.body});
    // Verify mod is listed as enabled in full mods list
    let mods_after_watch = api_get(&router, "/api/instances/verify-neoforge-1211/mods").await?;
    let mods_arr = mods_after_watch.body["mods"].as_array().ok_or("missing mods array")?;
    let found_ext = mods_arr.iter().find(|m| m["file"] == "external_neo.jar").ok_or("external_neo.jar missing in mods list")?;
    assert_eq!(found_ext["enabled"], true);

    watcher.abort();
    evidence["mod_watcher_auto_sync_verified"] = json!(true);

    // STEP 7: Real Modrinth Chipped verification (--community) covering BOTH Fabric and NeoForge
    let mut community_status = "not_run";
    if community_enabled {
        eprintln!("verification: starting real Modrinth Chipped MC1.21.1 verification for Fabric and NeoForge");

        // 7.1 Dynamic version resolution for Fabric via real catalog API (canonical project ID BAscRYKm)
        let cat_fab_res = api_get(&router, "/api/catalog/mods/modrinth/BAscRYKm/versions?game_version=1.21.1&loader=fabric").await?;
        assert_eq!(cat_fab_res.status, StatusCode::OK, "catalog versions query for Fabric must return 200 OK");
        let fab_versions = cat_fab_res.body["versions"].as_array().ok_or("catalog response missing versions array")?;
        assert!(!fab_versions.is_empty(), "Modrinth BAscRYKm has no versions for MC 1.21.1 Fabric");
        let chosen_fab_version = &fab_versions[0];
        assert!(chosen_fab_version["game_versions"].as_array().ok_or("catalog missing game_versions")?.iter().any(|v| v == "1.21.1"));
        assert!(chosen_fab_version["loaders"].as_array().ok_or("catalog missing loaders")?.iter().any(|v| v == "fabric"));
        let fab_version_id = chosen_fab_version["version_id"].as_str().ok_or("missing version id in catalog")?;
        eprintln!("verification: dynamically resolved Fabric Chipped version: {fab_version_id}");

        let res_prep_fab = api_post_json(&router, "/api/instances/verify-fabric-1211/mods/additions/prepare", &json!({
            "provider": "modrinth",
            "project_id": "BAscRYKm",
            "version_id": fab_version_id,
            "include_dependencies": true
        })).await?;
        assert_eq!(res_prep_fab.status, StatusCode::ACCEPTED, "Modrinth Fabric prepare must return 202 ACCEPTED");
        let prep_fab_id = res_prep_fab.body["id"].as_str().ok_or("missing prepare task id")?;

        let prep_fab_task = wait_addition_task(&router, "verify-fabric-1211", prep_fab_id, 120).await?;
        assert_eq!(prep_fab_task["status"], "succeeded", "Fabric prepare task must succeed");
        let chip_fab_plan = &prep_fab_task["plan"];
        assert!(chip_fab_plan["blockers"].as_array().is_some_and(|b| b.is_empty()), "Fabric Chipped plan must have no blockers");
        let fab_items = chip_fab_plan["install_items"].as_array().ok_or("missing install_items")?;
        assert!(!fab_items.is_empty(), "install items must not be empty");
        assert_eq!(chip_fab_plan["target_mod"]["project_id"], "BAscRYKm");
        assert_eq!(chip_fab_plan["target_mod"]["version_id"], fab_version_id);
        assert_eq!(chip_fab_plan["include_dependencies"], true);
        assert!(fab_items.iter().any(|i| i["is_dependency"] == true), "Chipped Fabric plan omitted required dependencies");
        assert!(!chip_fab_plan["dependencies"].as_array().ok_or("missing dependencies")?.is_empty());

        let chip_fab_plan_id = chip_fab_plan["plan_id"].as_str().unwrap();
        let chip_fab_token = chip_fab_plan["confirmation_token"].as_str().unwrap();

        let res_commit_fab = api_post_json(&router, "/api/instances/verify-fabric-1211/mods/additions/commit", &json!({
            "plan_id": chip_fab_plan_id,
            "confirmation_token": chip_fab_token,
            "acknowledge_risks": reviewed_risks(chip_fab_plan)?
        })).await?;
        assert_eq!(res_commit_fab.status, StatusCode::ACCEPTED);
        let commit_fab_task_id = res_commit_fab.body["id"].as_str().unwrap();

        let install_fab_task = wait_addition_task(&router, "verify-fabric-1211", commit_fab_task_id, 180).await?;
        assert_eq!(install_fab_task["status"], "succeeded", "Fabric Chipped install must succeed");

        evidence["community_fabric"] = json!({
            "catalog_version": chosen_fab_version,
            "prepare_task": prep_fab_task,
            "install_task": install_fab_task,
            "installed_files": verify_install_items(chip_fab_plan, &fabric_dir.join("mods"))?,
            "log": verify_log(&router, "verify-fabric-1211", install_fab_task["log_id"].as_str().ok_or("missing install log_id")?).await?
        });

        // 7.2 Dynamic version resolution for NeoForge via real catalog API
        let cat_neo_res = api_get(&router, "/api/catalog/mods/modrinth/BAscRYKm/versions?game_version=1.21.1&loader=neoforge").await?;
        assert_eq!(cat_neo_res.status, StatusCode::OK, "catalog versions query for NeoForge must return 200 OK");
        let neo_versions = cat_neo_res.body["versions"].as_array().ok_or("catalog response missing versions array")?;
        assert!(!neo_versions.is_empty(), "Modrinth BAscRYKm has no versions for MC 1.21.1 NeoForge");
        let chosen_neo_version = &neo_versions[0];
        assert!(chosen_neo_version["game_versions"].as_array().ok_or("catalog missing game_versions")?.iter().any(|v| v == "1.21.1"));
        assert!(chosen_neo_version["loaders"].as_array().ok_or("catalog missing loaders")?.iter().any(|v| v == "neoforge"));
        let neo_version_id = chosen_neo_version["version_id"].as_str().ok_or("missing version id in catalog")?;
        eprintln!("verification: dynamically resolved NeoForge Chipped version: {neo_version_id}");

        let res_prep_neo = api_post_json(&router, "/api/instances/verify-neoforge-1211/mods/additions/prepare", &json!({
            "provider": "modrinth",
            "project_id": "BAscRYKm",
            "version_id": neo_version_id,
            "include_dependencies": true
        })).await?;
        assert_eq!(res_prep_neo.status, StatusCode::ACCEPTED, "Modrinth NeoForge prepare must return 202 ACCEPTED");
        let prep_neo_id = res_prep_neo.body["id"].as_str().ok_or("missing prepare task id")?;

        let prep_neo_task = wait_addition_task(&router, "verify-neoforge-1211", prep_neo_id, 120).await?;
        assert_eq!(prep_neo_task["status"], "succeeded", "NeoForge prepare task must succeed");
        let chip_neo_plan = &prep_neo_task["plan"];
        assert!(chip_neo_plan["blockers"].as_array().is_some_and(|b| b.is_empty()), "NeoForge Chipped plan must have no blockers");
        let neo_items = chip_neo_plan["install_items"].as_array().ok_or("missing install_items")?;
        assert!(!neo_items.is_empty(), "install items must not be empty");
        assert_eq!(chip_neo_plan["target_mod"]["project_id"], "BAscRYKm");
        assert_eq!(chip_neo_plan["target_mod"]["version_id"], neo_version_id);
        assert_eq!(chip_neo_plan["include_dependencies"], true);
        assert!(neo_items.iter().any(|i| i["is_dependency"] == true), "Chipped NeoForge plan omitted required dependencies");
        assert!(!chip_neo_plan["dependencies"].as_array().ok_or("missing dependencies")?.is_empty());

        let chip_neo_plan_id = chip_neo_plan["plan_id"].as_str().unwrap();
        let chip_neo_token = chip_neo_plan["confirmation_token"].as_str().unwrap();

        let res_commit_neo = api_post_json(&router, "/api/instances/verify-neoforge-1211/mods/additions/commit", &json!({
            "plan_id": chip_neo_plan_id,
            "confirmation_token": chip_neo_token,
            "acknowledge_risks": reviewed_risks(chip_neo_plan)?
        })).await?;
        assert_eq!(res_commit_neo.status, StatusCode::ACCEPTED);
        let commit_neo_task_id = res_commit_neo.body["id"].as_str().unwrap();

        let install_neo_task = wait_addition_task(&router, "verify-neoforge-1211", commit_neo_task_id, 180).await?;
        assert_eq!(install_neo_task["status"], "succeeded", "NeoForge Chipped install must succeed");

        evidence["community_neoforge"] = json!({
            "catalog_version": chosen_neo_version,
            "prepare_task": prep_neo_task,
            "install_task": install_neo_task,
            "installed_files": verify_install_items(chip_neo_plan, &neoforge_dir.join("mods"))?,
            "log": verify_log(&router, "verify-neoforge-1211", install_neo_task["log_id"].as_str().ok_or("missing install log_id")?).await?
        });

        community_status = "verified";
    }
    evidence["community_modrinth_chipped"] = json!(community_status);

    // STEP 8: Final lifecycle invariant check
    eprintln!("verification: asserting instances remain Stopped with PID None");
    let final_fab = app.get("verify-fabric-1211").await?;
    assert_eq!(final_fab.metadata.state, InstanceState::Stopped);
    assert!(final_fab.metadata.pid.is_none());

    let final_neo = app.get("verify-neoforge-1211").await?;
    assert_eq!(final_neo.metadata.state, InstanceState::Stopped);
    assert!(final_neo.metadata.pid.is_none());
    evidence["instances_stopped_and_no_pid"] = json!(true);

    evidence["final_fabric_provider_policy"] = verify_provider_policy(&fabric_dir, "verify-fabric-1211", community_enabled)?;
    evidence["final_neoforge_provider_policy"] = verify_provider_policy(&neoforge_dir, "verify-neoforge-1211", community_enabled)?;
    let fabric_mods_after = inventory(&fabric_dir.join("mods"))?;
    let neoforge_mods_after = inventory(&neoforge_dir.join("mods"))?;

    for id in ["verify-fabric-1211", "verify-neoforge-1211"] {
        let events = app.events(id, 1000).await?;
        assert!(!events.iter().any(|e| matches!(e.kind.as_str(), "start" | "stop" | "crash")), "unexpected process lifecycle event for {id}");
    }
    app.shutdown().await?;

    let summary = json!({
        "success": true,
        "scope": "isolated_backend_API_only",
        "community_status": community_status,
        "provider_scope": provider_scope,
        "CF_live": "not_run",
        "CF_API_live": "not_run",
        "CF_full_transfer": "not_run",
        "CF_live_reason": "no credentials configured; explicitly disabled",
        "backend_API_verified": true,
        "browser_verified": false,
        "game_launch_verified": false,
        "full_acceptance": false,
        "browser": false,
        "game_launch": false,
        "work_root": root,
        "instances": {
            "fabric": "verify-fabric-1211",
            "neoforge": "verify-neoforge-1211"
        },
        "inventory": {
            "fabric_mods_count": fabric_mods_after.len(),
            "neoforge_mods_count": neoforge_mods_after.len(),
            "fabric_physical_inventory": fabric_mods_after,
            "neoforge_physical_inventory": neoforge_mods_after
        },
        "evidence": evidence
    });

    std::fs::write(root.join("acceptance.json"), serde_json::to_vec_pretty(&summary)?)?;
    println!("{}", serde_json::to_string_pretty(&summary)?);

    Ok(())
}
