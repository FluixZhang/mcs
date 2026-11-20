//! Per-run process log browsing API.
//!
//! The supervisor writes one file per supervised run to
//! `<instance_dir>/.mcs/runs/<log_id>.log` (see `instance::manager`). This
//! module exposes the retained run logs for one instance:
//!
//! * `GET /api/instances/:id/logs` — every retained run log, newest first,
//!   with the current run marked and the retention ceiling.
//! * `GET /api/instances/:id/logs/:log_id` — a bounded tail of one run log.
//! * `GET /api/instances/:id/logs/:log_id/download` — the raw log as an attachment.
//! * `DELETE /api/instances/:id/logs/:log_id` — remove one non-current log.
//!
//! Every log id is validated as a plain `<digits>` or `<digits>-<n>` token, so
//! it can never be a path. Log files are opened through a pinned, `O_NOFOLLOW`
//! directory descriptor and must be single-link regular files; a symlink, hard
//! link, directory or FIFO is rejected, never followed.
use crate::application::{AppError, Application};
use crate::auth::{self, Authenticator};
use crate::instance::{RunLogInfo, RUN_LOG_RETENTION};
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
/// Mirrors the supervisor's per-file log ceiling (`instance::manager`).
pub const RUN_LOG_LIMIT: u64 = 4 * 1024 * 1024;
const LOGS_DIR: &str = ".mcs";
const RUNS_DIR: &str = "runs";

struct LogsState {
    app: Arc<Application>,
}

/// `GET /api/instances/:id/logs` response.
#[derive(Debug, Serialize)]
struct LogsView {
    logs: Vec<RunLogInfo>,
    retention: usize,
}

/// `GET /api/instances/:id/logs/:log_id` response.
#[derive(Debug, Serialize)]
struct LogContentView {
    id: String,
    lines: Vec<String>,
    truncated: bool,
}

#[derive(Debug, Deserialize)]
struct TailQuery {
    tail: Option<usize>,
}

/// A bounded tail of one run log, plus the position/identity needed to continue
/// streaming from exactly where the snapshot ended.
#[derive(Debug, Default)]
pub struct LogTail {
    pub lines: Vec<String>,
    pub truncated: bool,
    pub len: u64,
    pub identity: Option<(u64, u64)>,
}

// --- Safe run-log access ---------------------------------------------------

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

/// Open `<instance_dir>/.mcs/runs/<log_id>.log` safely, or `Ok(None)` when it
/// does not exist. The id must be a validated token; a symlink, hard link,
/// directory or FIFO is an error, never silently followed.
pub fn open_run_log(instance_dir: &FsPath, log_id: &str) -> std::io::Result<Option<std::fs::File>> {
    Ok(open_run_log_entry(instance_dir, log_id, libc::O_RDONLY)?.map(|(_, file)| file))
}

fn open_run_log_entry(
    instance_dir: &FsPath,
    log_id: &str,
    flags: i32,
) -> std::io::Result<Option<(std::fs::File, std::fs::File)>> {
    if !crate::instance::valid_run_log_id(log_id) {
        return Err(std::io::Error::other("Invalid run log id"));
    }
    let root = match open_dir_nofollow(instance_dir) {
        Ok(dir) => dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let logs = match open_relative(&root, OsStr::new(LOGS_DIR), libc::O_RDONLY | libc::O_DIRECTORY) {
        Ok(dir) => dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let runs = match open_relative(&logs, OsStr::new(RUNS_DIR), libc::O_RDONLY | libc::O_DIRECTORY) {
        Ok(dir) => dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let name = format!("{log_id}.log");
    let file = match open_relative(&runs, OsStr::new(&name), flags) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(std::io::Error::other(
            "Run log is not a single-link regular file",
        ));
    }
    Ok(Some((runs, file)))
}

/// Only unlink within the same directory FD used to validate the entry. A
/// concurrent replacement cannot redirect unlinkat outside this directory.
pub(crate) fn unlink_run_log(dir: &FsPath, log_id: &str) -> std::io::Result<()> {
    let (runs, _file) = open_run_log_entry(dir, log_id, libc::O_PATH)?
        .ok_or(std::io::ErrorKind::NotFound)?;
    let name = CString::new(format!("{log_id}.log"))?;
    // SAFETY: pinned parent, validated single component, never follows links.
    if unsafe { libc::unlinkat(runs.as_raw_fd(), name.as_ptr(), 0) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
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

/// Read the last `n` lines and the file's end position/identity. When the log is
/// larger than the supervisor's ceiling the read is windowed to the final
/// [`RUN_LOG_LIMIT`] bytes; the dropped earlier content marks the result
/// truncated.
pub fn read_run_log_tail(instance_dir: &FsPath, log_id: &str, n: usize) -> std::io::Result<Option<LogTail>> {
    let Some(mut file) = open_run_log(instance_dir, log_id)? else {
        return Ok(None);
    };
    let metadata = file.metadata()?;
    let identity = Some((metadata.dev(), metadata.ino()));
    let len = metadata.len();
    let capped = len > RUN_LOG_LIMIT;
    if capped {
        file.seek(SeekFrom::Start(len - RUN_LOG_LIMIT))?;
    }
    let mut bytes = Vec::new();
    file.take(RUN_LOG_LIMIT).read_to_end(&mut bytes)?;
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
        identity,
    }))
}

/// The newest run log id for an instance, or `None` when it has no run logs.
/// The newest file is the current run while the child is alive and the last run
/// once it has stopped.
pub fn latest_run_log_id(instance_dir: &FsPath) -> Option<String> {
    crate::instance::scan_run_logs(instance_dir, None)
        .into_iter()
        .next()
        .map(|log| log.id)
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

/// `GET /api/instances/:id/logs`: every retained run log, newest first.
async fn list_logs(
    State(state): State<Arc<LogsState>>,
    Path(id): Path<String>,
) -> Result<Json<LogsView>, ApiError> {
    let instance = state.app.get(&id).await?;
    let current = state.app.active_run_log_id(&id).await;
    let logs = crate::instance::scan_run_logs(&instance.metadata.instance_dir, current.as_deref());
    Ok(Json(LogsView {
        logs,
        retention: RUN_LOG_RETENTION,
    }))
}

/// `GET /api/instances/:id/logs/:log_id`: a bounded tail of one run log.
async fn get_log_content(
    State(state): State<Arc<LogsState>>,
    Path((id, log_id)): Path<(String, String)>,
    Query(query): Query<TailQuery>,
) -> Result<Json<LogContentView>, ApiError> {
    // A malformed id (a path, dot or empty token) is a client error, not a probe.
    if !crate::instance::valid_run_log_id(&log_id) {
        return Err(ApiError(AppError::Invalid("Invalid run log id".into())));
    }
    let instance = state.app.get(&id).await?;
    let tail = query.tail.unwrap_or(DEFAULT_TAIL).clamp(1, MAX_TAIL);
    let read = read_run_log_tail(&instance.metadata.instance_dir, &log_id, tail).map_err(|error| {
        tracing::error!(%error, "Run log read failed");
        ApiError(AppError::Unavailable)
    })?;
    let Some(read) = read else {
        return Err(ApiError(AppError::NotFound));
    };
    Ok(Json(LogContentView {
        id: log_id,
        lines: read.lines,
        truncated: read.truncated,
    }))
}

async fn delete_log(
    State(state): State<Arc<LogsState>>,
    Path((id, log_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    state.app.delete_run_log(&id, &log_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn download_log(
    State(state): State<Arc<LogsState>>,
    Path((id, log_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    use tokio::io::AsyncReadExt;
    if !crate::instance::valid_run_log_id(&log_id) {
        return Err(ApiError(AppError::Invalid("Invalid run log id".into())));
    }
    let instance = state.app.get(&id).await?;
    let file = open_run_log(&instance.metadata.instance_dir, &log_id)
        .map_err(|_| AppError::Unavailable)?.ok_or(AppError::NotFound)?;
    let size = file.metadata().map_err(|_| AppError::Unavailable)?.len();
    // Snapshot the length: never chase a live writer or buffer an entire
    // (possibly migrated, oversized) file. Stream raw bytes from the safe FD.
    let stream = futures_util::stream::try_unfold(
        (tokio::fs::File::from_std(file), size), |(mut file, left)| async move {
            if left == 0 { return Ok::<_, std::io::Error>(None); }
            let mut bytes = vec![0; left.min(64 * 1024) as usize];
            let n = file.read(&mut bytes).await?;
            if n == 0 { return Err(std::io::ErrorKind::UnexpectedEof.into()); }
            bytes.truncate(n);
            Ok(Some((bytes, (file, left - n as u64))))
        },
    );
    Ok(Response::builder()
        .header("content-type", "text/plain; charset=utf-8")
        .header("content-disposition", format!("attachment; filename=\"{log_id}.log\""))
        .header("content-length", size)
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .body(axum::body::Body::from_stream(stream)).map_err(|_| AppError::Unavailable)?)
}

/// Protected run-log routes. The parent router mounts this.
pub fn router(
    app: Arc<Application>,
    authenticator: Arc<dyn Authenticator>,
    origin: String,
) -> Router {
    let state = Arc::new(LogsState { app });
    let routes = Router::new()
        .route("/api/instances/:id/logs", get(list_logs))
        .route("/api/instances/:id/logs/:log_id", get(get_log_content).delete(delete_log))
        .route("/api/instances/:id/logs/:log_id/download", get(download_log))
        .with_state(state);
    auth::protected_router(routes, authenticator, origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{
        ApplicationConfig, ApplicationStore, ProcessInspector, SqliteStore, StoredInstance,
    };
    use crate::installer::types::LaunchSpec;
    use crate::instance::{valid_run_log_id, InstanceMetadata, InstanceState};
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

    /// An application with a `srv` instance, seeded directly through the store
    /// so no Java or network is needed.
    async fn application_with_instances() -> (Arc<Application>, tempfile::TempDir) {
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
        let srv_dir = instances_root.join("srv");
        std::fs::create_dir_all(&srv_dir).unwrap();
        store
            .insert_instance(StoredInstance {
                metadata: metadata("srv", &srv_dir, &java),
                last_error: None,
                recovery_required: false,
            })
            .await
            .unwrap();
        let app =
            Application::initialize_with_inspector(config, store, Arc::new(NoopInspector))
                .await
                .unwrap();
        (app, temp)
    }

    fn state(app: Arc<Application>) -> Arc<LogsState> {
        Arc::new(LogsState { app })
    }

    #[tokio::test]
    async fn download_streams_the_entire_raw_log_and_delete_only_removes_that_log() {
        let (app, temp) = application_with_instances().await;
        let dir = temp.path().join("instances/srv");
        seed_run_log(&dir, "1", "untouched");
        let raw = vec![0xfe; RUN_LOG_LIMIT as usize + 1];
        std::fs::write(dir.join(".mcs/runs/2-1.log"), &raw).unwrap();
        let req = |id: &str, log_id: &str| {
            (State(state(app.clone())), Path((id.to_owned(), log_id.to_owned())))
        };
        let (state, path) = req("srv", "2-1");
        let response = download_log(state, path).await.unwrap();
        assert_eq!(response.headers()["content-disposition"], "attachment; filename=\"2-1.log\"");
        assert_eq!(response.headers()["content-length"], raw.len().to_string());
        let (state, path) = req("srv", "2-1");
        assert_eq!(delete_log(state, path).await.unwrap(), StatusCode::NO_CONTENT);
        assert_eq!(&axum::body::to_bytes(response.into_body(), raw.len()).await.unwrap()[..], raw);
        assert_eq!(std::fs::read(dir.join(".mcs/runs/1.log")).unwrap(), b"untouched");
        for (id, log_id, status) in [("srv", "2-1", StatusCode::NOT_FOUND),
            ("ghost", "1", StatusCode::NOT_FOUND), ("srv", "../1", StatusCode::BAD_REQUEST)] {
            let (s, p) = req(id, log_id);
            assert_eq!(download_log(s, p).await.unwrap_err().into_response().status(), status);
            let (s, p) = req(id, log_id);
            assert_eq!(delete_log(s, p).await.unwrap_err().into_response().status(), status);
        }
    }

    fn seed_run_log(instance_dir: &std::path::Path, log_id: &str, contents: &str) {
        let runs = instance_dir.join(".mcs/runs");
        std::fs::create_dir_all(&runs).unwrap();
        std::fs::write(runs.join(format!("{log_id}.log")), contents).unwrap();
    }

    #[test]
    fn migrated_history_is_readable_without_changing_ids_or_minecraft_logs() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        std::fs::create_dir_all(dir.join("logs/runs")).unwrap();
        std::fs::write(dir.join("logs/latest.log"), b"Minecraft output\n").unwrap();
        std::fs::write(dir.join("logs/runs/1700000000000.log"), b"historical output\n").unwrap();
        std::fs::create_dir(dir.join(".mcs")).unwrap();
        std::fs::rename(dir.join("logs/runs"), dir.join(".mcs/runs")).unwrap();
        assert_eq!(latest_run_log_id(dir).as_deref(), Some("1700000000000"));
        let tail = read_run_log_tail(dir, "1700000000000", 10).unwrap().unwrap();
        assert_eq!(tail.lines, vec!["historical output"]);
        assert_eq!(std::fs::read(dir.join("logs/latest.log")).unwrap(), b"Minecraft output\n");
    }

    #[test]
    fn run_log_reader_rejects_symlinked_directories_hardlinks_and_fifos() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let dir = temp.path();
        std::fs::write(outside.path().join("1.log"), b"outside").unwrap();
        symlink(outside.path(), dir.join(".mcs")).unwrap();
        assert!(open_run_log(dir, "1").is_err());
        assert!(unlink_run_log(dir, "1").is_err());
        std::fs::remove_file(dir.join(".mcs")).unwrap();
        std::fs::create_dir(dir.join(".mcs")).unwrap();
        symlink(outside.path(), dir.join(".mcs/runs")).unwrap();
        assert!(open_run_log(dir, "1").is_err());
        assert!(unlink_run_log(dir, "1").is_err());
        std::fs::remove_file(dir.join(".mcs/runs")).unwrap();
        std::fs::create_dir(dir.join(".mcs/runs")).unwrap();
        std::fs::hard_link(outside.path().join("1.log"), dir.join(".mcs/runs/1.log")).unwrap();
        assert!(open_run_log(dir, "1").is_err());
        assert!(unlink_run_log(dir, "1").is_err());
        std::fs::remove_file(dir.join(".mcs/runs/1.log")).unwrap();
        let fifo = CString::new(dir.join(".mcs/runs/1.log").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(open_run_log(dir, "1").is_err());
        assert!(unlink_run_log(dir, "1").is_err());
        assert_eq!(std::fs::read(outside.path().join("1.log")).unwrap(), b"outside");
    }

    #[test]
    fn run_log_id_validation_rejects_paths_and_dots() {
        assert!(valid_run_log_id("1793880000000"));
        assert!(valid_run_log_id("1793880000000-2"));
        for bad in [
            "", "abc", "12a", "..", ".", "-1", "1-", "1-2-3", "1.2", "a/b", "1/2", " 1",
            "1700000000000.log",
        ] {
            assert!(!valid_run_log_id(bad), "must reject {bad:?}");
        }
    }

    #[test]
    fn open_run_log_rejects_symlinks_and_path_ids() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let runs = dir.join(".mcs/runs");
        std::fs::create_dir_all(&runs).unwrap();
        let target = dir.join("secret");
        std::fs::write(&target, b"secret").unwrap();
        std::os::unix::fs::symlink(&target, runs.join("1700000000000.log")).unwrap();
        assert!(open_run_log(&dir, "1700000000000").is_err());
        assert!(unlink_run_log(&dir, "1700000000000").is_err());
        assert!(runs.join("1700000000000.log").is_symlink());
        assert!(open_run_log(&dir, "../secret").is_err());
        assert!(open_run_log(&dir, "1700000000000/../secret").is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"secret");
    }

    #[test]
    fn scan_marks_the_current_run_and_skips_non_regular_entries() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        seed_run_log(&dir, "1700000000000", "a\n");
        seed_run_log(&dir, "1700000000001", "b\n");
        let runs = dir.join(".mcs/runs");
        std::fs::create_dir(runs.join("9999999999999.log")).unwrap();
        let logs = crate::instance::scan_run_logs(&dir, Some("1700000000001"));
        assert_eq!(logs.len(), 2, "directories are skipped, never counted");
        assert_eq!(logs[0].id, "1700000000001");
        assert!(logs[0].current);
        assert!(!logs[1].current);
    }

    #[tokio::test]
    async fn logs_endpoint_lists_newest_first_and_404s_unknown_instance() {
        let (app, temp) = application_with_instances().await;
        let srv_dir = temp.path().canonicalize().unwrap().join("instances/srv");
        seed_run_log(&srv_dir, "1700000000000", "old\n");
        seed_run_log(&srv_dir, "1700000000001", "new\n");

        let Json(view) = list_logs(State(state(app.clone())), Path("srv".into()))
            .await
            .unwrap();
        assert_eq!(view.retention, RUN_LOG_RETENTION);
        let ids: Vec<&str> = view.logs.iter().map(|log| log.id.as_str()).collect();
        assert_eq!(ids, vec!["1700000000001", "1700000000000"]);
        assert!(view.logs.iter().all(|log| !log.current), "stopped instance has no current run");
        assert_eq!(
            serde_json::to_string(&view).unwrap(),
            r#"{"logs":[{"id":"1700000000001","started_at_ms":1700000000001,"size_bytes":4,"current":false},{"id":"1700000000000","started_at_ms":1700000000000,"size_bytes":4,"current":false}],"retention":50}"#
        );

        let error = list_logs(State(state(app)), Path("ghost".into())).await.unwrap_err();
        assert!(matches!(error, ApiError(AppError::NotFound)));
        assert_eq!(error.into_response().status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn content_endpoint_tails_truncates_and_rejects_bad_ids() {
        let (app, temp) = application_with_instances().await;
        let srv_dir = temp.path().canonicalize().unwrap().join("instances/srv");
        let contents: String = (1..=10).map(|n| format!("line-{n}\n")).collect();
        seed_run_log(&srv_dir, "1700000000000", &contents);

        let Json(view) = get_log_content(
            State(state(app.clone())),
            Path(("srv".into(), "1700000000000".into())),
            Query(TailQuery { tail: Some(3) }),
        )
        .await
        .unwrap();
        assert_eq!(view.id, "1700000000000");
        assert_eq!(view.lines, vec!["line-8", "line-9", "line-10"]);
        assert!(view.truncated);
        assert_eq!(
            serde_json::to_string(&view).unwrap(),
            r#"{"id":"1700000000000","lines":["line-8","line-9","line-10"],"truncated":true}"#
        );

        let Json(all) = get_log_content(
            State(state(app.clone())),
            Path(("srv".into(), "1700000000000".into())),
            Query(TailQuery { tail: None }),
        )
        .await
        .unwrap();
        assert_eq!(all.lines.len(), 10);
        assert!(!all.truncated);

        // Unknown log id for a known instance is 404.
        let error = get_log_content(
            State(state(app.clone())),
            Path(("srv".into(), "1700000009999".into())),
            Query(TailQuery { tail: None }),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ApiError(AppError::NotFound)));

        // Unknown instance is 404.
        let error = get_log_content(
            State(state(app.clone())),
            Path(("ghost".into(), "1700000000000".into())),
            Query(TailQuery { tail: None }),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ApiError(AppError::NotFound)));

        // A traversal-ish or malformed id is rejected as a client error.
        for bad in ["..", "1700000000000/../etc", "abc", "1700000000000.log"] {
            let error = get_log_content(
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
}
