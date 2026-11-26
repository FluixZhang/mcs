//! Durable mod scan/refresh log reading API.
//!
//! The operation logger writes one file per operation to
//! `<instance_dir>/.mcs/operations/<category>/<scan_id>.log` (see
//! [`Application::begin_scan_log`]/[`Application::append_scan_log`]/
//! [`Application::finish_scan_log`]). Those logs are *never* MC run logs and are
//! deliberately kept out of `.mcs/runs`, so this module serves them through a
//! separate, unambiguous route:
//!
//! * `GET /api/instances/:id/mod-scans/:scan_id/log` — a bounded tail of one
//!   scan/refresh log.
//!
//! A `mod_scan`/`mod_refresh` [`crate::application::InstanceEvent`] links to its
//! log via `log_id`; the events API marks such links with `log_kind: "scan"` so
//! the client routes here instead of the run-log endpoint.
//!
//! Every `scan_id` is validated as a `<prefix>-<digits>-<digits>` token, so it
//! can never be a path. The file is opened through a pinned, `O_NOFOLLOW`
//! directory walk and must be a single-link regular file; a symlink, hard link,
//! directory or FIFO is rejected, never followed.
use crate::application::model::{
    operation_log_subdir, valid_scan_log_id, LEGACY_SCAN_LOG_SUBDIR, OPERATIONS_SUBDIR,
    SCAN_LOG_DIR, SCAN_LOG_LIMIT,
};
use crate::application::{AppError, Application};
use crate::auth::{self, Authenticator};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    ffi::{CString, OsStr},
    io::{Read, Seek, SeekFrom},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
        unix::fs::MetadataExt,
    },
    path::Path as FsPath,
    sync::Arc,
};

/// Default number of trailing lines returned by the content endpoint.
const DEFAULT_TAIL: usize = 2000;
/// Hard ceiling on a requested tail so one request cannot read an unbounded log.
const MAX_TAIL: usize = 10000;

struct ScanLogsState {
    app: Arc<Application>,
}

/// `GET /api/instances/:id/mod-scans/:scan_id/log` response.
#[derive(Debug, Serialize)]
struct ScanLogView {
    scan_id: String,
    lines: Vec<String>,
    truncated: bool,
    size_bytes: u64,
}

#[derive(Debug, Deserialize)]
struct TailQuery {
    tail: Option<usize>,
}

/// A bounded tail of one scan log plus the identity needed to reason about it.
#[derive(Debug, Default)]
struct LogTail {
    lines: Vec<String>,
    truncated: bool,
    len: u64,
}

// --- Safe scan-log access --------------------------------------------------

fn open_relative(dir: &std::fs::File, name: &OsStr, flags: i32) -> std::io::Result<std::fs::File> {
    if name.as_bytes().contains(&b'/') || name == "." || name == ".." {
        return Err(std::io::Error::other("Expected one safe path component"));
    }
    let name = CString::new(name.as_bytes())?;
    // SAFETY: `dir` is live and `name` is NUL-terminated. The fd has one owner.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

/// Open a directory by walking every component with `O_NOFOLLOW`, so no symlink
/// anywhere in the path can redirect the open.
fn open_dir_nofollow(path: &FsPath) -> std::io::Result<std::fs::File> {
    let absolute = std::path::absolute(path)?;
    let mut dir = std::fs::File::open("/")?;
    for component in absolute.components() {
        match component {
            std::path::Component::RootDir | std::path::Component::CurDir => (),
            std::path::Component::Normal(name) => {
                dir = open_relative(&dir, name, libc::O_RDONLY | libc::O_DIRECTORY)?;
            }
            _ => return Err(std::io::Error::other("Unsafe directory component")),
        }
    }
    Ok(dir)
}

/// Open `<instance_dir>/.mcs/operations/<category>/<scan_id>.log` safely
/// (falling back to legacy `.mcs/scan-logs/<scan_id>.log` if absent), or
/// `Ok(None)` when any real component is absent. A symlink, hard link,
/// directory or FIFO is an error, never silently followed.
fn open_scan_log(instance_dir: &FsPath, scan_id: &str) -> std::io::Result<Option<std::fs::File>> {
    if !valid_scan_log_id(scan_id) {
        return Err(std::io::Error::other("Invalid scan log id"));
    }
    let root = match open_dir_nofollow(instance_dir) {
        Ok(dir) => dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mcs = match open_relative(&root, OsStr::new(SCAN_LOG_DIR), libc::O_RDONLY | libc::O_DIRECTORY) {
        Ok(dir) => dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let name = format!("{scan_id}.log");
    let category = operation_log_subdir(scan_id);
    if let Some(file) = open_log_in_chain(&mcs, &[OPERATIONS_SUBDIR, category], &name)? {
        return Ok(Some(file));
    }
    open_log_in_chain(&mcs, &[LEGACY_SCAN_LOG_SUBDIR], &name)
}

fn open_log_in_chain(
    base: &std::fs::File,
    dirs: &[&str],
    name: &str,
) -> std::io::Result<Option<std::fs::File>> {
    let mut current: Option<std::fs::File> = None;
    for dir_name in dirs {
        let parent = current.as_ref().unwrap_or(base);
        match open_relative(parent, OsStr::new(dir_name), libc::O_RDONLY | libc::O_DIRECTORY) {
            Ok(next) => current = Some(next),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    let parent = current.as_ref().unwrap_or(base);
    let file = match open_relative(parent, OsStr::new(name), libc::O_RDONLY) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(std::io::Error::other("Scan log is not a single-link regular file"));
    }
    Ok(Some(file))
}

/// Split log text into lines, dropping the trailing empty segment produced by a
/// final newline, and keep only the last `n`. `truncated` reports whether any
/// earlier line was dropped.
fn tail_lines(content: &str, n: usize) -> (Vec<String>, bool) {
    let mut lines: Vec<&str> = content.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let total = lines.len();
    let truncated = total > n;
    let start = total.saturating_sub(n);
    (lines[start..].iter().map(|line| line.to_string()).collect(), truncated)
}

/// Read the last `n` lines and the file size. When the log is larger than the
/// scanner's ceiling the read is windowed to the final [`SCAN_LOG_LIMIT`] bytes;
/// the dropped earlier content marks the result truncated.
fn read_scan_log_tail(instance_dir: &FsPath, scan_id: &str, n: usize) -> std::io::Result<Option<LogTail>> {
    let Some(mut file) = open_scan_log(instance_dir, scan_id)? else {
        return Ok(None);
    };
    let metadata = file.metadata()?;
    let len = metadata.len();
    let capped = len > SCAN_LOG_LIMIT;
    if capped {
        file.seek(SeekFrom::Start(len - SCAN_LOG_LIMIT))?;
    }
    let mut bytes = Vec::new();
    file.take(SCAN_LOG_LIMIT).read_to_end(&mut bytes)?;
    let mut content = String::from_utf8_lossy(&bytes).into_owned();
    if capped {
        // Drop the first (possibly partial) line of the windowed read.
        if let Some(position) = content.find('\n') {
            content.drain(..=position);
        }
    }
    let (lines, more) = tail_lines(&content, n);
    Ok(Some(LogTail {
        lines,
        truncated: capped || more,
        len,
    }))
}

struct ApiError(AppError);
impl std::fmt::Debug for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ApiError").field(&self.0).finish()
    }
}
impl From<AppError> for ApiError {
    fn from(error: AppError) -> Self {
        Self(error)
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self.0 {
            AppError::Invalid(_) => (StatusCode::BAD_REQUEST, "invalid_request"),
            AppError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            AppError::Conflict(_) => (StatusCode::CONFLICT, "state_conflict"),
            AppError::Preflight(_) => (StatusCode::UNPROCESSABLE_ENTITY, "preflight_failed"),
            AppError::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "application_unavailable"),
        };
        (status, Json(json!({"error": code, "message": self.0.to_string()}))).into_response()
    }
}

/// `GET /api/instances/:id/mod-scans/:scan_id/log`: a bounded tail of one scan
/// or refresh log.
async fn get_scan_log(
    State(state): State<Arc<ScanLogsState>>,
    Path((id, scan_id)): Path<(String, String)>,
    Query(query): Query<TailQuery>,
) -> Result<Json<ScanLogView>, ApiError> {
    // A malformed id (a path, dot or empty token) is a client error, not a probe.
    if !valid_scan_log_id(&scan_id) {
        return Err(ApiError(AppError::Invalid("Invalid scan log id".into())));
    }
    let instance = state.app.get(&id).await?;
    let tail = query.tail.unwrap_or(DEFAULT_TAIL).clamp(1, MAX_TAIL);
    let read = read_scan_log_tail(&instance.metadata.instance_dir, &scan_id, tail).map_err(|error| {
        tracing::error!(%error, "Scan log read failed");
        ApiError(AppError::Unavailable)
    })?;
    let Some(read) = read else {
        return Err(ApiError(AppError::NotFound));
    };
    Ok(Json(ScanLogView {
        scan_id,
        lines: read.lines,
        truncated: read.truncated,
        size_bytes: read.len,
    }))
}

/// Protected scan-log route. The parent router mounts this.
pub fn router(
    app: Arc<Application>,
    authenticator: Arc<dyn Authenticator>,
    origin: String,
) -> Router {
    let state = Arc::new(ScanLogsState { app });
    let routes = Router::new()
        .route("/api/instances/:id/mod-scans/:scan_id/log", get(get_scan_log))
        .with_state(state);
    auth::protected_router(routes, authenticator, origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{
        ApplicationConfig, ApplicationStore, ProcessInspector, SqliteStore, StoredInstance,
    };
    use crate::auth::{Actor, AuthError};
    use crate::installer::types::LaunchSpec;
    use crate::instance::{InstanceMetadata, InstanceState};
    use std::collections::HashMap;

    struct NoopInspector;
    impl ProcessInspector for NoopInspector {
        fn ensure_stopped(&self, _: &std::path::Path) -> Result<(), AppError> {
            Ok(())
        }
        fn identity(&self, _: u32) -> Option<String> {
            None
        }
    }

    fn metadata(id: &str, dir: &std::path::Path, java: &std::path::Path) -> InstanceMetadata {
        InstanceMetadata {
            id: id.into(),
            name: id.into(),
            mc_version: "1.20.1".into(),
            loader: None,
            loader_version: None,
            instance_dir: dir.to_path_buf(),
            launch_spec: LaunchSpec {
                working_dir: dir.to_path_buf(),
                java_path: java.to_path_buf(),
                jvm_args: vec!["-jar".into(), "server.jar".into()],
                env: HashMap::new(),
            },
            jvm_options: None,
            state: InstanceState::Stopped,
            pid: None,
            modpack_info: None,
            created_at: "1".into(),
            updated_at: "1".into(),
        }
    }

    async fn application_with_instance() -> (Arc<Application>, Arc<SqliteStore>, tempfile::TempDir) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let instances_root = root.join("instances");
        let java_root = root.join("java");
        std::fs::create_dir_all(&instances_root).unwrap();
        std::fs::create_dir_all(&java_root).unwrap();
        let java = java_root.join("java");
        std::fs::write(&java, b"#!/bin/sh\nexit 0\n").unwrap();
        let config = ApplicationConfig {
            database_path: root.join("state/db.sqlite"),
            instances_root: instances_root.clone(),
            java_roots: vec![java_root],
        };
        let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
        let dir = instances_root.join("srv");
        std::fs::create_dir_all(&dir).unwrap();
        store
            .insert_instance(StoredInstance {
                metadata: metadata("srv", &dir, &java),
                last_error: None,
                recovery_required: false,
            })
            .await
            .unwrap();
        let app = Application::initialize_with_inspector(config, store.clone(), Arc::new(NoopInspector))
            .await
            .unwrap();
        (app, store, temp)
    }

    fn state(app: Arc<Application>) -> Arc<ScanLogsState> {
        Arc::new(ScanLogsState { app })
    }

    fn seed_scan_log(instance_dir: &std::path::Path, scan_id: &str, contents: &str) {
        let logs = instance_dir
            .join(SCAN_LOG_DIR)
            .join(OPERATIONS_SUBDIR)
            .join(operation_log_subdir(scan_id));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join(format!("{scan_id}.log")), contents).unwrap();
    }

    #[test]
    fn scan_log_id_validation_rejects_paths_and_dots() {
        assert!(valid_scan_log_id("scan-1793880000000-0"));
        assert!(valid_scan_log_id("refresh-1793880000000-42"));
        for bad in [
            "", "scan", "scan-", "scan--1", "scan-1793880000000", "scan-1793880000000-",
            "scan-1793880000000-1-2", "scan-1793a80000000-0", "Scan-1793880000000-0",
            "..", ".", "a/b", "scan-1793880000000-0.log", " scan-1793880000000-0",
        ] {
            assert!(!valid_scan_log_id(bad), "must reject {bad:?}");
        }
    }

    #[test]
    fn open_scan_log_rejects_symlinks_and_path_ids() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let logs = dir.join(SCAN_LOG_DIR).join(OPERATIONS_SUBDIR).join("scan");
        std::fs::create_dir_all(&logs).unwrap();
        let target = dir.join("secret");
        std::fs::write(&target, b"secret").unwrap();
        std::os::unix::fs::symlink(&target, logs.join("scan-1700000000000-0.log")).unwrap();
        assert!(open_scan_log(&dir, "scan-1700000000000-0").is_err());
        assert!(open_scan_log(&dir, "../secret").is_err());
        assert!(open_scan_log(&dir, "scan-1700000000000-0/../secret").is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"secret");

        // Legacy .mcs/scan-logs/<id>.log remains readable as a fallback when
        // absent from .mcs/operations/<category>/.
        let legacy = dir.join(SCAN_LOG_DIR).join(LEGACY_SCAN_LOG_SUBDIR);
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("modsync-1700000000000-1.log"), "legacy\n").unwrap();
        let read = read_scan_log_tail(&dir, "modsync-1700000000000-1", 10).unwrap().unwrap();
        assert_eq!(read.lines, vec!["legacy"]);
    }

    #[tokio::test]
    async fn content_endpoint_tails_truncates_and_rejects_bad_ids() {
        let (app, _store, temp) = application_with_instance().await;
        let srv_dir = temp.path().canonicalize().unwrap().join("instances/srv");
        let contents: String = (1..=10).map(|n| format!("line-{n}\n")).collect();
        seed_scan_log(&srv_dir, "scan-1700000000000-0", &contents);

        let Json(view) = get_scan_log(
            State(state(app.clone())),
            Path(("srv".into(), "scan-1700000000000-0".into())),
            Query(TailQuery { tail: Some(3) }),
        )
        .await
        .unwrap();
        assert_eq!(view.scan_id, "scan-1700000000000-0");
        assert_eq!(view.lines, vec!["line-8", "line-9", "line-10"]);
        assert!(view.truncated);
        assert_eq!(view.size_bytes, contents.len() as u64);
        assert_eq!(
            serde_json::to_string(&view).unwrap(),
            r#"{"scan_id":"scan-1700000000000-0","lines":["line-8","line-9","line-10"],"truncated":true,"size_bytes":71}"#
        );

        // Unknown scan id for a known instance is 404.
        let error = get_scan_log(
            State(state(app.clone())),
            Path(("srv".into(), "scan-1700000009999-0".into())),
            Query(TailQuery { tail: None }),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ApiError(AppError::NotFound)));

        // Unknown instance is 404.
        let error = get_scan_log(
            State(state(app.clone())),
            Path(("ghost".into(), "scan-1700000000000-0".into())),
            Query(TailQuery { tail: None }),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ApiError(AppError::NotFound)));

        // A traversal-ish or malformed id is rejected as a client error.
        for bad in ["..", "scan-1700000000000-0/../etc", "abc", "1700000000000"] {
            let error = get_scan_log(
                State(state(app.clone())),
                Path(("srv".into(), bad.into())),
                Query(TailQuery { tail: None }),
            )
            .await
            .unwrap_err();
            assert!(matches!(error, ApiError(AppError::Invalid(_))), "must reject {bad:?}");
            assert_eq!(error.into_response().status(), StatusCode::BAD_REQUEST);
        }
    }

    #[tokio::test]
    async fn durable_event_and_scan_log_share_one_scan_id() {
        let (app, store, temp) = application_with_instance().await;
        let srv_dir = temp.path().canonicalize().unwrap().join("instances/srv");
        let scan_id = "scan-1793922824003-0";

        app.begin_scan_log("srv", scan_id, "MCS 模组扫描日志\n").await.unwrap();
        app.append_scan_log("srv", scan_id, &["解析 a.jar".into()]).await.unwrap();
        app.finish_scan_log("srv", scan_id, &["汇总: 新增 1".into()]).await.unwrap();
        app.record_mod_event(
            "srv",
            crate::application::model::event_kind::MOD_SCAN,
            "模组扫描完成（增量）",
            Some(scan_id.into()),
            json!({"scan_id": scan_id, "log_kind": "scan"}),
        )
        .await
        .unwrap();

        let events = store.list_events("srv", 10).await.unwrap();
        assert_eq!(events[0].kind, "mod_scan");
        assert_eq!(events[0].log_id.as_deref(), Some(scan_id));

        let read = read_scan_log_tail(&srv_dir, scan_id, 100).unwrap().unwrap();
        assert_eq!(read.lines, vec!["MCS 模组扫描日志", "解析 a.jar", "汇总: 新增 1"]);

        // An event for an unknown instance is rejected, never persisted.
        let error = app
            .record_mod_event("ghost", "mod_scan", "x", None, json!({}))
            .await
            .unwrap_err();
        assert!(matches!(error, AppError::NotFound));
    }

    #[tokio::test]
    async fn begin_scan_log_never_truncates_an_existing_log() {
        let (app, _store, temp) = application_with_instance().await;
        let srv_dir = temp.path().canonicalize().unwrap().join("instances/srv");
        let scan_id = "scan-1793922824003-1";
        app.begin_scan_log("srv", scan_id, "first\n").await.unwrap();
        let error = app.begin_scan_log("srv", scan_id, "second\n").await.unwrap_err();
        assert!(matches!(error, AppError::Unavailable));
        let read = read_scan_log_tail(&srv_dir, scan_id, 100).unwrap().unwrap();
        assert_eq!(read.lines, vec!["first"]);
    }

    #[tokio::test]
    async fn begin_scan_log_rejects_a_malformed_id_before_any_write() {
        let (app, _store, temp) = application_with_instance().await;
        let srv_dir = temp.path().canonicalize().unwrap().join("instances/srv");
        let error = app.begin_scan_log("srv", "../escape", "x").await.unwrap_err();
        assert!(matches!(error, AppError::Invalid(_)));
        assert!(!srv_dir.join(SCAN_LOG_DIR).exists());
    }

    struct StubAuth;
    #[async_trait::async_trait]
    impl Authenticator for StubAuth {
        async fn authenticate(&self, _session: &str) -> Result<Actor, AuthError> {
            Ok(Actor {
                sub: "user:test".into(),
                username: "test".into(),
            })
        }
    }

    #[tokio::test]
    async fn route_is_mounted_behind_auth() {
        let (app, _store, temp) = application_with_instance().await;
        let srv_dir = temp.path().canonicalize().unwrap().join("instances/srv");
        seed_scan_log(&srv_dir, "scan-1700000000000-0", "hello\n");
        let router = routes_to_test(app, Arc::new(StubAuth));
        let base = spawn(router).await;
        let client = reqwest::Client::new();

        let unauth = client
            .get(format!("{base}/api/instances/srv/mod-scans/scan-1700000000000-0/log"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        let ok = client
            .get(format!("{base}/api/instances/srv/mod-scans/scan-1700000000000-0/log?tail=1"))
            .header("Cookie", "mcs_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = ok.json().await.unwrap();
        assert_eq!(body["lines"], serde_json::json!(["hello"]));

        let missing = client
            .get(format!("{base}/api/instances/ghost/mod-scans/scan-1700000000000-0/log"))
            .header("Cookie", "mcs_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
    }

    fn routes_to_test(app: Arc<Application>, authenticator: Arc<dyn Authenticator>) -> Router {
        let state = state(app);
        let routes = Router::new()
            .route("/api/instances/:id/mod-scans/:scan_id/log", get(get_scan_log))
            .with_state(state);
        auth::protected_router(routes, authenticator, "http://localhost:3000".into())
    }

    async fn spawn(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        format!("http://{addr}")
    }
}
