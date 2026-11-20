use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fmt,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{mpsc, oneshot, watch},
    time::timeout,
};

pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
#[derive(Clone, Debug)]
pub struct BridgeIdentity {
    pub run_id: String,
    pub loader: String,
    pub loader_version: String,
    pub mc_version: String,
    pub bridge_version: String,
}
#[derive(Clone, Debug)]
pub struct BridgeConfig {
    pub identity: BridgeIdentity,
    /// Manager resolves and secures this root, then chooses a per-run socket.
    pub runtime_root: PathBuf,
    pub handshake_timeout: Duration,
    /// Maximum time without a complete connected frame (also bounds slow framing).
    pub frame_timeout: Duration,
    pub request_timeout: Duration,
    pub write_timeout: Duration,
    pub telemetry_stale_after: Duration,
    /// Requested Java sampling interval, advertised in hello_ack.
    pub telemetry_interval: Duration,
    pub max_frame_bytes: usize,
    pub queue_capacity: usize,
    pub max_pending: usize,
}
/// Environment variable that overrides the built-in bridge runtime socket root.
/// It must be an absolute path so a relative value cannot silently create a
/// socket tree under the process working directory.
const BRIDGE_RUNTIME_ROOT_ENV: &str = "MCS_BRIDGE_RUNTIME_ROOT";
/// Container-correct built-in default. The production container mounts the host
/// data directory at `/data`, so per-run sockets live under `/data/bridge-runtime`
/// rather than a host path that would be re-created inside the container.
const DEFAULT_BRIDGE_RUNTIME_ROOT: &str = "/data/bridge-runtime";

/// Validate a `MCS_BRIDGE_RUNTIME_ROOT` override; relative paths are rejected.
fn parse_runtime_root_env(value: &str) -> Result<PathBuf, crate::config::ConfigError> {
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(crate::config::ConfigError::ValidationError {
            key: "runtime_root".into(),
            reason: format!("{BRIDGE_RUNTIME_ROOT_ENV} must be an absolute path"),
        });
    }
    Ok(path)
}

/// Resolve the runtime socket root with the documented precedence: a persisted
/// config-store override wins, then `MCS_BRIDGE_RUNTIME_ROOT`, then
/// [`DEFAULT_BRIDGE_RUNTIME_ROOT`]. `store_value` must only be `Some` when the
/// store holds an override, i.e. a value that differs from the schema default
/// (the config stores persist only such values).
fn resolve_runtime_root(
    store_value: Option<&str>,
    env_value: Option<&str>,
) -> Result<PathBuf, crate::config::ConfigError> {
    if let Some(value) = store_value {
        return Ok(PathBuf::from(value));
    }
    match env_value {
        Some(value) if !value.trim().is_empty() => parse_runtime_root_env(value),
        _ => Ok(PathBuf::from(DEFAULT_BRIDGE_RUNTIME_ROOT)),
    }
}

/// Read the process environment override, if any.
fn runtime_root_env_value() -> Option<String> {
    std::env::var(BRIDGE_RUNTIME_ROOT_ENV).ok()
}

impl Default for BridgeConfig {
    fn default() -> Self {
        Self {
            identity: BridgeIdentity {
                run_id: String::new(),
                loader: "neoforge".into(),
                loader_version: String::new(),
                mc_version: String::new(),
                bridge_version: String::new(),
            },
            runtime_root: resolve_runtime_root(None, runtime_root_env_value().as_deref())
                .unwrap_or_else(|_| PathBuf::from(DEFAULT_BRIDGE_RUNTIME_ROOT)),
            handshake_timeout: Duration::from_secs(5),
            frame_timeout: Duration::from_secs(30),
            request_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(5),
            telemetry_stale_after: Duration::from_secs(15),
            telemetry_interval: Duration::from_secs(1),
            max_frame_bytes: MAX_FRAME_BYTES,
            queue_capacity: 64,
            max_pending: 128,
        }
    }
}
#[derive(Clone, Debug)]
/// Local IPC session metadata only; this is not peer authentication.
pub struct BridgeSession {
    pub socket_path: PathBuf,
    pub run_id: String,
}
impl BridgeSession {
    /// Environment for the local bridge; contains no authentication credential.
    pub fn env_vars(&self) -> [(std::ffi::OsString, std::ffi::OsString); 2] {
        [
            (
                "MCS_BRIDGE_SOCKET".into(),
                self.socket_path.as_os_str().to_owned(),
            ),
            ("MCS_BRIDGE_RUN_ID".into(), self.run_id.clone().into()),
        ]
    }
}
#[derive(Debug, Clone, thiserror::Error)]
pub enum BridgeError {
    #[error("bridge I/O failure: {0}")]
    Io(String),
    #[error("invalid bridge configuration or request")]
    InvalidInput,
    #[error("bridge run identity mismatch")]
    IdentityMismatch,
    #[error("invalid bridge protocol frame")]
    Protocol,
    #[error("bridge frame exceeds configured limit")]
    FrameTooLarge,
    #[error("bridge operation timed out")]
    Timeout,
    #[error("bridge disconnected")]
    Disconnected,
    #[error("bridge is closed")]
    Closed,
    #[error("bridge request queue is full")]
    Busy,
    #[error("bridge rejected the request")]
    RemoteRejected,
}
impl From<std::io::Error> for BridgeError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CommandResult {
    pub success: bool,
    pub output: Vec<String>,
    #[serde(default)]
    pub output_truncated: bool,
    #[serde(default)]
    pub result: Option<i32>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Suggestion {
    pub text: String,
    pub start: usize,
    pub end: usize,
    #[serde(default)]
    pub tooltip: Option<String>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CompletionResult {
    /// Required in protocol replies; false is surfaced as RemoteRejected.
    pub success: bool,
    pub suggestions: Vec<Suggestion>,
    #[serde(default)]
    pub truncated: bool,
}
#[derive(Debug, Clone)]
pub struct TelemetrySnapshot {
    pub data: Value,
    /// Monotonic receipt instant of the last distinct sample timestamp.
    /// Re-sending a cached sample does not refresh this instant.
    pub received_at: Instant,
    /// Latest transport receipt, including repeated cached samples.
    pub transport_received_at: Instant,
    pub stale: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Waiting,
    Ready,
    Closed,
}
struct Pending {
    kind: &'static str,
    tx: oneshot::Sender<Result<Value, BridgeError>>,
}
struct State {
    generation: u64,
    next_id: u64,
    sender: Option<mpsc::Sender<Value>>,
    pending: HashMap<u64, Pending>,
    telemetry: Option<TelemetrySnapshot>,
    capabilities: Vec<String>,
    rejected_events: u64,
    messages: Option<Arc<crate::messages::MessageCapture>>,
}
pub struct BridgeRuntime {
    config: BridgeConfig,
    session: BridgeSession,
    state: Arc<Mutex<State>>,
    status: watch::Sender<Status>,
    shutdown: watch::Sender<bool>,
    socket_inode: (u64, u64),
}
impl fmt::Debug for BridgeRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BridgeRuntime")
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}
fn server_chat_capable(caps: &[String]) -> bool {
    ["event_chat", "event_server_chat"].iter().all(|cap| caps.iter().any(|c| c == cap))
}
pub(crate) fn message_event_capabilities(caps: &[String]) -> std::collections::BTreeMap<&'static str, bool> {
    let mut events = [
        ("chat", "event_chat"),
        ("player_join", "event_player_join"),
        ("player_leave", "event_player_leave"),
        ("player_death", "event_player_death"),
        ("player_advancement", "event_player_advancement"),
    ].into_iter().map(|(event, cap)| (event, caps.iter().any(|c| c == cap)))
      .collect::<std::collections::BTreeMap<_, _>>();
    events.insert("server_chat", server_chat_capable(caps));
    events
}
impl BridgeRuntime {
    pub fn attach_messages(&self, writer: Arc<crate::messages::MessageCapture>) {
        self.state.lock().unwrap().messages = Some(writer);
    }

    pub fn supports_server_chat(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.sender.is_some() && server_chat_capable(&state.capabilities)
    }

    pub fn message_status(&self) -> serde_json::Value {
        let state = self.state.lock().unwrap();
        let connected = state.sender.is_some();
        let caps = if connected { state.capabilities.as_slice() } else { &[] };
        let events = message_event_capabilities(caps);
        let count = events.values().filter(|&&supported| supported).count();
        json!({"connected":connected,"supported":count>0,"partial":count>0 && count<events.len(),
            "event_capabilities":events,"capabilities":caps,
            "run_id":state.messages.as_ref().map(|w| &w.run_id),
            "rejected_events":state.rejected_events,
            "dropped":state.messages.as_ref().map_or(0, |w| w.dropped.load(std::sync::atomic::Ordering::Relaxed)),
            "storage_failed":state.messages.as_ref().is_some_and(|w| w.storage_failed.load(std::sync::atomic::Ordering::Relaxed))})
    }
    /// Binds a fresh socket; never removes an existing filesystem entry. The parent
    /// directory must be owned by the manager and inaccessible to other users.
    pub async fn bind(
        path: impl AsRef<Path>,
        config: BridgeConfig,
    ) -> Result<Arc<Self>, BridgeError> {
        if config.identity.run_id.is_empty()
            || config.identity.loader_version.is_empty()
            || config.identity.mc_version.is_empty()
            || config.identity.bridge_version.is_empty()
            || config.max_frame_bytes == 0
            || config.max_frame_bytes > MAX_FRAME_BYTES
            || config.queue_capacity == 0
            || config.queue_capacity > 4096
            || config.max_pending == 0
            || config.max_pending > 4096
            || [
                config.handshake_timeout,
                config.frame_timeout,
                config.request_timeout,
                config.write_timeout,
                config.telemetry_stale_after,
                config.telemetry_interval,
            ]
            .iter()
            .any(|d| d.is_zero() || *d > Duration::from_secs(86400))
        {
            return Err(BridgeError::InvalidInput);
        }
        let listener = UnixListener::bind(path.as_ref())?;
        let meta = std::fs::symlink_metadata(path.as_ref())?;
        if let Err(e) =
            std::fs::set_permissions(path.as_ref(), std::fs::Permissions::from_mode(0o600))
        {
            let _ = std::fs::remove_file(path.as_ref());
            return Err(e.into());
        }
        let (status, _) = watch::channel(Status::Waiting);
        let (shutdown, rx) = watch::channel(false);
        let runtime = Arc::new(Self {
            session: BridgeSession {
                socket_path: path.as_ref().to_owned(),
                run_id: config.identity.run_id.clone(),
            },
            config,
            state: Arc::new(Mutex::new(State {
                generation: 0,
                next_id: 1,
                sender: None,
                pending: HashMap::new(),
                telemetry: None,
                capabilities: Vec::new(),
                rejected_events: 0,
                messages: None,
            })),
            status,
            shutdown,
            socket_inode: (meta.dev(), meta.ino()),
        });
        tokio::spawn(serve(Arc::downgrade(&runtime), listener, rx));
        Ok(runtime)
    }
    pub fn session(&self) -> &BridgeSession {
        &self.session
    }
    pub async fn wait_ready(&self) -> Result<(), BridgeError> {
        let mut status = self.status.subscribe();
        // Startup readiness has no deadline. Closing the owned runtime cancels
        // waiters; individual handshake/command I/O stays bounded separately.
            loop {
                let current = *status.borrow_and_update();
                match current {
                    Status::Ready => return Ok(()),
                    Status::Closed => return Err(BridgeError::Closed),
                    Status::Waiting => {}
                }
                status.changed().await.map_err(|_| BridgeError::Closed)?;
            }
    }
    /// A timeout does not imply a command already sent to Java was cancelled.
    pub async fn command(&self, command: impl Into<String>) -> Result<CommandResult, BridgeError> {
        let command = command.into();
        if command.contains(['\r', '\n', '\0']) {
            return Err(BridgeError::InvalidInput);
        }
        let value = self
            .request(
                "command_result",
                json!({"type":"command", "command": command}),
            )
            .await?;
        serde_json::from_value(value).map_err(|_| BridgeError::Protocol)
    }
    /// Cursor and returned ranges are UTF-16 code units, as used by Brigadier.
    pub async fn complete(
        &self,
        buffer: impl Into<String>,
        cursor: usize,
    ) -> Result<CompletionResult, BridgeError> {
        let buffer = buffer.into();
        let boundaries = utf16_boundaries(&buffer);
        if buffer.starts_with('/') || !boundaries.get(cursor).copied().unwrap_or(false) {
            return Err(BridgeError::InvalidInput);
        }
        let value = self
            .request(
                "complete_result",
                json!({"type":"complete", "buffer": &buffer,"cursor":cursor}),
            )
            .await?;
        let result: CompletionResult =
            serde_json::from_value(value).map_err(|_| BridgeError::Protocol)?;
        if !result.success {
            return Err(BridgeError::RemoteRejected);
        }
        if result.suggestions.iter().any(|suggestion| {
            suggestion.start > suggestion.end
                || !boundaries.get(suggestion.start).copied().unwrap_or(false)
                || !boundaries.get(suggestion.end).copied().unwrap_or(false)
        }) {
            return Err(BridgeError::Protocol);
        }
        Ok(result)
    }
    async fn request(&self, kind: &'static str, mut value: Value) -> Result<Value, BridgeError> {
        let (tx, rx) = oneshot::channel();
        let id;
        {
            let mut state = self.state.lock().unwrap();
            if *self.status.borrow() == Status::Closed {
                return Err(BridgeError::Closed);
            }
            let sender = state.sender.clone().ok_or(BridgeError::Disconnected)?;
            if state.pending.len() >= self.config.max_pending {
                return Err(BridgeError::Busy);
            }
            id = state.next_id;
            state.next_id = state.next_id.checked_add(1).ok_or(BridgeError::Closed)?;
            value["id"] = json!(id);
            if serde_json::to_vec(&value)
                .map_err(|_| BridgeError::Protocol)?
                .len()
                + 1
                > self.config.max_frame_bytes
            {
                return Err(BridgeError::FrameTooLarge);
            }
            state.pending.insert(id, Pending { kind, tx });
            if let Err(e) = sender.try_send(value) {
                state.pending.remove(&id);
                return Err(match e {
                    mpsc::error::TrySendError::Full(_) => BridgeError::Busy,
                    _ => BridgeError::Disconnected,
                });
            }
        }
        let _guard = PendingGuard { runtime: self, id };
        timeout(self.config.request_timeout, rx)
            .await
            .map_err(|_| BridgeError::Timeout)?
            .map_err(|_| BridgeError::Disconnected)?
    }
    pub fn latest_telemetry(&self) -> Option<TelemetrySnapshot> {
        let state = self.state.lock().unwrap();
        state.telemetry.clone().map(|mut t| {
            t.stale = state.sender.is_none()
                || t.received_at.elapsed() > self.config.telemetry_stale_after;
            t
        })
    }
    pub async fn close(&self) {
        self.shutdown.send_replace(true);
        // The only receiver belongs to serve(); wait until no connection can ingest.
        self.shutdown.closed().await;
        self.status.send_replace(Status::Closed);
        self.disconnect();
        self.unlink();
    }
    fn disconnect(&self) {
        let mut state = self.state.lock().unwrap();
        state.sender = None;
        for (_, pending) in state.pending.drain() {
            let _ = pending.tx.send(Err(BridgeError::Disconnected));
        }
        if *self.status.borrow() != Status::Closed {
            self.status.send_replace(Status::Waiting);
        }
    }
    fn unlink(&self) {
        if let Ok(meta) = std::fs::symlink_metadata(&self.session.socket_path) {
            if (meta.dev(), meta.ino()) == self.socket_inode {
                let _ = std::fs::remove_file(&self.session.socket_path);
            }
        }
    }
}
impl Drop for BridgeRuntime {
    fn drop(&mut self) {
        self.shutdown.send_replace(true);
        self.unlink();
    }
}
struct PendingGuard<'a> {
    runtime: &'a BridgeRuntime,
    id: u64,
}
impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.runtime.state.lock().unwrap().pending.remove(&self.id);
    }
}

async fn frame<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    bytes: &mut Vec<u8>,
    max: usize,
) -> Result<Value, BridgeError> {
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Err(BridgeError::Disconnected);
        }
        let count = available
            .iter()
            .position(|b| *b == b'\n')
            .map_or(available.len(), |i| i + 1);
        if bytes.len() + count > max {
            return Err(BridgeError::FrameTooLarge);
        }
        let done = available[count - 1] == b'\n';
        bytes.extend_from_slice(&available[..count]);
        reader.consume(count);
        if done {
            let result = serde_json::from_slice(bytes).map_err(|_| BridgeError::Protocol);
            bytes.clear();
            return result;
        }
    }
}
async fn send<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    value: Value,
    config: &BridgeConfig,
) -> Result<(), BridgeError> {
    let mut bytes = serde_json::to_vec(&value).map_err(|_| BridgeError::Protocol)?;
    bytes.push(b'\n');
    if bytes.len() > config.max_frame_bytes {
        return Err(BridgeError::FrameTooLarge);
    }
    timeout(config.write_timeout, writer.write_all(&bytes))
        .await
        .map_err(|_| BridgeError::Timeout)??;
    Ok(())
}
#[derive(Deserialize)]
struct Hello {
    #[serde(rename = "type")]
    kind: String,
    protocol: u32,
    run_id: String,
    mc_version: String,
    loader: String,
    loader_version: String,
    bridge_version: String,
    capabilities: Vec<String>,
}
// Actor state never owns a runtime handle, so dropping the last external Arc
// cancels even a connected session and removes the socket.
struct ConnectionContext {
    config: BridgeConfig,
    session: BridgeSession,
    state: Arc<Mutex<State>>,
    status: watch::Sender<Status>,
}
/// Checks local session consistency, not peer authentication.
fn validate_hello(value: Value, runtime: &ConnectionContext) -> Result<(), BridgeError> {
    let hello: Hello = serde_json::from_value(value).map_err(|_| BridgeError::Protocol)?;
    if hello.run_id != runtime.config.identity.run_id {
        return Err(BridgeError::IdentityMismatch);
    }
    let loader_version_ok = !hello.loader_version.is_empty()
        && (runtime.config.identity.loader_version == "*"
            || hello.loader_version == runtime.config.identity.loader_version);
    if hello.kind != "hello"
        || hello.protocol != 1
        || hello.mc_version != runtime.config.identity.mc_version
        || hello.loader != runtime.config.identity.loader
        || !loader_version_ok
        || hello.bridge_version != runtime.config.identity.bridge_version
    {
        return Err(BridgeError::Protocol);
    }
    if ["command", "complete", "telemetry"].iter().any(|required| {
        !hello
            .capabilities
            .iter()
            .any(|capability| capability == required)
    }) {
        return Err(BridgeError::Protocol);
    }
    Ok(())
}
async fn serve(
    runtime: Weak<BridgeRuntime>,
    listener: UnixListener,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        let accepted = tokio::select! { biased; _ = shutdown.changed() => break, accepted = listener.accept() => accepted };
        let Ok((stream, _)) = accepted else { break };
        let Some(handle) = runtime.upgrade() else {
            break;
        };
        let context = ConnectionContext {
            config: handle.config.clone(),
            session: handle.session.clone(),
            state: handle.state.clone(),
            status: handle.status.clone(),
        };
        drop(handle);
        let active = connection(&context, stream);
        tokio::pin!(active);
        tokio::select! {
            biased;
            _ = shutdown.changed() => {
                // The child may exit with complete final frames still in the socket or
                // BufReader. Drain this same connection to EOF, bounded for stuck peers.
                let _ = timeout(Duration::from_millis(500), active).await;
            },
            _ = &mut active => {},
        }
        if let Some(handle) = runtime.upgrade() {
            handle.disconnect();
        }
        if *shutdown.borrow() {
            break;
        }
    }
}
async fn connection(runtime: &ConnectionContext, stream: UnixStream) -> Result<(), BridgeError> {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut bytes = Vec::new();
    let hello = timeout(
        runtime.config.handshake_timeout,
        frame(&mut reader, &mut bytes, runtime.config.max_frame_bytes),
    )
    .await
    .map_err(|_| BridgeError::Timeout)??;
    let capabilities = hello.get("capabilities").and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).take(64).map(str::to_owned).collect::<Vec<_>>()).unwrap_or_default();
    validate_hello(hello, runtime)?;
    let interval = runtime.state.lock().unwrap().messages.as_ref().map_or(250, |w| w.config.batch_interval_ms);
    send(&mut write, json!({"type":"hello_ack","protocol":1,"run_id":runtime.session.run_id,"telemetry_interval_ms":runtime.config.telemetry_interval.as_millis() as u64,
        "messages_interval_ms":interval,"messages_max_batch":crate::messages::MAX_BATCH}), &runtime.config).await?;
    let (tx, mut rx) = mpsc::channel(runtime.config.queue_capacity);
    {
        let mut state = runtime.state.lock().unwrap();
        if *runtime.status.borrow() == Status::Closed {
            return Err(BridgeError::Closed);
        }
        state.generation += 1;
        state.sender = Some(tx);
        state.capabilities = capabilities;
        // A reconnect must not make telemetry from an earlier connection look fresh.
        state.telemetry = None;
        runtime.status.send_replace(Status::Ready);
    }
    let mut frame_deadline = tokio::time::Instant::now() + runtime.config.frame_timeout;
    loop {
        tokio::select! {
            outgoing = rx.recv() => { let Some(value) = outgoing else { return Err(BridgeError::Disconnected) }; send(&mut write, value, &runtime.config).await?; }
            incoming = tokio::time::timeout_at(frame_deadline, frame(&mut reader, &mut bytes, runtime.config.max_frame_bytes)) => {
                let value = incoming.map_err(|_| BridgeError::Timeout)??;
                frame_deadline = tokio::time::Instant::now() + runtime.config.frame_timeout;
                let kind = value.get("type").and_then(Value::as_str).ok_or(BridgeError::Protocol)?;
                let mut state = runtime.state.lock().unwrap();
                if kind == "telemetry" {
                    let now = Instant::now();
                    // Java may keep sending a cached snapshot while the tick thread is
                    // hung. Marker equality, not wall-clock age/order, identifies repeats:
                    // a backward clock adjustment still produces a distinct fresh sample.
                    let received_at = state.telemetry.as_ref().filter(|previous| {
                        match (previous.data.get("timestamp"), value.get("timestamp")) {
                            (Some(old), Some(new)) => old == new,
                            // Compatibility for timestamp-less mock/legacy snapshots:
                            // identical payloads must not masquerade as fresh samples.
                            (None, None) => previous.data == value,
                            _ => false,
                        }
                    }).map_or(now, |previous| previous.received_at);
                    state.telemetry = Some(TelemetrySnapshot { data: value, received_at, transport_received_at: now, stale: false });
                }
                else if kind == "event" {
                    let event=value.get("event").and_then(Value::as_str).unwrap_or("");
                    let negotiated = if value["source"] == "server" {
                        event == "chat" && server_chat_capable(&state.capabilities)
                    } else {
                        state.capabilities.iter().any(|c| c == &format!("event_{event}"))
                    };
                    match negotiated.then(||crate::messages::from_event(value)).transpose() {
                        Ok(Some(message))=>{if let Some(capture)=state.messages.as_ref() {capture.ingest(message);}},
                        _=>state.rejected_events=state.rejected_events.saturating_add(1),
                    }
                }
                else if kind == "command_result" || kind == "complete_result" || kind == "suggestions" {
                    let id = value.get("id").and_then(Value::as_u64).ok_or(BridgeError::Protocol)?;
                    if let Some(pending) = state.pending.remove(&id) { let result = if kind == pending.kind || (pending.kind == "complete_result" && kind == "suggestions") { Ok(value) } else { Err(BridgeError::Protocol) }; let _ = pending.tx.send(result); }
                    // Unknown IDs are late/cancelled replies, never replies to a newer request.
                } else {
                    // Additive protocol-1 frame types must not disrupt command/telemetry IPC.
                    state.rejected_events=state.rejected_events.saturating_add(1);
                }
            }
        }
    }
}

pub const BRIDGE_CONFIG_NAMESPACE: &str = "bridge";
impl BridgeConfig {
    pub fn schema() -> Vec<crate::config::ConfigFieldDef> {
        use crate::config::{ConfigFieldDef, ConfigFieldType, ConfigValue};
        let defaults = Self::default();
        let mut fields: Vec<ConfigFieldDef> = [
            ("handshake_timeout_ms", defaults.handshake_timeout.as_millis() as i64, 1, 300000),
            ("request_timeout_ms", defaults.request_timeout.as_millis() as i64, 1, 300000),
            ("write_timeout_ms", defaults.write_timeout.as_millis() as i64, 1, 300000),
            ("telemetry_stale_after_ms", defaults.telemetry_stale_after.as_millis() as i64, 1, 3600000),
            ("frame_timeout_ms", defaults.frame_timeout.as_millis() as i64, 1, 3600000),
            ("telemetry_interval_ms", defaults.telemetry_interval.as_millis() as i64, 50, 300000),
            (
                "max_frame_bytes",
                defaults.max_frame_bytes as i64,
                1,
                MAX_FRAME_BYTES as i64,
            ),
            ("queue_capacity", defaults.queue_capacity as i64, 1, 4096),
            ("max_pending", defaults.max_pending as i64, 1, 4096),
        ]
        .into_iter()
        .map(|(key, default, min, max)| ConfigFieldDef {
            key: key.into(),
            label: key.into(),
            description: "Applied to new bridge runs; time values are milliseconds.".into(),
            field_type: ConfigFieldType::Integer {
                min: Some(min),
                max: Some(max),
            },
            default_value: ConfigValue::Integer(default),
            requires_restart: false,
            group: "Bridge IPC".into(),
        })
        .collect();
        fields.push(ConfigFieldDef {
            key: "runtime_root".into(),
            label: "Runtime socket root".into(),
            description:
                "Private manager-owned directory for per-run Unix sockets; applied to new runs. \
                 Overridable with the MCS_BRIDGE_RUNTIME_ROOT environment variable (must be an \
                 absolute path); a persisted value here wins over the environment."
                    .into(),
            field_type: ConfigFieldType::Path,
            default_value: ConfigValue::String(DEFAULT_BRIDGE_RUNTIME_ROOT.into()),
            requires_restart: false,
            group: "Bridge IPC".into(),
        });
        fields
    }
    pub async fn register_schema(
        store: &dyn crate::config::ConfigStore,
    ) -> Result<(), crate::config::ConfigError> {
        store
            .register_schema(BRIDGE_CONFIG_NAMESPACE, Self::schema())
            .await
    }
    /// Call register_schema first. Invalid/unregistered settings fail closed.
    pub async fn from_store(
        store: &dyn crate::config::ConfigStore,
        identity: BridgeIdentity,
    ) -> Result<Self, crate::config::ConfigError> {
        use crate::config::ConfigError;
        let mut values = HashMap::new();
        let mut runtime_root = PathBuf::new();
        for field in Self::schema() {
            let value = store.get(BRIDGE_CONFIG_NAMESPACE, &field.key).await?;
            crate::config::validate_field_value(&field, &value)?;
            if field.key == "runtime_root" {
                let path = value
                    .as_str()
                    .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
                    .ok_or_else(|| ConfigError::ValidationError {
                        key: field.key.clone(),
                        reason: "expected nonempty runtime directory path".into(),
                    })?;
                // The store returns the schema default when the admin has not
                // persisted an override, so an equal value means "no override"
                // and resolution falls through to the environment/default.
                let store_override = (path != DEFAULT_BRIDGE_RUNTIME_ROOT).then_some(path);
                runtime_root =
                    resolve_runtime_root(store_override, runtime_root_env_value().as_deref())?;
                continue;
            }
            let number = value.as_u64().ok_or_else(|| ConfigError::ValidationError {
                key: field.key.clone(),
                reason: "expected positive integer".into(),
            })?;
            values.insert(field.key, number);
        }
        let duration = |key: &str| Duration::from_millis(values[key]);
        Ok(Self {
            identity,
            runtime_root,
            handshake_timeout: duration("handshake_timeout_ms"),
            frame_timeout: duration("frame_timeout_ms"),
            request_timeout: duration("request_timeout_ms"),
            write_timeout: duration("write_timeout_ms"),
            telemetry_stale_after: duration("telemetry_stale_after_ms"),
            telemetry_interval: duration("telemetry_interval_ms"),
            max_frame_bytes: values["max_frame_bytes"] as usize,
            queue_capacity: values["queue_capacity"] as usize,
            max_pending: values["max_pending"] as usize,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
    type Peer = (BufReader<OwnedReadHalf>, OwnedWriteHalf);

    /// Serializes tests that mutate or assert the process-global runtime-root
    /// environment variable.
    static RUNTIME_ROOT_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn lock_runtime_root_env() -> std::sync::MutexGuard<'static, ()> {
        RUNTIME_ROOT_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Sets `MCS_BRIDGE_RUNTIME_ROOT` for a test and restores the prior value on
    /// drop, so a failing assertion cannot leak the override into other tests.
    struct RuntimeRootEnv(Option<std::ffi::OsString>);
    impl RuntimeRootEnv {
        fn set(value: &str) -> Self {
            let previous = std::env::var_os(BRIDGE_RUNTIME_ROOT_ENV);
            std::env::set_var(BRIDGE_RUNTIME_ROOT_ENV, value);
            Self(previous)
        }
    }
    impl Drop for RuntimeRootEnv {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => std::env::set_var(BRIDGE_RUNTIME_ROOT_ENV, value),
                None => std::env::remove_var(BRIDGE_RUNTIME_ROOT_ENV),
            }
        }
    }

    fn test_identity() -> BridgeIdentity {
        BridgeIdentity {
            run_id: "r".into(),
            loader: "neoforge".into(),
            loader_version: "v".into(),
            mc_version: "1.20.4".into(),
            bridge_version: "0.1.0".into(),
        }
    }
    async fn setup() -> (tempfile::TempDir, Arc<BridgeRuntime>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let config = BridgeConfig {
            identity: BridgeIdentity {
                run_id: "run-7".into(),
                loader: "neoforge".into(),
                loader_version: "20.4.237".into(),
                mc_version: "1.20.4".into(),
                bridge_version: "0.1.0".into(),
            },
            request_timeout: Duration::from_millis(150),
            telemetry_stale_after: Duration::from_millis(20),
            handshake_timeout: Duration::from_millis(50),
            ..BridgeConfig::default()
        };
        let runtime = BridgeRuntime::bind(dir.path().join("bridge.sock"), config)
            .await
            .unwrap();
        (dir, runtime)
    }
    fn hello(runtime: &BridgeRuntime) -> Value {
        json!({"type":"hello","protocol":1,"run_id":runtime.config.identity.run_id,"mc_version":runtime.config.identity.mc_version,"loader":"neoforge","loader_version":runtime.config.identity.loader_version,"bridge_version":runtime.config.identity.bridge_version,"capabilities":["command","complete","telemetry"]})
    }
    async fn read(peer: &mut Peer) -> Value {
        timeout(
            Duration::from_secs(2),
            frame(&mut peer.0, &mut Vec::new(), MAX_FRAME_BYTES),
        )
        .await
        .unwrap()
        .unwrap()
    }
    async fn connect(runtime: &BridgeRuntime) -> Peer {
        let stream = UnixStream::connect(&runtime.session.socket_path)
            .await
            .unwrap();
        let (r, w) = stream.into_split();
        let mut peer = (BufReader::new(r), w);
        send(&mut peer.1, hello(runtime), &runtime.config)
            .await
            .unwrap();
        assert_eq!(read(&mut peer).await["type"], "hello_ack");
        runtime.wait_ready().await.unwrap();
        peer
    }
    async fn eventually(mut predicate: impl FnMut() -> bool) {
        timeout(Duration::from_secs(2), async {
            while !predicate() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn messages_event_frames_are_batched_and_additive_frames_preserve_commands() {
        let (dir,runtime)=setup().await;
        let capture=crate::messages::MessageCapture::new(crate::messages::MessageWriter::create(dir.path(),"1000").unwrap());
        runtime.attach_messages(capture.clone());
        let stream=UnixStream::connect(&runtime.session.socket_path).await.unwrap();
        let (r,w)=stream.into_split(); let mut peer=(BufReader::new(r),w);
        let mut greeting=hello(&runtime);
        greeting["capabilities"]=json!(["command","complete","telemetry","event_chat"]);
        send(&mut peer.1,greeting,&runtime.config).await.unwrap();
        assert_eq!(read(&mut peer).await["type"],"hello_ack");
        runtime.wait_ready().await.unwrap();
        assert_eq!(runtime.message_status()["supported"],true);
        let event=json!({"type":"event","event":"chat","timestamp":123,"player":{"uuid":"uuid","name":"Alex"},"message":"中".repeat(4096)});
        send(&mut peer.1,event,&runtime.config).await.unwrap();
        for value in [json!({"type":"event","event":"chat","source":"server","message":"unnegotiated","timestamp":1}),json!({"type":"event","event":"player_death"}),json!({"type":"event","event":"chat"}),json!({"type":"future_additive","data":"ignored"})] {
            send(&mut peer.1,value,&runtime.config).await.unwrap();
        }
        send(&mut peer.1,json!({"type":"telemetry","timestamp":1,"players":2}),&runtime.config).await.unwrap();
        eventually(||runtime.latest_telemetry().is_some()).await;
        assert_eq!(runtime.message_status()["rejected_events"],4);
        let command=tokio::spawn({let runtime=runtime.clone();async move{runtime.command("list").await}});
        let request=read(&mut peer).await;
        send(&mut peer.1,json!({"type":"command_result","id":request["id"],"success":true,"output":["ok"]}),&runtime.config).await.unwrap();
        assert!(command.await.unwrap().unwrap().success);
        eventually(||!capture.snapshot(0,100).is_empty()).await;
        let batches=capture.snapshot(0,100);
        assert_eq!(batches.len(),1);
        assert_eq!(batches[0].batch.messages[0].text.len(),12288);
        // No yield between putting the last frame on the wire, peer exit and
        // shutdown: on this current-thread runtime it is still unread at close.
        let last = json!({"type":"event","event":"chat","timestamp":124,"player":{"uuid":"uuid","name":"Alex"},"message":"final frame"});
        let bytes = format!("{last}\n");
        assert_eq!(peer.1.try_write(bytes.as_bytes()).unwrap(), bytes.len());
        drop(peer);
        runtime.close().await;
        capture.finish().await;
        let disk = crate::messages::read_run(dir.path(),"1000",0,100).unwrap();
        assert_eq!(disk.len(), 2);
        assert_eq!(disk[1].batch.messages[0].text, "final frame");
    }
    #[tokio::test]
    async fn hello_identity_and_malformed_frames() {
        let (_dir, runtime) = setup().await;
        for field in ["run_id", "mc_version", "loader_version", "bridge_version"] {
            let mut value = hello(&runtime);
            value[field] = json!("incorrect");
            let stream = UnixStream::connect(&runtime.session.socket_path)
                .await
                .unwrap();
            let (r, mut w) = stream.into_split();
            send(&mut w, value, &runtime.config).await.unwrap();
            assert!(
                frame(&mut BufReader::new(r), &mut Vec::new(), MAX_FRAME_BYTES)
                    .await
                    .is_err()
            );
        }
        let mut stream = UnixStream::connect(&runtime.session.socket_path)
            .await
            .unwrap();
        stream.write_all(b"not-json\n").await.unwrap();
        assert!(frame(
            &mut BufReader::new(stream),
            &mut Vec::new(),
            MAX_FRAME_BYTES
        )
        .await
        .is_err());
        let _peer = connect(&runtime).await;
        runtime.close().await;
    }
    #[tokio::test]
    async fn correlated_requests_utf16_and_late_response() {
        let (_dir, runtime) = setup().await;
        let mut peer = connect(&runtime).await;
        let rt = runtime.clone();
        let old = tokio::spawn(async move { rt.command("say old").await });
        let first = read(&mut peer).await;
        assert!(matches!(old.await.unwrap(), Err(BridgeError::Timeout)));
        let rt = runtime.clone();
        let new = tokio::spawn(async move { rt.command("say new").await });
        let second = read(&mut peer).await;
        assert_ne!(first["id"], second["id"]);
        send(
            &mut peer.1,
            json!({"id": first["id"],"type":"command_result","success":true,"output":["old"]}),
            &runtime.config,
        )
        .await
        .unwrap();
        send(
            &mut peer.1,
            json!({"id": second["id"],"type":"command_result","success":true,"output":["new"]}),
            &runtime.config,
        )
        .await
        .unwrap();
        assert_eq!(new.await.unwrap().unwrap().output, ["new"]);
        let rt = runtime.clone();
        let complete = tokio::spawn(async move { rt.complete("say 😀", 6).await });
        let request = read(&mut peer).await;
        assert_eq!(request["cursor"], 6);
        send(&mut peer.1, json!({"id": request["id"],"type":"suggestions","success":true,"suggestions":[{"text":"hello","start":4,"end":6,"tooltip":null}]}), &runtime.config).await.unwrap();
        assert_eq!(complete.await.unwrap().unwrap().suggestions[0].end, 6);
        assert!(matches!(
            runtime.complete("/help", 5).await,
            Err(BridgeError::InvalidInput)
        ));
        runtime.close().await;
    }
    #[tokio::test]
    async fn disconnect_fails_pending_and_telemetry_goes_stale() {
        let (_dir, runtime) = setup().await;
        let mut peer = connect(&runtime).await;
        send(
            &mut peer.1,
            json!({"type":"telemetry","players":3}),
            &runtime.config,
        )
        .await
        .unwrap();
        eventually(|| runtime.latest_telemetry().is_some()).await;
        assert!(!runtime.latest_telemetry().unwrap().stale);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(runtime.latest_telemetry().unwrap().stale);
        let rt = runtime.clone();
        let command = tokio::spawn(async move { rt.command("list").await });
        read(&mut peer).await;
        drop(peer);
        assert!(matches!(
            command.await.unwrap(),
            Err(BridgeError::Disconnected)
        ));
        assert!(runtime.latest_telemetry().unwrap().stale);
        let _peer = connect(&runtime).await;
        assert!(runtime.latest_telemetry().is_none());
        runtime.close().await;
        assert!(!runtime.session.socket_path.exists());
        assert!(matches!(
            runtime.wait_ready().await,
            Err(BridgeError::Closed)
        ));
    }
    #[tokio::test]
    async fn framing_and_handshake_timeout() {
        let mut input = BufReader::new(&b"123456789\n"[..]);
        assert!(matches!(
            frame(&mut input, &mut Vec::new(), 8).await,
            Err(BridgeError::FrameTooLarge)
        ));
        let (_dir, runtime) = setup().await;
        let stream = UnixStream::connect(&runtime.session.socket_path)
            .await
            .unwrap();
        assert!(matches!(
            timeout(
                Duration::from_secs(1),
                frame(
                    &mut BufReader::new(stream),
                    &mut Vec::new(),
                    MAX_FRAME_BYTES
                )
            )
            .await
            .unwrap(),
            Err(BridgeError::Disconnected)
        ));
        let waiter_runtime = runtime.clone();
        let waiter = tokio::spawn(async move { waiter_runtime.wait_ready().await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!waiter.is_finished(), "startup waiting must not expire");
        let _peer = connect(&runtime).await;
        waiter.await.unwrap().unwrap();
        runtime.close().await;
    }
    #[tokio::test]
    async fn cancelled_frame_read_preserves_partial_bytes() {
        let (_dir, runtime) = setup().await;
        let mut peer = connect(&runtime).await;
        peer.1.write_all(b"{\"type\":\"tele").await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        let rt = runtime.clone();
        let command = tokio::spawn(async move { rt.command("list").await });
        let request = read(&mut peer).await;
        peer.1.write_all(b"metry\",\"players\":2}\n").await.unwrap();
        send(
            &mut peer.1,
            json!({"id": request["id"], "type":"command_result","success":true,"output":[]}),
            &runtime.config,
        )
        .await
        .unwrap();
        assert!(command.await.unwrap().unwrap().success);
        assert_eq!(runtime.latest_telemetry().unwrap().data["players"], 2);
        runtime.close().await;
    }
    #[tokio::test]
    async fn schema_defaults_match_runtime_defaults() {
        let _env_guard = lock_runtime_root_env();
        let store = crate::config::InMemoryConfigStore::new();
        BridgeConfig::register_schema(&store).await.unwrap();
        let defaults = BridgeConfig::default();
        let configured = BridgeConfig::from_store(&store, defaults.identity.clone()).await.unwrap();
        assert_eq!(configured.runtime_root, defaults.runtime_root);
        assert_eq!(configured.handshake_timeout, defaults.handshake_timeout);
        assert_eq!(configured.frame_timeout, defaults.frame_timeout);
        assert_eq!(configured.request_timeout, defaults.request_timeout);
        assert_eq!(configured.write_timeout, defaults.write_timeout);
        assert_eq!(configured.telemetry_stale_after, defaults.telemetry_stale_after);
        assert_eq!(configured.telemetry_interval, defaults.telemetry_interval);
        assert_eq!(configured.max_frame_bytes, defaults.max_frame_bytes);
        assert_eq!(configured.queue_capacity, defaults.queue_capacity);
        assert_eq!(configured.max_pending, defaults.max_pending);
    }
    #[tokio::test]
    async fn config_store_roundtrip_and_validation() {
        use crate::config::{ConfigStore, ConfigValue, InMemoryConfigStore};
        let _env_guard = lock_runtime_root_env();
        let store = InMemoryConfigStore::new();
        BridgeConfig::register_schema(&store).await.unwrap();
        store
            .set("bridge", "queue_capacity", ConfigValue::Integer(7))
            .await
            .unwrap();
        let config = BridgeConfig::from_store(
            &store,
            BridgeIdentity {
                run_id: "r".into(),
                loader: "neoforge".into(),
                loader_version: "v".into(),
                mc_version: "1.20.4".into(),
                bridge_version: "0.1.0".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(config.queue_capacity, 7);
        assert!(store
            .set(
                "bridge",
                "max_frame_bytes",
                ConfigValue::Integer(MAX_FRAME_BYTES as i64 + 1)
            )
            .await
            .is_err());
    }

    #[test]
    fn runtime_root_resolution_order_is_store_then_env_then_default() {
        // A persisted config-store override wins over the environment variable.
        assert_eq!(
            resolve_runtime_root(Some("/data/store-runtime"), Some("/data/env-runtime")).unwrap(),
            PathBuf::from("/data/store-runtime")
        );
        // The environment variable overrides the built-in default.
        assert_eq!(
            resolve_runtime_root(None, Some("/data/env-runtime")).unwrap(),
            PathBuf::from("/data/env-runtime")
        );
        // A blank environment value is ignored, not treated as a path.
        assert_eq!(
            resolve_runtime_root(None, Some("   ")).unwrap(),
            PathBuf::from(DEFAULT_BRIDGE_RUNTIME_ROOT)
        );
        // No env and no store value fall back to the container-correct default.
        assert_eq!(
            resolve_runtime_root(None, None).unwrap(),
            PathBuf::from(DEFAULT_BRIDGE_RUNTIME_ROOT)
        );
    }

    #[test]
    fn relative_runtime_root_env_is_rejected() {
        let error = resolve_runtime_root(None, Some("bridge-runtime")).unwrap_err();
        assert!(matches!(
            error,
            crate::config::ConfigError::ValidationError { ref key, .. } if key == "runtime_root"
        ));
        let message = error.to_string();
        assert!(message.contains(BRIDGE_RUNTIME_ROOT_ENV));
        assert!(message.contains("absolute"));
    }

    #[test]
    fn schema_reports_env_independent_runtime_root_default() {
        let field = BridgeConfig::schema()
            .into_iter()
            .find(|field| field.key == "runtime_root")
            .unwrap();
        assert_eq!(
            field.default_value,
            crate::config::ConfigValue::String(DEFAULT_BRIDGE_RUNTIME_ROOT.into())
        );
    }

    #[tokio::test]
    async fn from_store_resolves_runtime_root_from_env_and_rejects_relative() {
        use crate::config::{ConfigStore, ConfigValue, InMemoryConfigStore};
        let _env_guard = lock_runtime_root_env();
        let store = InMemoryConfigStore::new();
        BridgeConfig::register_schema(&store).await.unwrap();

        // The environment variable overrides the built-in default.
        let env = RuntimeRootEnv::set("/data/from-env");
        let config = BridgeConfig::from_store(&store, test_identity()).await.unwrap();
        assert_eq!(config.runtime_root, PathBuf::from("/data/from-env"));

        // A persisted config-store value still wins over the environment variable.
        store
            .set(
                "bridge",
                "runtime_root",
                ConfigValue::String("/data/from-store".into()),
            )
            .await
            .unwrap();
        let config = BridgeConfig::from_store(&store, test_identity()).await.unwrap();
        assert_eq!(config.runtime_root, PathBuf::from("/data/from-store"));
        drop(env);
        store.reset("bridge", "runtime_root").await.unwrap();

        // A relative environment value is rejected with a validation error.
        let env = RuntimeRootEnv::set("relative/bridge-runtime");
        assert!(matches!(
            BridgeConfig::from_store(&store, test_identity()).await,
            Err(crate::config::ConfigError::ValidationError { .. })
        ));
        drop(env);

        // With no env and no store value the container-correct default applies.
        let config = BridgeConfig::from_store(&store, test_identity()).await.unwrap();
        assert_eq!(config.runtime_root, PathBuf::from(DEFAULT_BRIDGE_RUNTIME_ROOT));
    }

    #[tokio::test]
    async fn bounded_pending_cancel_and_last_handle_drop() {
        let (dir, initial) = setup().await;
        let config = BridgeConfig {
            max_pending: 1,
            queue_capacity: 1,
            ..initial.config.clone()
        };
        initial.close().await;
        let runtime = BridgeRuntime::bind(dir.path().join("bridge.sock"), config)
            .await
            .unwrap();
        let mut peer = connect(&runtime).await;
        let rt = runtime.clone();
        let task = tokio::spawn(async move { rt.command("first").await });
        read(&mut peer).await;
        assert!(matches!(
            runtime.command("second").await,
            Err(BridgeError::Busy)
        ));
        task.abort();
        let _ = task.await;
        assert!(runtime.state.lock().unwrap().pending.is_empty());
        let weak = Arc::downgrade(&runtime);
        let socket = runtime.session.socket_path.clone();
        drop(runtime);
        assert!(weak.upgrade().is_none());
        assert!(!socket.exists());
        assert!(matches!(
            timeout(
                Duration::from_secs(1),
                frame(&mut peer.0, &mut Vec::new(), MAX_FRAME_BYTES)
            )
            .await
            .unwrap(),
            Err(BridgeError::Disconnected)
        ));
    }

    #[tokio::test]
    async fn close_never_unlinks_a_replacement_socket() {
        let (_dir, runtime) = setup().await;
        let path = runtime.session.socket_path.clone();
        std::fs::remove_file(&path).unwrap();
        let _replacement = UnixListener::bind(&path).unwrap();
        runtime.close().await;
        assert!(path.exists());
    }

    #[tokio::test]
    async fn command_controls_and_split_surrogate_cursor_are_rejected_before_send() {
        let (_dir, runtime) = setup().await;
        for command in ["say a\rb", "say a\nb", "say a\0b"] {
            assert!(matches!(
                runtime.command(command).await,
                Err(BridgeError::InvalidInput)
            ));
        }
        for cursor in [1, 4, usize::MAX] {
            assert!(matches!(
                runtime.complete("😀x", cursor).await,
                Err(BridgeError::InvalidInput)
            ));
        }
        // Invalid requests never allocate a correlation ID or occupy the queue.
        assert_eq!(runtime.state.lock().unwrap().next_id, 1);
        runtime.close().await;
    }

    #[tokio::test]
    async fn returned_completion_ranges_are_checked_against_original_buffer() {
        let (_dir, runtime) = setup().await;
        let mut peer = connect(&runtime).await;
        // UTF-16 boundaries in "a😀z": 0, 1, 3, 4. Offset 2 splits a surrogate pair.
        for (start, end) in [(3, 1), (0, 5), (2, 3), (1, 2), (usize::MAX, usize::MAX)] {
            let rt = runtime.clone();
            let request_task = tokio::spawn(async move { rt.complete("a😀z", 4).await });
            let request = read(&mut peer).await;
            send(&mut peer.1, json!({"id":request["id"], "type":"complete_result", "success":true,"suggestions":[{"text":"x", "start":start, "end":end, "tooltip":null}]}), &runtime.config).await.unwrap();
            assert!(matches!(
                request_task.await.unwrap(),
                Err(BridgeError::Protocol)
            ));
        }
        let rt = runtime.clone();
        let request_task = tokio::spawn(async move { rt.complete("a😀z", 3).await });
        let request = read(&mut peer).await;
        send(&mut peer.1, json!({"id":request["id"], "type":"complete_result", "success":true,"suggestions":[{"text":"x", "start":1, "end":3, "tooltip":null}]}), &runtime.config).await.unwrap();
        assert_eq!(request_task.await.unwrap().unwrap().suggestions[0].start, 1);
        runtime.close().await;
    }

    #[tokio::test]
    async fn selected_artifact_version_and_required_capabilities_are_enforced() {
        let (dir, initial) = setup().await;
        let mut config = initial.config.clone();
        config.identity.bridge_version = "0.1.1".into();
        initial.close().await;
        let runtime = BridgeRuntime::bind(dir.path().join("upgraded.sock"), config)
            .await
            .unwrap();
        for required in ["command", "complete", "telemetry"] {
            let stream = UnixStream::connect(&runtime.session.socket_path)
                .await
                .unwrap();
            let (r, mut w) = stream.into_split();
            let mut value = hello(&runtime);
            value["capabilities"] = json!(["command", "complete", "telemetry"]
                .into_iter()
                .filter(|cap| *cap != required)
                .collect::<Vec<_>>());
            send(&mut w, value, &runtime.config).await.unwrap();
            assert!(
                frame(&mut BufReader::new(r), &mut Vec::new(), MAX_FRAME_BYTES)
                    .await
                    .is_err()
            );
            assert_ne!(*runtime.status.borrow(), Status::Ready);
        }
        let stream = UnixStream::connect(&runtime.session.socket_path)
            .await
            .unwrap();
        let (r, mut w) = stream.into_split();
        let mut old = hello(&runtime);
        old["bridge_version"] = json!("0.1.0");
        send(&mut w, old, &runtime.config).await.unwrap();
        assert!(
            frame(&mut BufReader::new(r), &mut Vec::new(), MAX_FRAME_BYTES)
                .await
                .is_err()
        );
        let _peer = connect(&runtime).await;
        runtime.close().await;
    }

    #[tokio::test]
    async fn empty_expected_identity_versions_fail_before_binding() {
        let dir = tempfile::tempdir().unwrap();
        for missing in ["mc_version", "bridge_version"] {
            let mut config = BridgeConfig::default();
            config.identity = BridgeIdentity {
                run_id: "r".into(),
                loader: "neoforge".into(),
                loader_version: "20.4.237".into(),
                mc_version: "1.20.4".into(),
                bridge_version: "0.1.1".into(),
            };
            if missing == "mc_version" {
                config.identity.mc_version.clear();
            } else {
                config.identity.bridge_version.clear();
            }
            let socket = dir.path().join("invalid.sock");
            assert!(matches!(
                BridgeRuntime::bind(&socket, config).await,
                Err(BridgeError::InvalidInput)
            ));
            assert!(!socket.exists());
        }
    }

    #[tokio::test]
    async fn completion_requires_success_and_rejects_errors_without_echo() {
        let (_dir, runtime) = setup().await;
        let mut peer = connect(&runtime).await;
        for success in [Some(false), None] {
            let rt = runtime.clone();
            let task = tokio::spawn(async move { rt.complete("he", 2).await });
            let request = read(&mut peer).await;
            let mut reply = json!({"id":request["id"], "type":"complete_result", "error":"sensitive remote details", "suggestions":[]});
            if let Some(success) = success {
                reply["success"] = json!(success);
            }
            send(&mut peer.1, reply, &runtime.config).await.unwrap();
            let error = task.await.unwrap().unwrap_err();
            if success == Some(false) {
                assert!(matches!(error, BridgeError::RemoteRejected));
            } else {
                assert!(matches!(error, BridgeError::Protocol));
            }
            assert!(!format!("{error:?} {error}").contains("sensitive"));
        }
        runtime.close().await;
    }

    #[tokio::test]
    async fn command_and_completion_preserve_truncation_and_numeric_result() {
        let (_dir, runtime) = setup().await;
        let mut peer = connect(&runtime).await;
        let rt = runtime.clone();
        let task = tokio::spawn(async move { rt.command("list").await });
        let request = read(&mut peer).await;
        send(&mut peer.1, json!({"id":request["id"], "type":"command_result", "success":true, "output":["partial"], "output_truncated":true, "result":42}), &runtime.config).await.unwrap();
        let result = task.await.unwrap().unwrap();
        assert!(result.output_truncated);
        assert_eq!(result.result, Some(42));
        let rt = runtime.clone();
        let task = tokio::spawn(async move { rt.complete("he", 2).await });
        let request = read(&mut peer).await;
        send(&mut peer.1, json!({"id":request["id"], "type":"complete_result", "success":true, "suggestions":[], "truncated":true}), &runtime.config).await.unwrap();
        assert!(task.await.unwrap().unwrap().truncated);
        let command: CommandResult =
            serde_json::from_value(json!({"success":true,"output":[]})).unwrap();
        assert!(!command.output_truncated);
        assert!(command.result.is_none());
        let completion: CompletionResult =
            serde_json::from_value(json!({"success":true,"suggestions":[]})).unwrap();
        assert!(!completion.truncated);
        runtime.close().await;
    }

    #[tokio::test]
    async fn repeated_cached_telemetry_does_not_refresh_sample_freshness() {
        let (_dir, runtime) = setup().await;
        let mut peer = connect(&runtime).await;
        send(
            &mut peer.1,
            json!({"type":"telemetry", "timestamp":1000, "players":1}),
            &runtime.config,
        )
        .await
        .unwrap();
        eventually(|| runtime.latest_telemetry().is_some()).await;
        let first = runtime.latest_telemetry().unwrap();
        for players in 2..=7 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            send(
                &mut peer.1,
                json!({"type":"telemetry", "timestamp":1000, "players":players}),
                &runtime.config,
            )
            .await
            .unwrap();
            eventually(|| runtime.latest_telemetry().unwrap().data["players"] == players).await;
        }
        let repeated = runtime.latest_telemetry().unwrap();
        assert_eq!(repeated.received_at, first.received_at);
        assert!(repeated.transport_received_at > first.transport_received_at);
        assert!(
            repeated.stale,
            "cached samples must become stale despite a live IPC connection"
        );
        assert_eq!(repeated.data["players"], 7, "keep the full latest payload");
        assert_eq!(*runtime.status.borrow(), Status::Ready);
        // A new marker is fresh even if the Java wall clock moved backwards.
        send(
            &mut peer.1,
            json!({"type":"telemetry", "timestamp":500, "players":8}),
            &runtime.config,
        )
        .await
        .unwrap();
        eventually(|| runtime.latest_telemetry().unwrap().data["timestamp"] == 500).await;
        let changed = runtime.latest_telemetry().unwrap();
        assert!(changed.received_at > first.received_at);
        assert!(!changed.stale);
        runtime.close().await;
    }

    #[tokio::test]
    async fn local_session_environment_and_private_socket_permissions() {
        let (dir, runtime) = setup().await;
        let environment = runtime.session().env_vars();
        assert_eq!(environment.len(), 2);
        assert_eq!(environment[0].0, "MCS_BRIDGE_SOCKET");
        assert_eq!(
            environment[0].1,
            runtime.session.socket_path.as_os_str()
        );
        assert_eq!(environment[1].0, "MCS_BRIDGE_RUN_ID");
        assert_eq!(environment[1].1, "run-7");
        assert_eq!(
            std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&runtime.session.socket_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let _peer = connect(&runtime).await;
        runtime.close().await;
    }
}

/// Boolean lookup avoids quadratic validation when a frame contains many suggestions.
fn utf16_boundaries(buffer: &str) -> Vec<bool> {
    let mut boundaries = vec![false; buffer.encode_utf16().count() + 1];
    boundaries[0] = true;
    let mut offset = 0;
    for ch in buffer.chars() {
        offset += ch.len_utf16();
        boundaries[offset] = true;
    }
    boundaries
}
