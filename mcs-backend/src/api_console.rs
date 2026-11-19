//! Real instance console: process log tail, live stream and stdin command.
//!
//! All three routes are mounted behind [`crate::auth::protected_router`]. GETs
//! are read-only; the POST requires the standard exact `Origin` +
//! `X-MCS-Request: 1` CSRF pair. The supervisor writes one log file per
//! supervised run to `<instance_dir>/.mcs/runs/<log_id>.log` (see
//! `instance::manager`), so a restart never mixes two runs in one file. The
//! console tails the current run while the process is alive and retains its
//! last output after stop/crash, including after a page reload. A new run gets
//! its own log id and replaces the console snapshot (never mixes histories).
//!
//! Safe readers pin paths with O_NOFOLLOW and reject symlinks/hard links.
//! `GET /api/instances/:id/console?tail=N` returns bounded lines, state,
//! log_id and last_error. Commands still require a running owned process;
//! Tab completion requires a connected bridge. WebSocket snapshots/state
//! frames carry the same log identity and exit reason, with incremental lines.
use crate::application::{AppError, Application};
use crate::auth::{self, Authenticator};
use crate::instance::InstanceState;
use axum::{
    extract::{
        rejection::JsonRejection,
        ws::{Message, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, Path, Query, State,
    },
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    io::{Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::Path as FsPath,
    sync::Arc,
    time::Duration,
};

/// Default number of trailing log lines returned when `tail` is absent.
const DEFAULT_TAIL: usize = 500;
/// Hard ceiling on a requested tail so one request cannot read an unbounded log.
const MAX_TAIL: usize = 5000;
/// A console command longer than this is rejected before it reaches the child.
const MAX_COMMAND_LEN: usize = 1000;
/// A completion buffer longer than this is rejected before it reaches the bridge.
const MAX_COMPLETION_BUFFER: usize = 4096;
/// User-facing message when tab completion is unsupported because no mc-bridge
/// runtime is connected to the instance.
const COMPLETION_UNAVAILABLE_MESSAGE: &str =
    "Tab 补全需要 mc-bridge 桥接模组，当前实例未连接桥接";
/// JSON request bodies (the command) are tiny; keep the default small.
const JSON_BODY_LIMIT: usize = 64 * 1024;
/// Mirrors the supervisor's per-file log ceiling (`instance::manager`).
const PROCESS_LOG_LIMIT: u64 = 4 * 1024 * 1024;
/// Live-stream poll interval.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

struct ConsoleState {
    app: Arc<Application>,
}

/// `GET /api/instances/:id/console` response.
#[derive(Debug, Serialize)]
struct ConsoleView {
    instance_id: String,
    state: &'static str,
    lines: Vec<String>,
    truncated: bool,
    log_id: Option<String>,
    last_error: Option<String>,
}

/// `POST /api/instances/:id/console` response.
#[derive(Debug, Serialize)]
struct AcceptedView {
    accepted: bool,
}

/// `GET /api/instances/:id/console/complete` response. Suggestions are passed
/// through verbatim from the bridge (`start`/`end` are UTF-16 code-unit offsets).
#[derive(Debug, Serialize)]
struct CompletionView {
    suggestions: Vec<crate::bridge::Suggestion>,
    truncated: bool,
}
impl From<crate::bridge::CompletionResult> for CompletionView {
    fn from(result: crate::bridge::CompletionResult) -> Self {
        Self {
            suggestions: result.suggestions,
            truncated: result.truncated,
        }
    }
}

#[derive(Debug, Deserialize)]
struct TailQuery {
    tail: Option<usize>,
}

/// `GET /api/instances/:id/console/complete` query. `cursor` defaults to the end
/// of `buffer`; both are validated before the bridge is called.
#[derive(Debug, Deserialize)]
struct CompleteQuery {
    #[serde(default)]
    buffer: String,
    cursor: Option<usize>,
}

/// `POST /api/instances/:id/console` body. Unknown fields are rejected so a
/// typo cannot silently drop the command.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandInput {
    command: String,
}

/// Starting/Running own an active process. Read-only log access is independent
/// of liveness so stopped/crashed instances retain their diagnostic output.
fn has_current_run(state: InstanceState) -> bool {
    matches!(state, InstanceState::Starting | InstanceState::Running)
}

/// Process state for console controls; history remains readable in all states.
fn console_state(state: InstanceState) -> &'static str {
    match state {
        InstanceState::Starting | InstanceState::Running => "running",
        InstanceState::Crashed => "crashed",
        _ => "stopped",
    }
}

/// Strip at most one leading `/` so a user-typed `/say hi` reaches the bare
/// server console as `say hi`. Minecraft's console takes bare commands.
fn bare_command(command: &str) -> &str {
    command.strip_prefix('/').unwrap_or(command)
}

/// Reject a command that cannot be a bare console line. Control bytes would let
/// one request inject multiple stdin lines; an empty line is meaningless.
fn validate_command(command: &str) -> Result<(), AppError> {
    if command.chars().count() > MAX_COMMAND_LEN {
        return Err(AppError::Invalid(format!(
            "Command must be at most {MAX_COMMAND_LEN} characters"
        )));
    }
    if command.contains('\r') || command.contains('\n') || command.contains('\0') {
        return Err(AppError::Invalid(
            "Command must not contain CR, LF or NUL".into(),
        ));
    }
    if command.is_empty() {
        return Err(AppError::Invalid("Command must not be empty".into()));
    }
    Ok(())
}

/// Validate the user's raw command after stripping one optional leading slash,
/// returning the bare form that is written to the child's stdin.
fn prepare_command(command: &str) -> Result<&str, AppError> {
    let bare = bare_command(command);
    validate_command(bare)?;
    Ok(bare)
}

/// Validate a completion request: bound the buffer and keep the cursor inside it
/// (in bytes, matching the query contract) before the bridge is called.
fn validate_completion(buffer: &str, cursor: usize) -> Result<(), AppError> {
    if buffer.len() > MAX_COMPLETION_BUFFER {
        return Err(AppError::Invalid(format!(
            "buffer must be at most {MAX_COMPLETION_BUFFER} bytes"
        )));
    }
    if cursor > buffer.len() {
        return Err(AppError::Invalid(
            "cursor must not exceed the buffer length".into(),
        ));
    }
    Ok(())
}

/// The tail plus the file position/identity needed to continue streaming from
/// exactly where the snapshot ended.
#[derive(Debug, Default)]
struct TailRead {
    lines: Vec<String>,
    truncated: bool,
    len: u64,
    identity: Option<(u64, u64)>,
}

// --- Safe log access -------------------------------------------------------
//
// Run logs live under `.mcs/runs/` and are opened through the shared reader in
// `crate::api_logs`, which pins every path component with `O_NOFOLLOW` and
// rejects symlinks, hard links and non-regular files.

/// Open the current run's log, or `Ok(None)` when it does not exist yet.
fn open_log_file(instance_dir: &FsPath, log_id: &str) -> std::io::Result<Option<std::fs::File>> {
    crate::api_logs::open_run_log(instance_dir, log_id)
}

/// Read the last `n` lines of `log_id` plus the file's end position/identity.
fn read_tail(instance_dir: &FsPath, log_id: &str, n: usize) -> std::io::Result<TailRead> {
    match crate::api_logs::read_run_log_tail(instance_dir, log_id, n)? {
        Some(tail) => Ok(TailRead {
            lines: tail.lines,
            truncated: tail.truncated,
            len: tail.len,
            identity: tail.identity,
        }),
        None => Ok(TailRead::default()),
    }
}

/// Incremental reader that tracks a byte offset and the file identity, so a
/// rotation or truncation restarts from the beginning of the current file.
struct LogTracker {
    offset: u64,
    identity: Option<(u64, u64)>,
    pending: Vec<u8>,
}

impl LogTracker {
    fn new(offset: u64, identity: Option<(u64, u64)>) -> Self {
        Self {
            offset,
            identity,
            pending: Vec::new(),
        }
    }

    /// Return every complete line appended since the last call. A trailing
    /// partial line is buffered until its newline arrives.
    fn poll(&mut self, instance_dir: &FsPath, log_id: &str) -> std::io::Result<Vec<String>> {
        let Some(mut file) = open_log_file(instance_dir, log_id)? else {
            return Ok(Vec::new());
        };
        let metadata = file.metadata()?;
        let identity = (metadata.dev(), metadata.ino());
        let len = metadata.len();
        if self.identity != Some(identity) || len < self.offset {
            // Rotation (new inode) or truncation (shorter file): restart.
            self.offset = 0;
            self.pending.clear();
        }
        self.identity = Some(identity);

        let mut lines = Vec::new();
        if len > self.offset {
            file.seek(SeekFrom::Start(self.offset))?;
            let to_read = (len - self.offset).min(PROCESS_LOG_LIMIT);
            let mut bytes = Vec::with_capacity(to_read as usize);
            file.take(to_read).read_to_end(&mut bytes)?;
            self.offset += bytes.len() as u64;
            self.pending.extend_from_slice(&bytes);
            while let Some(position) = self.pending.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=position).collect();
                lines.push(String::from_utf8_lossy(&line[..line.len() - 1]).into_owned());
            }
            // A line that never terminates must not grow without bound.
            if self.pending.len() > PROCESS_LOG_LIMIT as usize {
                lines.push(String::from_utf8_lossy(&self.pending).into_owned());
                self.pending.clear();
            }
        }
        Ok(lines)
    }
}

/// API-layer error. Mostly wraps [`AppError`], plus one console-specific case
/// (tab completion needs the mc-bridge runtime) that has its own status/code.
enum ApiError {
    App(AppError),
    /// Tab completion is unsupported because no mc-bridge runtime is connected.
    CompletionUnavailable,
}
impl std::fmt::Debug for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::App(error) => f.debug_tuple("ApiError").field(error).finish(),
            ApiError::CompletionUnavailable => f.write_str("ApiError::CompletionUnavailable"),
        }
    }
}
impl From<AppError> for ApiError {
    fn from(error: AppError) -> Self {
        ApiError::App(error)
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            ApiError::CompletionUnavailable => (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "completion_unavailable",
                    "message": COMPLETION_UNAVAILABLE_MESSAGE,
                })),
            )
                .into_response(),
            ApiError::App(error) => {
                let (status, code) = match &error {
                    AppError::Invalid(_) => (StatusCode::BAD_REQUEST, "invalid_request"),
                    AppError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
                    AppError::Conflict(_) => (StatusCode::CONFLICT, "state_conflict"),
                    AppError::Preflight(_) => (StatusCode::UNPROCESSABLE_ENTITY, "preflight_failed"),
                    AppError::Unavailable => {
                        (StatusCode::SERVICE_UNAVAILABLE, "application_unavailable")
                    }
                };
                (status, Json(json!({"error": code, "message": error.to_string()})))
                    .into_response()
            }
        }
    }
}

/// Tail the most recent run, whether active or finished. Unknown instance = 404;
/// a missing log yields an empty successful response.
async fn get_console(
    State(state): State<Arc<ConsoleState>>,
    Path(id): Path<String>,
    Query(query): Query<TailQuery>,
) -> Result<Json<ConsoleView>, ApiError> {
    let instance = state.app.get(&id).await?;
    let tail = query.tail.unwrap_or(DEFAULT_TAIL).clamp(1, MAX_TAIL);
    // Preserve the last run after exit; a fresh run gets a separate log id.
    let log_id = crate::api_logs::latest_run_log_id(&instance.metadata.instance_dir);
    let read = match log_id.as_deref() {
        Some(log_id) => read_tail(&instance.metadata.instance_dir, log_id, tail).map_err(|error| {
            tracing::error!(%error, "Console log tail failed");
            ApiError::App(AppError::Unavailable)
        })?,
        None => TailRead::default(),
    };
    Ok(Json(ConsoleView {
        instance_id: instance.metadata.id,
        state: console_state(instance.metadata.state),
        lines: read.lines,
        truncated: read.truncated,
        log_id,
        last_error: instance.last_error,
    }))
}

/// `POST /api/instances/:id/console`: write one bare command to the running
/// child's stdin. A stopped/crashed instance has no stdin and is a 409.
async fn post_console(
    State(state): State<Arc<ConsoleState>>,
    Path(id): Path<String>,
    payload: Result<Json<CommandInput>, JsonRejection>,
) -> Result<(StatusCode, Json<AcceptedView>), ApiError> {
    let Json(input) = payload.map_err(|error| ApiError::App(AppError::Invalid(error.body_text())))?;
    let instance = state.app.get(&id).await?;
    let command = prepare_command(&input.command).map_err(ApiError::App)?;
    if instance.metadata.state != InstanceState::Running {
        return Err(ApiError::App(AppError::Conflict(
            "Instance is not running; console stdin is unavailable".into(),
        )));
    }
    state.app.send_console_command(&id, command).await?;
    Ok((StatusCode::ACCEPTED, Json(AcceptedView { accepted: true })))
}

/// `GET /api/instances/:id/console/complete`: tab completion via the connected
/// mc-bridge runtime. A buffer/cursor that fails validation is a 400; an unknown
/// instance is a 404; a missing bridge runtime is a distinct 409 so it never
/// looks like an empty suggestion list.
async fn get_console_complete(
    State(state): State<Arc<ConsoleState>>,
    Path(id): Path<String>,
    Query(query): Query<CompleteQuery>,
) -> Result<Json<CompletionView>, ApiError> {
    let buffer = query.buffer;
    let cursor = query.cursor.unwrap_or(buffer.len());
    validate_completion(&buffer, cursor).map_err(ApiError::App)?;
    match state.app.complete_console_command(&id, &buffer, cursor).await {
        Ok(result) => Ok(Json(CompletionView::from(result))),
        // The application layer reports "no bridge runtime" as a conflict so it
        // is distinguishable from a genuine failure (which stays `Unavailable`).
        Err(AppError::Conflict(_)) => Err(ApiError::CompletionUnavailable),
        Err(error) => Err(ApiError::App(error)),
    }
}

/// `GET /api/instances/:id/console/stream`: WebSocket live tail.
async fn console_stream(
    State(state): State<Arc<ConsoleState>>,
    Path(id): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| stream_console(socket, state.app.clone(), id))
}

/// Snapshot a run log plus a tracker positioned at its end, so only lines
/// appended after the snapshot are streamed.
fn run_log_snapshot(directory: &FsPath, log_id: Option<&str>) -> (Vec<String>, LogTracker) {
    match log_id {
        Some(log_id) => match read_tail(directory, log_id, DEFAULT_TAIL) {
            Ok(read) => (read.lines, LogTracker::new(read.len, read.identity)),
            Err(_) => (Vec::new(), LogTracker::new(0, None)),
        },
        None => (Vec::new(), LogTracker::new(0, None)),
    }
}

async fn stream_console(mut socket: WebSocket, app: Arc<Application>, id: String) {
    let instance = match app.get(&id).await {
        Ok(instance) => instance,
        Err(_) => {
            let _ = socket.send(Message::Close(None)).await;
            return;
        }
    };
    let directory = instance.metadata.instance_dir.clone();
    let mut current_state = console_state(instance.metadata.state);
    let mut current_active = has_current_run(instance.metadata.state);
    let mut current_log = crate::api_logs::latest_run_log_id(&directory);
    let mut current_error = instance.last_error.clone();

    // The snapshot also fixes the stream's starting offset so only lines
    // appended after connect are pushed as `lines` frames.
    let (lines, mut tracker) = run_log_snapshot(&directory, current_log.as_deref());
    let snapshot = json!({"type": "snapshot", "lines": lines, "state": current_state, "log_id": current_log, "last_error": current_error});
    if socket.send(Message::Text(snapshot.to_string())).await.is_err() {
        return;
    }
    // An inactive process still exposes its last run and exit reason.
    if !has_current_run(instance.metadata.state) {
        let frame = json!({"type": "state", "state": current_state, "log_id": current_log, "last_error": current_error}).to_string();
        if socket.send(Message::Text(frame)).await.is_err() {
            return;
        }
    }

    let mut ticker = tokio::time::interval(POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            incoming = socket.recv() => match incoming {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                _ => {}
            },
            _ = ticker.tick() => {
                let mut outbox: Vec<Message> = Vec::new();
                let (state, active, last_error) = match app.get(&id).await {
                    Ok(instance) => (
                        console_state(instance.metadata.state),
                        has_current_run(instance.metadata.state),
                        instance.last_error,
                    ),
                    Err(AppError::NotFound) => break,
                    Err(_) => (current_state, current_active, current_error.clone()),
                };
                current_active = active;
                if active || current_log.is_some() {
                    // A new run gets a new file: switch and resend a fresh snapshot.
                    let latest = crate::api_logs::latest_run_log_id(&directory);
                    if latest != current_log {
                        current_log = latest;
                        let (lines, fresh) = run_log_snapshot(&directory, current_log.as_deref());
                        tracker = fresh;
                        outbox.push(Message::Text(json!({
                            "type": "snapshot", "lines": lines, "state": state, "log_id": current_log, "last_error": last_error,
                        }).to_string()));
                    } else if let Some(log_id) = current_log.as_deref() {
                        let new_lines = tracker.poll(&directory, log_id).unwrap_or_default();
                        if !new_lines.is_empty() {
                            outbox.push(Message::Text(
                                json!({"type": "lines", "lines": new_lines}).to_string(),
                            ));
                        }
                    }
                }
                if state != current_state || last_error != current_error {
                    current_state = state;
                    current_error = last_error;
                    outbox.push(Message::Text(
                        json!({"type": "state", "state": state, "log_id": current_log, "last_error": current_error}).to_string(),
                    ));
                }
                for message in outbox {
                    if socket.send(message).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
    let _ = socket.send(Message::Close(None)).await;
}

/// Protected console routes. The parent router mounts this.
pub fn router(
    app: Arc<Application>,
    authenticator: Arc<dyn Authenticator>,
    origin: String,
) -> Router {
    let state = Arc::new(ConsoleState { app });
    routes(state, authenticator, origin)
}

fn routes(
    state: Arc<ConsoleState>,
    authenticator: Arc<dyn Authenticator>,
    origin: String,
) -> Router {
    let routes = Router::new()
        .route(
            "/api/instances/:id/console",
            get(get_console).post(post_console),
        )
        .route(
            "/api/instances/:id/console/complete",
            get(get_console_complete),
        )
        .route("/api/instances/:id/console/stream", get(console_stream))
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
        .with_state(state);
    auth::protected_router(routes, authenticator, origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{ApplicationConfig, ApplicationStore, ProcessInspector, SqliteStore, StoredInstance};
    use crate::auth::{Actor, AuthError};
    use crate::installer::types::LaunchSpec;
    use crate::instance::InstanceMetadata;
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

    /// An application with a `srv` instance and an `empty` instance (no log
    /// directory). Seeded directly through the store so no Java or network is
    /// needed.
    async fn application_with_instances() -> (Arc<Application>, tempfile::TempDir) {
        let (app, _store, temp) = application_with_instances_and_store().await;
        (app, temp)
    }

    /// Same as [`application_with_instances`] but also returns the store, so a
    /// test can drive an instance into `Running` (the console's current-run view
    /// is derived from the persisted instance state).
    async fn application_with_instances_and_store(
    ) -> (Arc<Application>, Arc<dyn ApplicationStore>, tempfile::TempDir) {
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
        let empty_dir = instances_root.join("empty");
        std::fs::create_dir_all(&srv_dir).unwrap();
        std::fs::create_dir_all(&empty_dir).unwrap();
        for (id, dir) in [("srv", &srv_dir), ("empty", &empty_dir)] {
            store
                .insert_instance(StoredInstance {
                    metadata: metadata(id, dir, &java),
                    last_error: None,
                    recovery_required: false,
                })
                .await
                .unwrap();
        }
        let app = Application::initialize_with_inspector(
            config,
            store.clone() as Arc<dyn ApplicationStore>,
            Arc::new(NoopInspector),
        )
        .await
        .unwrap();
        (app, store as Arc<dyn ApplicationStore>, temp)
    }

    /// Persist a chosen state for a fixture instance, since the console's
    /// current-run view is derived from the stored instance state.
    async fn set_state(store: &Arc<dyn ApplicationStore>, id: &str, state: InstanceState) {
        let mut instance = store.get_instance(id).await.unwrap();
        instance.metadata.state = state;
        instance.metadata.pid = (state == InstanceState::Running).then_some(4242);
        store.save_instance(instance).await.unwrap();
    }

    fn state(app: Arc<Application>) -> Arc<ConsoleState> {
        Arc::new(ConsoleState { app })
    }

    /// Deterministic id used to seed a single run log for a test instance.
    const SEEDED_LOG_ID: &str = "1700000000000";

    fn seed_log(instance_dir: &std::path::Path, contents: &str) {
        let runs = instance_dir.join(".mcs/runs");
        std::fs::create_dir_all(&runs).unwrap();
        std::fs::write(runs.join(format!("{SEEDED_LOG_ID}.log")), contents).unwrap();
    }

    #[tokio::test]
    async fn new_run_replaces_previous_history_without_mixing_output() {
        let (app, store, temp) = application_with_instances_and_store().await;
        let dir = temp.path().canonicalize().unwrap().join("instances/srv");
        seed_log(&dir, "old-crash-trace\n");
        std::fs::write(dir.join(".mcs/runs/1700000000001.log"), "new-startup-output\n").unwrap();
        set_state(&store, "srv", InstanceState::Running).await;
        let Json(view) = get_console(State(state(app)), Path("srv".into()), Query(TailQuery { tail: None })).await.unwrap();
        assert_eq!(view.log_id.as_deref(), Some("1700000000001"));
        assert_eq!(view.lines, vec!["new-startup-output"]);
    }

    #[tokio::test]
    async fn stopped_instance_preserves_latest_run_tail() {
        let (app, temp) = application_with_instances().await;
        let srv_dir = temp.path().canonicalize().unwrap().join("instances/srv");
        let contents: String = (1..=10).map(|n| format!("line-{n}\n")).collect();
        seed_log(&srv_dir, &contents);

        // A stopped process keeps the latest run visible, explicitly tagged by id.
        let Json(view) = get_console(
            State(state(app.clone())),
            Path("srv".into()),
            Query(TailQuery { tail: Some(3) }),
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::to_string(&view).unwrap(),
            r#"{"instance_id":"srv","state":"stopped","lines":["line-8","line-9","line-10"],"truncated":true,"log_id":"1700000000000","last_error":null}"#
        );

        // Default tail returns all retained lines; zero clamps to the last line.
        let Json(defaulted) = get_console(
            State(state(app.clone())),
            Path("srv".into()),
            Query(TailQuery { tail: None }),
        )
        .await
        .unwrap();
        assert_eq!(defaulted.lines.len(), 10);
        assert!(!defaulted.truncated);

        let Json(clamped) = get_console(
            State(state(app)),
            Path("srv".into()),
            Query(TailQuery { tail: Some(0) }),
        )
        .await
        .unwrap();
        assert_eq!(clamped.lines, vec!["line-10".to_string()]);
        assert!(clamped.truncated);
    }

    #[tokio::test]
    async fn running_instance_tails_the_current_run_log() {
        let (app, store, temp) = application_with_instances_and_store().await;
        let srv_dir = temp.path().canonicalize().unwrap().join("instances/srv");
        let contents: String = (1..=10).map(|n| format!("line-{n}\n")).collect();
        seed_log(&srv_dir, &contents);
        set_state(&store, "srv", InstanceState::Running).await;

        let Json(view) = get_console(
            State(state(app.clone())),
            Path("srv".into()),
            Query(TailQuery { tail: Some(3) }),
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::to_string(&view).unwrap(),
            r#"{"instance_id":"srv","state":"running","lines":["line-8","line-9","line-10"],"truncated":true,"log_id":"1700000000000","last_error":null}"#
        );

        let Json(all) = get_console(
            State(state(app.clone())),
            Path("srv".into()),
            Query(TailQuery { tail: Some(100) }),
        )
        .await
        .unwrap();
        assert_eq!(all.lines.len(), 10);
        assert!(!all.truncated);
        assert_eq!(all.lines.first().unwrap(), "line-1");
        assert_eq!(all.lines.last().unwrap(), "line-10");

        let Json(clamped) = get_console(
            State(state(app)),
            Path("srv".into()),
            Query(TailQuery { tail: Some(0) }),
        )
        .await
        .unwrap();
        assert_eq!(clamped.lines, vec!["line-10".to_string()]);
        assert!(clamped.truncated);
    }

    #[tokio::test]
    async fn starting_instance_tails_the_current_run_log() {
        // Retain support for transitional instances reported by older services.
        let (app, store, temp) = application_with_instances_and_store().await;
        let srv_dir = temp.path().canonicalize().unwrap().join("instances/srv");
        let contents: String = (1..=10).map(|n| format!("line-{n}\n")).collect();
        seed_log(&srv_dir, &contents);
        set_state(&store, "srv", InstanceState::Starting).await;

        let Json(view) = get_console(
            State(state(app.clone())),
            Path("srv".into()),
            Query(TailQuery { tail: Some(3) }),
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::to_string(&view).unwrap(),
            r#"{"instance_id":"srv","state":"running","lines":["line-8","line-9","line-10"],"truncated":true,"log_id":"1700000000000","last_error":null}"#
        );

        let Json(all) = get_console(
            State(state(app)),
            Path("srv".into()),
            Query(TailQuery { tail: Some(100) }),
        )
        .await
        .unwrap();
        assert_eq!(all.lines.len(), 10);
        assert!(!all.truncated);
        assert_eq!(all.lines.first().unwrap(), "line-1");
        assert_eq!(all.lines.last().unwrap(), "line-10");
    }

    #[tokio::test]
    async fn crashed_instance_preserves_trace_and_last_error() {
        // A crash must preserve the diagnostic output, including after reload.
        let (app, store, temp) = application_with_instances_and_store().await;
        let srv_dir = temp.path().canonicalize().unwrap().join("instances/srv");
        seed_log(&srv_dir, "boom\n");
        set_state(&store, "srv", InstanceState::Crashed).await;
        let mut row = store.get_instance("srv").await.unwrap();
        row.last_error = Some("服务端进程异常退出（退出码 23）".into());
        store.save_instance(row).await.unwrap();

        let Json(view) = get_console(
            State(state(app)),
            Path("srv".into()),
            Query(TailQuery { tail: None }),
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::to_string(&view).unwrap(),
            r#"{"instance_id":"srv","state":"crashed","lines":["boom"],"truncated":false,"log_id":"1700000000000","last_error":"服务端进程异常退出（退出码 23）"}"#
        );
    }

    #[tokio::test]
    async fn stopping_preserves_console_output_and_run_log_files() {
        let (app, store, temp) = application_with_instances_and_store().await;
        let srv_dir = temp.path().canonicalize().unwrap().join("instances/srv");
        let contents: String = (1..=5).map(|n| format!("line-{n}\n")).collect();
        seed_log(&srv_dir, &contents);
        let log_path = srv_dir
            .join(".mcs/runs")
            .join(format!("{SEEDED_LOG_ID}.log"));

        set_state(&store, "srv", InstanceState::Running).await;
        let Json(running) = get_console(
            State(state(app.clone())),
            Path("srv".into()),
            Query(TailQuery { tail: None }),
        )
        .await
        .unwrap();
        assert_eq!(running.state, "running");
        assert_eq!(running.lines.len(), 5);

        set_state(&store, "srv", InstanceState::Stopped).await;
        let Json(stopped) = get_console(
            State(state(app)),
            Path("srv".into()),
            Query(TailQuery { tail: None }),
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::to_string(&stopped).unwrap(),
            r#"{"instance_id":"srv","state":"stopped","lines":["line-1","line-2","line-3","line-4","line-5"],"truncated":false,"log_id":"1700000000000","last_error":null}"#
        );
        // History is preserved on disk: the console never deletes a run log.
        assert!(
            log_path.is_file(),
            "run log must survive the instance stopping"
        );
        assert_eq!(std::fs::read_to_string(&log_path).unwrap(), contents);
    }

    #[tokio::test]
    async fn missing_log_file_is_empty_and_successful() {
        let (app, _temp) = application_with_instances().await;
        let Json(view) = get_console(
            State(state(app)),
            Path("empty".into()),
            Query(TailQuery { tail: None }),
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::to_string(&view).unwrap(),
            r#"{"instance_id":"empty","state":"stopped","lines":[],"truncated":false,"log_id":null,"last_error":null}"#
        );
    }

    #[tokio::test]
    async fn unknown_instance_is_not_found() {
        let (app, _temp) = application_with_instances().await;
        let error = get_console(
            State(state(app)),
            Path("ghost".into()),
            Query(TailQuery { tail: None }),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ApiError::App(AppError::NotFound)));
        assert_eq!(error.into_response().status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn command_validation_rejects_control_bytes_empty_and_oversize() {
        assert!(validate_command("say hi").is_ok());
        assert!(validate_command("op Steve").is_ok());
        assert!(validate_command(&"x".repeat(MAX_COMMAND_LEN)).is_ok());

        assert!(validate_command("say\nhi").is_err(), "LF must be rejected");
        assert!(validate_command("say\rhi").is_err(), "CR must be rejected");
        assert!(validate_command("say\0hi").is_err(), "NUL must be rejected");
        assert!(validate_command("").is_err(), "empty command must be rejected");
        assert!(
            validate_command(&"x".repeat(MAX_COMMAND_LEN + 1)).is_err(),
            "oversized command must be rejected"
        );
    }

    #[test]
    fn prepare_command_strips_one_leading_slash_and_keeps_the_bare_command() {
        // A user-typed slash is stripped exactly once before validation.
        assert_eq!(prepare_command("/say hi").unwrap(), "say hi");
        assert_eq!(prepare_command("say hi").unwrap(), "say hi");
        assert_eq!(prepare_command("//weird").unwrap(), "/weird");
        assert_eq!(prepare_command("/op Steve").unwrap(), "op Steve");
        // A lone slash leaves an empty command, which is rejected.
        assert!(matches!(prepare_command("/"), Err(AppError::Invalid(_))));
        // Control bytes are still rejected after the slash is stripped.
        assert!(matches!(
            prepare_command("/say\nhi"),
            Err(AppError::Invalid(_))
        ));
        // The length check applies to the stripped form.
        assert!(prepare_command(&format!("/{}", "x".repeat(MAX_COMMAND_LEN))).is_ok());
        assert!(matches!(
            prepare_command(&format!("/{}", "x".repeat(MAX_COMMAND_LEN + 1))),
            Err(AppError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn post_while_stopped_is_conflict() {
        let (app, _temp) = application_with_instances().await;
        let error = post_console(
            State(state(app)),
            Path("srv".into()),
            Ok(Json(CommandInput {
                command: "say hi".into(),
            })),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ApiError::App(AppError::Conflict(_))));
        assert_eq!(error.into_response().status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn post_rejects_invalid_command_before_dispatch() {
        let (app, _temp) = application_with_instances().await;
        let error = post_console(
            State(state(app)),
            Path("srv".into()),
            Ok(Json(CommandInput {
                command: "say\nhi".into(),
            })),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ApiError::App(AppError::Invalid(_))));
        assert_eq!(error.into_response().status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn post_unknown_instance_is_not_found() {
        let (app, _temp) = application_with_instances().await;
        let error = post_console(
            State(state(app)),
            Path("ghost".into()),
            Ok(Json(CommandInput {
                command: "say hi".into(),
            })),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ApiError::App(AppError::NotFound)));
    }

    #[tokio::test]
    async fn post_strips_a_single_leading_slash_before_dispatch() {
        // `/say hi`, `say hi` and `//weird` all pass validation and reach the
        // running-stdin check, which is a 409 on the stopped fixture. That
        // proves a slash-prefixed command is no longer rejected as invalid, and
        // the bare form is what would be written to stdin.
        let (app, _temp) = application_with_instances().await;
        for command in ["/say hi", "say hi", "//weird"] {
            let error = post_console(
                State(state(app.clone())),
                Path("srv".into()),
                Ok(Json(CommandInput {
                    command: command.into(),
                })),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(error, ApiError::App(AppError::Conflict(_))),
                "{command:?} must pass validation and reach the running-stdin check"
            );
        }
        // The exact bytes handed to `send_console_command`: one slash stripped.
        assert_eq!(prepare_command("/say hi").unwrap(), "say hi");
        assert_eq!(prepare_command("say hi").unwrap(), "say hi");
        assert_eq!(prepare_command("//weird").unwrap(), "/weird");
    }

    #[tokio::test]
    async fn post_rejects_control_bytes_after_slash_stripping() {
        let (app, _temp) = application_with_instances().await;
        for command in ["say\nhi", "say\rhi", "say\0hi", "/say\nhi", "/\nsay"] {
            let error = post_console(
                State(state(app.clone())),
                Path("srv".into()),
                Ok(Json(CommandInput {
                    command: command.into(),
                })),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(error, ApiError::App(AppError::Invalid(_))),
                "{command:?} must be rejected"
            );
            assert_eq!(error.into_response().status(), StatusCode::BAD_REQUEST);
        }
    }

    #[test]
    fn accepted_view_is_the_202_body() {
        assert_eq!(
            serde_json::to_string(&AcceptedView { accepted: true }).unwrap(),
            r#"{"accepted":true}"#
        );
    }

    #[test]
    fn completion_view_passes_suggestions_through_verbatim() {
        let result = crate::bridge::CompletionResult {
            success: true,
            suggestions: vec![
                crate::bridge::Suggestion {
                    text: "say".into(),
                    start: 0,
                    end: 3,
                    tooltip: Some("Say something".into()),
                },
                crate::bridge::Suggestion {
                    text: "stop".into(),
                    start: 0,
                    end: 3,
                    tooltip: None,
                },
            ],
            truncated: true,
        };
        let view = CompletionView::from(result);
        assert_eq!(
            serde_json::to_string(&view).unwrap(),
            r#"{"suggestions":[{"text":"say","start":0,"end":3,"tooltip":"Say something"},{"text":"stop","start":0,"end":3,"tooltip":null}],"truncated":true}"#
        );
    }

    #[test]
    fn completion_validation_bounds_buffer_and_cursor() {
        assert!(validate_completion("say hi", 6).is_ok());
        assert!(validate_completion("say hi", 0).is_ok());
        assert!(validate_completion(
            &"x".repeat(MAX_COMPLETION_BUFFER),
            MAX_COMPLETION_BUFFER
        )
        .is_ok());

        assert!(matches!(
            validate_completion("say", 4),
            Err(AppError::Invalid(_))
        ));
        assert!(matches!(
            validate_completion(&"x".repeat(MAX_COMPLETION_BUFFER + 1), 0),
            Err(AppError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn complete_without_bridge_is_conflict_not_an_empty_list() {
        // The fixture instances are stopped, so the manager reports that no
        // bridge runtime is connected. That must be a 409 with a distinct code,
        // never a 200 with an empty suggestion list.
        let (app, _temp) = application_with_instances().await;
        let error = get_console_complete(
            State(state(app)),
            Path("srv".into()),
            Query(CompleteQuery {
                buffer: "say h".into(),
                cursor: Some(5),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ApiError::CompletionUnavailable));
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            String::from_utf8(body.to_vec()).unwrap(),
            r#"{"error":"completion_unavailable","message":"Tab 补全需要 mc-bridge 桥接模组，当前实例未连接桥接"}"#
        );
    }

    #[tokio::test]
    async fn complete_rejects_an_out_of_range_cursor_and_oversized_buffer() {
        let (app, _temp) = application_with_instances().await;
        let too_far = get_console_complete(
            State(state(app.clone())),
            Path("srv".into()),
            Query(CompleteQuery {
                buffer: "say".into(),
                cursor: Some(4),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(too_far, ApiError::App(AppError::Invalid(_))));
        assert_eq!(too_far.into_response().status(), StatusCode::BAD_REQUEST);

        let too_big = get_console_complete(
            State(state(app)),
            Path("srv".into()),
            Query(CompleteQuery {
                buffer: "x".repeat(MAX_COMPLETION_BUFFER + 1),
                cursor: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(too_big, ApiError::App(AppError::Invalid(_))));
        assert_eq!(too_big.into_response().status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn complete_unknown_instance_is_not_found() {
        let (app, _temp) = application_with_instances().await;
        let error = get_console_complete(
            State(state(app)),
            Path("ghost".into()),
            Query(CompleteQuery {
                buffer: "say h".into(),
                cursor: Some(5),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ApiError::App(AppError::NotFound)));
        assert_eq!(error.into_response().status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn process_log_symlink_is_rejected_not_followed() {
        let (app, store, temp) = application_with_instances_and_store().await;
        let srv_dir = temp.path().canonicalize().unwrap().join("instances/srv");
        let runs = srv_dir.join(".mcs/runs");
        std::fs::create_dir_all(&runs).unwrap();
        let target = temp.path().canonicalize().unwrap().join("outside.log");
        std::fs::write(&target, b"secret\n").unwrap();
        std::os::unix::fs::symlink(&target, runs.join(format!("{SEEDED_LOG_ID}.log"))).unwrap();
        set_state(&store, "srv", InstanceState::Running).await;

        assert!(
            read_tail(&srv_dir, SEEDED_LOG_ID, 10).is_err(),
            "a symlinked log must be rejected, never followed"
        );
        // The tail route skips the symlink instead of reading it, so the secret
        // outside the instance tree is never exposed.
        let Json(view) = get_console(
            State(state(app)),
            Path("srv".into()),
            Query(TailQuery { tail: None }),
        )
        .await
        .unwrap();
        assert!(view.lines.is_empty());
        assert_eq!(std::fs::read(&target).unwrap(), b"secret\n");
    }

    #[test]
    fn tracker_handles_append_partial_rotation_and_truncation() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        seed_log(&dir, "a\nb\n");
        let runs = dir.join(".mcs/runs");
        let log = runs.join(format!("{SEEDED_LOG_ID}.log"));

        let mut tracker = LogTracker::new(0, None);
        assert_eq!(tracker.poll(&dir, SEEDED_LOG_ID).unwrap(), vec!["a".to_string(), "b".to_string()]);

        // Append a full line plus a partial line.
        std::fs::write(&log, "a\nb\nc\npartial").unwrap();
        assert_eq!(tracker.poll(&dir, SEEDED_LOG_ID).unwrap(), vec!["c".to_string()]);
        // The partial line completes and is emitted whole.
        std::fs::write(&log, "a\nb\nc\npartial-done\n").unwrap();
        assert_eq!(tracker.poll(&dir, SEEDED_LOG_ID).unwrap(), vec!["partial-done".to_string()]);

        // Rotation: the current file is renamed to `.1` and a fresh file begins.
        std::fs::rename(&log, runs.join(format!("{SEEDED_LOG_ID}.log.1"))).unwrap();
        std::fs::write(&log, "after-rotation\n").unwrap();
        assert_eq!(tracker.poll(&dir, SEEDED_LOG_ID).unwrap(), vec!["after-rotation".to_string()]);

        // Truncation in place: a shorter file resets the offset to zero.
        std::fs::write(&log, "x\n").unwrap();
        assert_eq!(tracker.poll(&dir, SEEDED_LOG_ID).unwrap(), vec!["x".to_string()]);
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
    async fn routes_enforce_auth_csrf_and_mount_console_endpoints() {
        let (app, temp) = application_with_instances().await;
        let srv_dir = temp.path().canonicalize().unwrap().join("instances/srv");
        seed_log(&srv_dir, "hello\nworld\n");
        let origin = "https://mcs.example".to_string();
        let router = router(app, Arc::new(StubAuth), origin.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();

        // GET without a session is rejected by the shared auth layer.
        let unauth = client
            .get(format!("{base}/api/instances/srv/console"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        let tail = client
            .get(format!("{base}/api/instances/srv/console?tail=1"))
            .header("Cookie", "auth_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(tail.status(), reqwest::StatusCode::OK);
        assert_eq!(
            tail.json::<serde_json::Value>().await.unwrap(),
            serde_json::json!({
                "instance_id": "srv",
                "state": "stopped",
                "lines": ["world"],
                "truncated": true,
                "log_id": SEEDED_LOG_ID,
                "last_error": null,
            })
        );

        let missing = client
            .get(format!("{base}/api/instances/ghost/console"))
            .header("Cookie", "auth_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);

        // POST without the CSRF pair is forbidden, even with a session.
        let no_csrf = client
            .post(format!("{base}/api/instances/srv/console"))
            .header("Cookie", "auth_session=test")
            .header("Origin", &origin)
            .json(&serde_json::json!({"command": "say hi"}))
            .send()
            .await
            .unwrap();
        assert_eq!(no_csrf.status(), reqwest::StatusCode::FORBIDDEN);

        // With the CSRF pair but a stopped instance: 409 (no stdin).
        let stopped = client
            .post(format!("{base}/api/instances/srv/console"))
            .header("Cookie", "auth_session=test")
            .header("Origin", &origin)
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({"command": "say hi"}))
            .send()
            .await
            .unwrap();
        assert_eq!(stopped.status(), reqwest::StatusCode::CONFLICT);

        // A `/say hi` command is accepted past validation (409 only because the
        // fixture instance is stopped, so there is no stdin).
        let slash = client
            .post(format!("{base}/api/instances/srv/console"))
            .header("Cookie", "auth_session=test")
            .header("Origin", &origin)
            .header("X-MCS-Request", "1")
            .json(&serde_json::json!({"command": "/say hi"}))
            .send()
            .await
            .unwrap();
        assert_eq!(slash.status(), reqwest::StatusCode::CONFLICT);

        // Completion route: auth-protected, 409 (not 200 with []) with no bridge.
        let complete_unauth = client
            .get(format!(
                "{base}/api/instances/srv/console/complete?buffer=say+h&cursor=5"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(complete_unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        let complete = client
            .get(format!(
                "{base}/api/instances/srv/console/complete?buffer=say+h&cursor=5"
            ))
            .header("Cookie", "auth_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(complete.status(), reqwest::StatusCode::CONFLICT);
        assert_eq!(
            complete.json::<serde_json::Value>().await.unwrap(),
            serde_json::json!({
                "error": "completion_unavailable",
                "message": COMPLETION_UNAVAILABLE_MESSAGE,
            })
        );

        let complete_bad_cursor = client
            .get(format!(
                "{base}/api/instances/srv/console/complete?buffer=say&cursor=9"
            ))
            .header("Cookie", "auth_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(
            complete_bad_cursor.status(),
            reqwest::StatusCode::BAD_REQUEST
        );

        let complete_missing = client
            .get(format!(
                "{base}/api/instances/ghost/console/complete?buffer=say&cursor=3"
            ))
            .header("Cookie", "auth_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(complete_missing.status(), reqwest::StatusCode::NOT_FOUND);
    }
}
