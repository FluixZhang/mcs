//! Per-instance `server.properties` configuration management.
//!
//! Four routes are mounted behind [`crate::auth::protected_router`], so they
//! share the platform's session auth plus the exact `Origin` + `X-MCS-Request: 1`
//! policy for writes and 404 for an unknown instance:
//!
//! * `GET  /api/instances/:id/properties`      — parsed, schema-driven view.
//! * `PUT  /api/instances/:id/properties`      — validate + atomic in-place edit.
//! * `GET  /api/instances/:id/properties/raw`  — the raw file for a text editor.
//! * `PUT  /api/instances/:id/properties/raw`  — write raw text (schema bypass).
//!
//! The file is read and written through the instance's existing [`InstanceVfs`]
//! (`read_text`/`write_text`); `write_text` is already atomic (temp file +
//! rename). This module never reimplements file IO and never touches another
//! instance's directory.
//!
//! # Preservation
//! Structured edits are byte-preserving: only the values named in `updates` are
//! changed, every other key, comment, blank line and the ordering are kept
//! verbatim. A key that is absent is appended at the end. Reading uses the last
//! occurrence of a duplicated key (Java `Properties` semantics); writing updates
//! every occurrence so the file stays self-consistent.
//!
//! # Values and escaping
//! The structured API deals only in *logical* values, the same form as
//! `entries[].value` and `entries[].options[].value`. Java `.properties` files
//! escape `:`, `=`, backslashes, control characters and a leading space inside a
//! value; that escaping is strictly a file-format concern. On read every value
//! is unescaped (`minecraft\:normal` → `minecraft:normal`), so the frontend can
//! match it against `options[].value`; on write every value is re-escaped
//! (`minecraft:normal` → `minecraft\:normal`). Keys and the file itself are left
//! untouched, and the raw endpoints still return the file byte-for-byte.
//!
//! # Version support
//! The structured editor is offered only for Minecraft >= 1.7.10
//! (`widget_support.supported`). Older or unparseable versions still return
//! `200` with `supported: false` and a Chinese reason so the UI can fall back to
//! raw editing. A per-entry `supported: false` means the key does not exist in
//! that release; the entry stays in the list so the UI can explain it.
//!
//! # Secrets
//! A `sensitive` entry (e.g. `rcon.password`, `management-server-secret`,
//! `management-server-tls-keystore-password`) is never echoed: its `value` is
//! `null` and `has_value` reports whether a non-empty value is set.

use crate::application::{AppError, Application, StoredInstance};
use crate::auth::{self, Authenticator};
use crate::instance::{InstanceVfs, InstanceState, VfsError};
use crate::properties_schema::{
    default_for, description_for, enum_options_for, find_spec, key_removed, key_removed_in,
    key_supported, parse_version, validate_enum_value, PropertyGroup, PropertySpec, PropertyType,
    SCHEMA,
};
use axum::{
    extract::{rejection::JsonRejection, DefaultBodyLimit, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path as FsPath,
    sync::Arc,
    time::UNIX_EPOCH,
};

/// The single file this module owns inside an instance directory.
const PROPERTIES_FILE: &str = "server.properties";
/// Structured edits and raw writes are capped at 1 MiB. `server.properties` is a
/// small text file; anything larger is a mistake or abuse.
const MAX_PROPERTIES_BYTES: usize = 1024 * 1024;
/// Raw reads (the text editor) may see the VFS default of 5 MiB.
const MAX_RAW_READ_BYTES: u64 = 5 * 1024 * 1024;
/// The JSON body limit is larger than [`MAX_PROPERTIES_BYTES`] so an oversize
/// `content` reaches the handler and is rejected with a structured `400` rather
/// than axum's bare `413`.
const JSON_BODY_LIMIT: usize = 4 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

struct PropertiesState {
    app: Arc<Application>,
}

/// Protected properties routes. The parent router mounts this.
pub fn router(
    app: Arc<Application>,
    authenticator: Arc<dyn Authenticator>,
    origin: String,
) -> Router {
    routes(Arc::new(PropertiesState { app }), authenticator, origin)
}

fn routes(
    state: Arc<PropertiesState>,
    authenticator: Arc<dyn Authenticator>,
    origin: String,
) -> Router {
    let routes = Router::new()
        .route(
            "/api/instances/:id/properties",
            get(get_properties).put(put_properties),
        )
        .route(
            "/api/instances/:id/properties/raw",
            get(get_raw).put(put_raw),
        )
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
        .with_state(state);
    auth::protected_router(routes, authenticator, origin)
}

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

/// One rejected key of a structured update, surfaced to the UI per row.
#[derive(Debug, Serialize)]
struct InvalidEntry {
    key: String,
    reason: String,
}

/// Transport error for this module. `AppError` carries instance lookup /
/// lifecycle conflicts; `Invalid` carries `400`s (optionally with per-key rows).
#[derive(Debug)]
enum ApiError {
    App(AppError),
    Invalid {
        message: String,
        errors: Vec<InvalidEntry>,
    },
}

impl ApiError {
    fn invalid(message: impl Into<String>) -> Self {
        ApiError::Invalid {
            message: message.into(),
            errors: Vec::new(),
        }
    }

    fn invalid_entries(errors: Vec<InvalidEntry>) -> Self {
        ApiError::Invalid {
            message: "部分配置项校验失败".into(),
            errors,
        }
    }

    fn unavailable() -> Self {
        ApiError::App(AppError::Unavailable)
    }
}

impl From<AppError> for ApiError {
    fn from(error: AppError) -> Self {
        ApiError::App(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, body) = match self {
            ApiError::App(AppError::NotFound) => (
                StatusCode::NOT_FOUND,
                json!({"error": "not_found", "message": "实例不存在"}),
            ),
            ApiError::App(AppError::Conflict(message)) => (
                StatusCode::CONFLICT,
                json!({"error": "state_conflict", "message": message}),
            ),
            ApiError::App(AppError::Unavailable) => (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": "application_unavailable", "message": "应用存储或进程监管暂不可用"}),
            ),
            ApiError::App(AppError::Preflight(_)) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"error": "preflight_failed", "message": "实例预检未通过"}),
            ),
            ApiError::App(AppError::Invalid(message)) => (
                StatusCode::BAD_REQUEST,
                json!({"error": "invalid_request", "message": message, "errors": []}),
            ),
            ApiError::Invalid { message, errors } => (
                StatusCode::BAD_REQUEST,
                json!({"error": "invalid_request", "message": message, "errors": errors}),
            ),
        };
        (status, Json(body)).into_response()
    }
}

// ---------------------------------------------------------------------------
// Response shapes (mirror the frontend contract exactly)
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
struct WidgetSupport {
    supported: bool,
    reason: Option<String>,
}

#[derive(Debug, Serialize)]
struct FileView {
    exists: bool,
    size: u64,
    modified_ms: u64,
}

#[derive(Debug, Serialize)]
struct Bounds {
    min: i64,
    max: i64,
}

#[derive(Debug, Serialize)]
struct OptionView {
    value: &'static str,
    label: &'static str,
}

#[derive(Debug, Serialize)]
struct PropertyEntry {
    key: &'static str,
    label: &'static str,
    description: &'static str,
    group: PropertyGroup,
    #[serde(rename = "type")]
    ty: PropertyType,
    /// Raw file value, or `null` when absent. Always `null` for `sensitive`.
    value: Option<String>,
    default: &'static str,
    present: bool,
    important: bool,
    sensitive: bool,
    /// Whether a (non-empty) value is configured. Meaningful for `sensitive`
    /// entries whose plaintext is withheld; `false` for the rest.
    has_value: bool,
    supported: bool,
    read_only: bool,
    unsupported_reason: Option<String>,
    requires_restart: bool,
    /// Present only for `int` entries; `null` otherwise.
    bounds: Option<Bounds>,
    /// Present only for `enum` entries; `null` otherwise.
    options: Option<Vec<OptionView>>,
}

#[derive(Debug, Serialize)]
struct PropertiesView {
    instance_id: String,
    mc_version: String,
    widget_support: WidgetSupport,
    file: FileView,
    entries: Vec<PropertyEntry>,
    unknown_keys: Vec<String>,
}

#[derive(Debug, Serialize)]
struct RawView {
    content: String,
    size: u64,
    modified_ms: u64,
    line_count: usize,
}

#[derive(Debug, Serialize)]
struct RawPutView {
    content: String,
    size: u64,
    modified_ms: u64,
    line_count: usize,
    /// Explicit marker that raw editing bypasses the schema.
    validated: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateRequest {
    updates: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawUpdateRequest {
    content: String,
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

async fn get_properties(
    State(state): State<Arc<PropertiesState>>,
    Path(id): Path<String>,
) -> Result<Json<PropertiesView>, ApiError> {
    let instance = state.app.get(&id).await?;
    Ok(Json(build_view(&instance).await?))
}

async fn put_properties(
    State(state): State<Arc<PropertiesState>>,
    Path(id): Path<String>,
    payload: Result<Json<UpdateRequest>, JsonRejection>,
) -> Result<Json<PropertiesView>, ApiError> {
    let Json(request) = payload.map_err(|error| ApiError::invalid(error.body_text()))?;
    // Keep the executor and its terminal write alive if the HTTP caller leaves.
    tokio::spawn(async move {
        let instance = state.app.get(&id).await?;
        let operation = crate::short_operation::ShortOperation::begin(&state.app, &id, "properties_update").await?;
        let mut committed = false;
        let mut fields: Vec<String> = Vec::new();
        let result = async {
            ensure_editable(&instance)?;
            if request.updates.is_empty() {
                return Ok(Json(build_view(&instance).await?));
            }
            let mc_version = instance.metadata.mc_version.clone();
            let version = parse_version(&mc_version);
            let normalized = validate_updates(&request.updates, version, &mc_version)?;
            fields = normalized.iter().map(|(key, _)| key.clone()).collect();
            let snapshot = read_properties(&instance.metadata.instance_dir, MAX_PROPERTIES_BYTES as u64).await?;
            let parsed = ParsedFile::parse(&snapshot.content);
            let updated = apply_updates(&parsed, &normalized);
            crate::properties_validation::world_is_default(&updated).map_err(ApiError::invalid)?;
            let effective = crate::properties_validation::parse(&updated).map_err(ApiError::invalid)?;
            for (key, value) in &normalized {
                if effective.get(key) != Some(value) {
                    return Err(ApiError::invalid(format!("配置项 {key} 包含无法安全重写的转义键或续行，请使用原始文本编辑")));
                }
            }
            write_properties(&instance.metadata.instance_dir, &updated).await?;
            committed = true;
            Ok(Json(build_view(&instance).await?))
        }.await;
        let outcome = properties_outcome(&result, committed).summary(json!({
            "mode": "form", "fields": fields, "field_count": fields.len(),
        }));
        operation.finish(&state.app, outcome).await;
        result
    }).await.map_err(|_| ApiError::unavailable())?
}

async fn get_raw(
    State(state): State<Arc<PropertiesState>>,
    Path(id): Path<String>,
) -> Result<Json<RawView>, ApiError> {
    let instance = state.app.get(&id).await?;
    let snapshot = read_properties(&instance.metadata.instance_dir, MAX_RAW_READ_BYTES).await?;
    Ok(Json(RawView {
        line_count: line_count(&snapshot.content),
        content: snapshot.content,
        size: snapshot.size,
        modified_ms: snapshot.modified_ms,
    }))
}

async fn put_raw(
    State(state): State<Arc<PropertiesState>>,
    Path(id): Path<String>,
    payload: Result<Json<RawUpdateRequest>, JsonRejection>,
) -> Result<Json<RawPutView>, ApiError> {
    // Json rejects non-UTF-8 before admission; no request contents enter history.
    let Json(request) = payload.map_err(|error| ApiError::invalid(error.body_text()))?;
    tokio::spawn(async move {
        let instance = state.app.get(&id).await?;
        let operation = crate::short_operation::ShortOperation::begin(&state.app, &id, "properties_raw").await?;
        let mut committed = false;
        let result = async {
            ensure_editable(&instance)?;
            validate_raw_content(&request.content)?;
            write_properties(&instance.metadata.instance_dir, &request.content).await?;
            committed = true;
            let snapshot = read_properties(&instance.metadata.instance_dir, MAX_RAW_READ_BYTES).await?;
            Ok(Json(RawPutView {
                line_count: line_count(&snapshot.content),
                content: snapshot.content,
                size: snapshot.size,
                modified_ms: snapshot.modified_ms,
                validated: false,
            }))
        }.await;
        let outcome = properties_outcome(&result, committed).summary(json!({
            "mode": "raw", "fields": ["server.properties"], "field_count": 1, "bytes": request.content.len(),
        }));
        operation.finish(&state.app, outcome).await;
        result
    }).await.map_err(|_| ApiError::unavailable())?
}

fn properties_outcome<T>(result: &Result<T, ApiError>, committed: bool) -> crate::short_operation::Outcome {
    use crate::short_operation::Outcome;
    match result {
        Ok(_) => Outcome::succeeded(json!({"changed": committed})),
        Err(_) if committed => Outcome::succeeded(json!({"changed": true, "requires_reload": true})).warning("response_read_failed"),
        Err(ApiError::App(error)) => Outcome::app_error(error),
        Err(ApiError::Invalid { .. }) => Outcome::http_error(400),
    }
}

// ---------------------------------------------------------------------------
// File IO (through the existing VFS)
// ---------------------------------------------------------------------------

struct FileSnapshot {
    content: String,
    exists: bool,
    size: u64,
    modified_ms: u64,
}

impl FileSnapshot {
    fn missing() -> Self {
        Self {
            content: String::new(),
            exists: false,
            size: 0,
            modified_ms: 0,
        }
    }
}

/// Read `server.properties` through the instance VFS. A missing directory or
/// file is a normal "no file yet" state, not an error.
async fn read_properties(dir: &FsPath, limit: u64) -> Result<FileSnapshot, ApiError> {
    let vfs = match InstanceVfs::new(dir) {
        Ok(vfs) => vfs,
        Err(_) => return Ok(FileSnapshot::missing()),
    };
    match vfs.read_text(PROPERTIES_FILE, Some(limit)).await {
        Ok(content) => {
            let path = vfs
                .resolve_path(PROPERTIES_FILE)
                .map_err(|_| ApiError::unavailable())?;
            let (size, modified_ms) = stat(&path).unwrap_or((content.len() as u64, 0));
            Ok(FileSnapshot {
                content,
                exists: true,
                size,
                modified_ms,
            })
        }
        Err(VfsError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            Ok(FileSnapshot::missing())
        }
        Err(VfsError::FileTooLarge { size, limit }) => Err(ApiError::invalid(format!(
            "server.properties 过大（{size} 字节，超过上限 {limit} 字节），请使用原始文本编辑"
        ))),
        Err(_) => Err(ApiError::unavailable()),
    }
}

async fn write_properties(dir: &FsPath, content: &str) -> Result<(), ApiError> {
    let vfs = InstanceVfs::new(dir).map_err(|_| ApiError::unavailable())?;
    vfs.write_text(PROPERTIES_FILE, content)
        .await
        .map_err(|_| ApiError::unavailable())
}

fn stat(path: &FsPath) -> Option<(u64, u64)> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    Some((metadata.len(), modified_ms))
}

// ---------------------------------------------------------------------------
// View building
// ---------------------------------------------------------------------------

async fn build_view(instance: &StoredInstance) -> Result<PropertiesView, ApiError> {
    let mc_version = instance.metadata.mc_version.clone();
    let version = parse_version(&mc_version);
    let (supported, reason) = widget_support(version, &mc_version);
    let snapshot = read_properties(&instance.metadata.instance_dir, MAX_PROPERTIES_BYTES as u64).await?;
    let parsed = ParsedFile::parse(&snapshot.content);
    let entries = SCHEMA
        .iter()
        .map(|spec| build_entry(spec, &parsed, version, &mc_version))
        .collect();
    Ok(PropertiesView {
        instance_id: instance.metadata.id.clone(),
        mc_version,
        widget_support: WidgetSupport { supported, reason },
        file: FileView {
            exists: snapshot.exists,
            size: snapshot.size,
            modified_ms: snapshot.modified_ms,
        },
        entries,
        unknown_keys: collect_unknown_keys(&parsed),
    })
}

/// `widget_support.supported` is true only for a parseable version >= 1.7.10.
fn widget_support(version: Option<(u32, u32, u32)>, raw: &str) -> (bool, Option<String>) {
    match version {
        Some(version) if version >= crate::properties_schema::BASELINE_VERSION => (true, None),
        Some(_) => (
            false,
            Some(format!(
                "当前实例的 Minecraft 版本为 {}，低于可视化配置所需的最低版本 1.7.10",
                display_version(raw)
            )),
        ),
        None => (
            false,
            Some(format!(
                "无法识别该实例的 Minecraft 版本（{}），请使用原始文本编辑",
                display_version(raw)
            )),
        ),
    }
}

fn build_entry(
    spec: &PropertySpec,
    parsed: &ParsedFile,
    version: Option<(u32, u32, u32)>,
    mc_version: &str,
) -> PropertyEntry {
    let raw = parsed.values.get(spec.key);
    let present = raw.is_some();
    let (supported, unsupported_reason) = match version {
        None => (
            false,
            Some("无法识别该实例的 Minecraft 版本，无法判断此配置项是否受支持".to_string()),
        ),
        Some(version) if key_supported(spec, version) => (true, None),
        Some(version) if key_removed(spec, version) => (
            false,
            Some(format!(
                "该配置项自 Minecraft {} 起已被移除（当前版本 {}）",
                key_removed_in(spec).unwrap_or("未知"),
                display_version(mc_version)
            )),
        ),
        Some(_) => (
            false,
            Some(format!(
                "该配置项自 Minecraft {} 起才可用（当前版本 {}）",
                spec.since,
                display_version(mc_version)
            )),
        ),
    };
    let has_value = spec.sensitive && present && raw.map(|value| !value.is_empty()).unwrap_or(false);
    let value = if spec.sensitive { None } else { raw.cloned() };
    let bounds = (spec.ty == PropertyType::Int).then(|| Bounds {
        min: spec.min.unwrap_or(i64::MIN),
        max: spec.max.unwrap_or(i64::MAX),
    });
    // Version-aware description / default / enum options (see
    // `properties_schema`: `gamemode`, `difficulty` and `level-type` changed
    // their accepted value format between releases).
    let description = match version {
        Some(version) => description_for(spec, version),
        None => spec.description,
    };
    let default = match version {
        Some(version) => default_for(spec, version),
        None => spec.default,
    };
    let options = (spec.ty == PropertyType::Enum).then(|| {
        let options = match version {
            Some(version) => enum_options_for(spec, version),
            None => spec.options,
        };
        options
            .iter()
            .map(|option| OptionView {
                value: option.value,
                label: option.label,
            })
            .collect()
    });
    PropertyEntry {
        key: spec.key,
        label: spec.label,
        description,
        group: spec.group,
        ty: spec.ty,
        value,
        default,
        present,
        important: spec.important,
        sensitive: spec.sensitive,
        has_value,
        supported,
        read_only: spec.key == "level-name",
        unsupported_reason,
        requires_restart: spec.requires_restart,
        bounds,
        options,
    }
}

/// Keys present in the file that the schema does not document, in first-seen
/// order. They stay editable only through the raw endpoint.
fn collect_unknown_keys(parsed: &ParsedFile) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut unknown = Vec::new();
    for line in &parsed.lines {
        if let Some(key) = &line.key {
            if find_spec(key).is_none() && seen.insert(key.clone()) {
                unknown.push(key.clone());
            }
        }
    }
    unknown
}

fn display_version(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "未知".to_string()
    } else {
        trimmed.to_string()
    }
}

// ---------------------------------------------------------------------------
// Lifecycle guard
// ---------------------------------------------------------------------------

/// Writes are refused only for states that are *transitioning* the instance:
/// `Starting` and `Stopping`. `Stopped`, `Running` and a genuinely dead
/// `Crashed` instance are all editable — the server reads `server.properties`
/// only at startup, so a change made while `Running` takes effect on the next
/// restart. Every schema key already reports `requires_restart: true`, so the
/// UI can tell the user the change waits for a restart.
///
/// An instance left `Crashed` by an interrupted supervisor
/// (`recovery_required`) is refused too: the platform never adopts or kills a
/// stored PID, so an unknown JVM may still be reading the instance directory
/// until the operator confirms it stopped. That refinement is checked first and
/// applies regardless of the recorded state.
fn ensure_editable(instance: &StoredInstance) -> Result<(), ApiError> {
    if instance.recovery_required {
        return Err(ApiError::App(AppError::Conflict(
            "实例崩溃后进程归属未知，无法确认旧进程是否仍在运行。请先执行恢复操作（确认实例已停止）后再修改配置。"
                .into(),
        )));
    }
    match instance.metadata.state {
        InstanceState::Stopped | InstanceState::Running | InstanceState::Crashed => Ok(()),
        InstanceState::Starting => Err(ApiError::App(AppError::Conflict(
            "实例正在启动中，暂时无法修改配置，请稍后重试。".into(),
        ))),
        InstanceState::Stopping => Err(ApiError::App(AppError::Conflict(
            "实例正在停止中，暂时无法修改配置，请稍后重试。".into(),
        ))),
    }
}

// ---------------------------------------------------------------------------
// Value escaping (file format only)
// ---------------------------------------------------------------------------

/// Unescape one Java `.properties` *value* into its logical form. Mirrors
/// `java.util.Properties.load`:
///
/// * `\t` → tab, `\n` → newline, `\r` → carriage return, `\f` → form feed;
/// * `\uXXXX` → the code point (exactly up to four hex digits);
/// * `\\` → `\`, `\:` → `:`, `\=` → `=`, `\ ` → space, and any other
///   backslash followed by a character drops the backslash (e.g. `\#` → `#`);
/// * a dangling trailing backslash is kept literally.
///
/// The leading whitespace after the separator is already removed by the caller
/// (`ParsedFile::parse`), matching the Java rule that a leading space must be
/// written `\ ` to be part of the value.
fn unescape_property_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            None => out.push('\\'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('f') => out.push('\u{000C}'),
            Some('u') => {
                let mut hex = String::new();
                while hex.len() < 4 {
                    match chars.peek() {
                        Some(candidate) if candidate.is_ascii_hexdigit() => {
                            hex.push(*candidate);
                            chars.next();
                        }
                        _ => break,
                    }
                }
                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    Some(decoded) => out.push(decoded),
                    // Malformed `\u`: keep the sequence verbatim rather than
                    // silently dropping the user's bytes.
                    None => {
                        out.push('\\');
                        out.push('u');
                        out.push_str(&hex);
                    }
                }
            }
            Some(other) => out.push(other),
        }
    }
    out
}

/// Escape a logical value for storage in a `.properties` *value* position. The
/// API's contract is logical values, exactly like `options[].value`; escaping is
/// strictly a file-format concern and matches `java.util.Properties.store` for
/// the characters this platform writes:
///
/// * `\` → `\\`, `:` → `\:`, tab/newline/CR/form-feed → `\t`/`\n`/`\r`/`\f`;
/// * a *leading* space → `\ ` (an interior space stays literal, as Java does for
///   values);
/// * every other character (including `=`, which is only a separator when it is
///   the first unescaped one) is written verbatim.
fn escape_property_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for (index, ch) in value.chars().enumerate() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ':' => out.push_str("\\:"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{000C}' => out.push_str("\\f"),
            ' ' if index == 0 => out.push_str("\\ "),
            _ => out.push(ch),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Parsing / writing
// ---------------------------------------------------------------------------

/// One physical line of the file, with its exact bytes split into `raw` (no line
/// terminator) and `newline`. `key`/`prefix` are `Some` only for an active
/// `key=value` line; `prefix` is everything up to and including the first `=`
/// so a rewrite preserves spacing around the separator.
#[derive(Debug, Clone)]
struct ParsedLine {
    raw: String,
    newline: String,
    key: Option<String>,
    prefix: Option<String>,
}

/// A parsed `server.properties`: the ordered lines plus the effective value of
/// each key (last occurrence wins, matching Java `Properties`).
#[derive(Debug, Default)]
struct ParsedFile {
    lines: Vec<ParsedLine>,
    values: HashMap<String, String>,
}

impl ParsedFile {
    fn parse(content: &str) -> Self {
        let mut lines = Vec::new();
        let mut values = HashMap::new();
        for chunk in content.split_inclusive('\n') {
            let (body, newline) = match chunk.strip_suffix('\n') {
                Some(without_lf) => match without_lf.strip_suffix('\r') {
                    Some(without_crlf) => (without_crlf, "\r\n"),
                    None => (without_lf, "\n"),
                },
                None => (chunk, ""),
            };
            let trimmed = body.trim();
            let (key, prefix) = if trimmed.is_empty() || trimmed.starts_with('#') {
                (None, None)
            } else if let Some(eq) = body.find('=') {
                let candidate = body[..eq].trim();
                if candidate.is_empty() {
                    (None, None)
                } else {
                    let key = candidate.to_string();
                    let after = &body[eq + 1..];
                    // Preserve the exact whitespace between '=' and the value so a
                    // rewrite does not reformat the line.
                    let leading_ws = after.len() - after.trim_start().len();
                    // `values` holds the LOGICAL value; the escape sequences are a
                    // file-format detail resolved here, once, on read.
                    let value = unescape_property_value(after.trim());
                    values.insert(key.clone(), value);
                    (Some(key), Some(body[..eq + 1 + leading_ws].to_string()))
                }
            } else {
                (None, None)
            };
            lines.push(ParsedLine {
                raw: body.to_string(),
                newline: newline.to_string(),
                key,
                prefix,
            });
        }
        // Display effective Java values even for escaped keys, alternate separators and continuations.
        if let Ok(effective) = crate::properties_validation::parse(content) { values = effective.into_iter().collect(); }
        Self { lines, values }
    }
}

/// Rewrite the file applying `updates` in place. Every occurrence of an updated
/// key gets the new value; every other byte is preserved. Absent keys are
/// appended at the end, separated by a newline.
fn apply_updates(parsed: &ParsedFile, updates: &[(String, String)]) -> String {
    let mut out = String::new();
    let mut applied: HashSet<&str> = HashSet::new();
    for line in &parsed.lines {
        if let (Some(key), Some(prefix)) = (&line.key, &line.prefix) {
            if let Some((_, value)) = updates.iter().find(|(candidate, _)| candidate == key) {
                out.push_str(prefix);
                out.push_str(&escape_property_value(value));
                out.push_str(&line.newline);
                applied.insert(key.as_str());
                continue;
            }
        }
        out.push_str(&line.raw);
        out.push_str(&line.newline);
    }
    for (key, value) in updates {
        if !applied.contains(key.as_str()) {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(key);
            out.push('=');
            out.push_str(&escape_property_value(value));
            out.push('\n');
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Validate every requested key. On success returns the `(key, normalized
/// value)` pairs to write; on failure returns every offending key at once.
fn validate_updates(
    updates: &BTreeMap<String, String>,
    version: Option<(u32, u32, u32)>,
    mc_version: &str,
) -> Result<Vec<(String, String)>, ApiError> {
    let mut errors = Vec::new();
    let mut normalized = Vec::new();
    for (key, raw_value) in updates {
        if key == "level-name" {
            errors.push(InvalidEntry { key: key.clone(), reason: "level-name 固定为 world，不允许通过配置控件修改".into() });
            continue;
        }
        let Some(spec) = find_spec(key) else {
            errors.push(InvalidEntry {
                key: key.clone(),
                reason: format!("未知的配置项：{key}（平台未收录，请使用原始文本编辑）"),
            });
            continue;
        };
        let Some(version) = version else {
            errors.push(InvalidEntry {
                key: key.clone(),
                reason: "无法识别该实例的 Minecraft 版本，无法校验此配置项".into(),
            });
            continue;
        };
        if !key_supported(spec, version) {
            let reason = if key_removed(spec, version) {
                format!(
                    "该配置项自 Minecraft {} 起已被移除（当前版本 {}）",
                    key_removed_in(spec).unwrap_or("未知"),
                    display_version(mc_version)
                )
            } else {
                format!(
                    "该配置项自 Minecraft {} 起才可用（当前版本 {}）",
                    spec.since,
                    display_version(mc_version)
                )
            };
            errors.push(InvalidEntry {
                key: key.clone(),
                reason,
            });
            continue;
        }
        // The API contract is logical values, so validate the value as-is
        // first. Only if that fails do we tolerate an already-escaped input
        // (the raw file form, e.g. `minecraft\:normal`) by unescaping it and
        // retrying, so a client that echoes the file back is not rejected. This
        // order matters: unconditionally unescaping would corrupt a legitimate
        // logical backslash (a value read from `a\\b` is the logical `a\b`).
        match validate_value(spec, version, raw_value) {
            Ok(value) => normalized.push((key.clone(), value)),
            Err(reason) => {
                let unescaped = unescape_property_value(raw_value);
                if unescaped != *raw_value {
                    if let Ok(value) = validate_value(spec, version, &unescaped) {
                        normalized.push((key.clone(), value));
                        continue;
                    }
                }
                errors.push(InvalidEntry {
                    key: key.clone(),
                    reason,
                });
            }
        }
    }
    if errors.is_empty() {
        Ok(normalized)
    } else {
        Err(ApiError::invalid_entries(errors))
    }
}

fn validate_value(
    spec: &PropertySpec,
    version: (u32, u32, u32),
    raw: &str,
) -> Result<String, String> {
    if raw.contains('\n') || raw.contains('\r') || raw.contains('\0') {
        return Err("值不能包含换行符或 NUL 字节".into());
    }
    match spec.ty {
        PropertyType::Bool => match raw.trim().to_ascii_lowercase().as_str() {
            "true" => Ok("true".into()),
            "false" => Ok("false".into()),
            _ => Err("必须是 true 或 false".into()),
        },
        PropertyType::Int => {
            let trimmed = raw.trim();
            let number: i64 = trimmed
                .parse()
                .map_err(|_| "必须是整数".to_string())?;
            if let Some(min) = spec.min {
                if number < min {
                    return Err(format!("不能小于 {min}"));
                }
            }
            if let Some(max) = spec.max {
                if number > max {
                    return Err(format!("不能大于 {max}"));
                }
            }
            Ok(trimmed.to_string())
        }
        // Enum validation is version-aware: the accepted token set changed
        // between releases (`gamemode`/`difficulty`/`level-type`).
        PropertyType::Enum => validate_enum_value(spec, version, raw),
        PropertyType::String => Ok(raw.trim().to_string()),
    }
}

/// Validate a raw file before writing it. Rejects empty content, oversize
/// content, NUL bytes and any non-comment/non-blank line that is not
/// `key=value`.
fn validate_raw_content(content: &str) -> Result<(), ApiError> {
    if content.is_empty() {
        return Err(ApiError::invalid("内容不能为空"));
    }
    if content.len() > MAX_PROPERTIES_BYTES {
        return Err(ApiError::invalid(format!(
            "内容过大（{} 字节，超过上限 {} 字节 / 1 MiB）",
            content.len(),
            MAX_PROPERTIES_BYTES
        )));
    }
    if content.contains('\0') {
        return Err(ApiError::invalid("内容不能包含 NUL（\\0）字节"));
    }
    if let Some((line_no, _line)) = first_invalid_line(content) {
        return Err(ApiError::invalid(format!(
            "第 {line_no} 行不是合法的 key=value 形式"
        )));
    }
    crate::properties_validation::world_is_default(content).map_err(ApiError::invalid)?;
    Ok(())
}

fn first_invalid_line(content: &str) -> Option<(usize, &str)> {
    for (index, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        match line.split_once('=') {
            Some((key, _)) if !key.trim().is_empty() => {}
            _ => return Some((index + 1, line)),
        }
    }
    None
}


fn line_count(content: &str) -> usize {
    content.lines().count()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{ApplicationConfig, ApplicationStore, ProcessInspector, SqliteStore};
    use crate::installer::types::LaunchSpec;
    use crate::instance::InstanceMetadata;

    struct NoopInspector;
    impl ProcessInspector for NoopInspector {
        fn ensure_stopped(&self, _: &std::path::Path) -> Result<(), AppError> {
            Ok(())
        }
        fn identity(&self, _: u32) -> Option<String> {
            None
        }
    }

    fn metadata(id: &str, dir: &std::path::Path, java: &std::path::Path, mc_version: &str) -> InstanceMetadata {
        InstanceMetadata {
            id: id.into(),
            name: id.into(),
            mc_version: mc_version.into(),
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

    struct Fixture {
        app: Arc<Application>,
        store: Arc<dyn ApplicationStore>,
        dir: std::path::PathBuf,
        _temp: tempfile::TempDir,
    }

    /// Build an application with a single instance `id` at `mc_version`, seeded
    /// with the given `server.properties` (or none). No Java or network needed.
    async fn fixture(id: &str, mc_version: &str, properties: Option<&str>) -> Fixture {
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

        let dir = instances_root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        if let Some(content) = properties {
            std::fs::write(dir.join(PROPERTIES_FILE), content).unwrap();
        }
        store
            .insert_instance(StoredInstance {
                metadata: metadata(id, &dir, &java, mc_version),
                last_error: None,
                recovery_required: false,
            })
            .await
            .unwrap();
        let app = Application::initialize_with_inspector(
            config,
            store.clone() as Arc<dyn ApplicationStore>,
            Arc::new(NoopInspector),
        )
        .await
        .unwrap();
        Fixture {
            app,
            store: store as Arc<dyn ApplicationStore>,
            dir,
            _temp: temp,
        }
    }

    async fn set_state(store: &Arc<dyn ApplicationStore>, id: &str, state: InstanceState) {
        let mut instance = store.get_instance(id).await.unwrap();
        instance.metadata.state = state;
        store.save_instance(instance).await.unwrap();
    }

    async fn set_recovery_required(store: &Arc<dyn ApplicationStore>, id: &str, required: bool) {
        let mut instance = store.get_instance(id).await.unwrap();
        instance.recovery_required = required;
        store.save_instance(instance).await.unwrap();
    }

    fn state(app: Arc<Application>) -> Arc<PropertiesState> {
        Arc::new(PropertiesState { app })
    }

    fn updates(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    fn read_file(dir: &std::path::Path) -> String {
        std::fs::read_to_string(dir.join(PROPERTIES_FILE)).unwrap()
    }

    // ---- pure parsing / preservation ------------------------------------

    #[test]
    fn parse_preserves_comments_order_blank_lines_and_duplicates() {
        let content = "# header\n\nserver-port=25565\n# note\nmotd=Hello\nmax-players=20\nmax-players=25\n";
        let parsed = ParsedFile::parse(content);
        assert_eq!(parsed.lines.len(), 7);
        assert_eq!(parsed.values.get("server-port").unwrap(), "25565");
        assert_eq!(parsed.values.get("motd").unwrap(), "Hello");
        // Last occurrence wins (Java Properties semantics).
        assert_eq!(parsed.values.get("max-players").unwrap(), "25");

        let out = apply_updates(&parsed, &[("max-players".into(), "30".into())]);
        assert_eq!(
            out,
            "# header\n\nserver-port=25565\n# note\nmotd=Hello\nmax-players=30\nmax-players=30\n"
        );
    }

    #[test]
    fn apply_updates_appends_absent_key_and_keeps_neighbours_byte_for_byte() {
        let content = "# Minecraft server properties\nmax-players=20\npause-when-empty-seconds=0\nmotd=Hello\n";
        let parsed = ParsedFile::parse(content);
        let out = apply_updates(&parsed, &[("max-players".into(), "30".into())]);
        // The `pause-when-empty-seconds` line and both of its neighbours are
        // byte-for-byte identical.
        assert_eq!(
            out,
            "# Minecraft server properties\nmax-players=30\npause-when-empty-seconds=0\nmotd=Hello\n"
        );

        // A key absent from the file is appended.
        let out = apply_updates(&parsed, &[("view-distance".into(), "8".into())]);
        assert!(out.ends_with("motd=Hello\nview-distance=8\n"), "{out}");

        // A file without a trailing newline still gets a clean append.
        let parsed = ParsedFile::parse("server-port=25565");
        let out = apply_updates(&parsed, &[("max-players".into(), "30".into())]);
        assert_eq!(out, "server-port=25565\nmax-players=30\n");
    }

    #[test]
    fn apply_updates_preserves_spacing_around_separator() {
        let parsed = ParsedFile::parse("server-port = 25565\n");
        let out = apply_updates(&parsed, &[("server-port".into(), "25566".into())]);
        assert_eq!(out, "server-port = 25566\n");
    }

    // ---- escaping / unescaping (file format only) ------------------------

    #[test]
    fn unescape_matches_java_properties_load() {
        assert_eq!(unescape_property_value("minecraft\\:normal"), "minecraft:normal");
        assert_eq!(unescape_property_value("bclib\\:normal"), "bclib:normal");
        assert_eq!(unescape_property_value("a\\=b"), "a=b");
        assert_eq!(unescape_property_value("a\\\\b"), "a\\b");
        assert_eq!(unescape_property_value("a\\tb"), "a\tb");
        assert_eq!(unescape_property_value("a\\nb"), "a\nb");
        assert_eq!(unescape_property_value("a\\rb"), "a\rb");
        assert_eq!(unescape_property_value("a\\fb"), "a\u{000C}b");
        assert_eq!(unescape_property_value("\\u4e2d\\u6587"), "中文");
        // A leading `\ ` is a literal space; an interior `\ ` too.
        assert_eq!(unescape_property_value("\\ leading"), " leading");
        assert_eq!(unescape_property_value("a\\ b"), "a b");
        // Unknown escapes drop the backslash (java.util.Properties semantics).
        assert_eq!(unescape_property_value("a\\#b"), "a#b");
        // No escapes: returned verbatim, including a plain integer.
        assert_eq!(unescape_property_value("0"), "0");
        assert_eq!(unescape_property_value("A Minecraft Server"), "A Minecraft Server");
    }

    #[test]
    fn escape_writes_separators_backslash_and_leading_space() {
        assert_eq!(escape_property_value("minecraft:normal"), "minecraft\\:normal");
        assert_eq!(escape_property_value("bclib:normal"), "bclib\\:normal");
        assert_eq!(escape_property_value("a\\b"), "a\\\\b");
        assert_eq!(escape_property_value(" leading"), "\\ leading");
        // Interior spaces stay literal (Java escapes only the leading one for
        // value positions); `=` and non-ASCII are written verbatim.
        assert_eq!(escape_property_value("a b"), "a b");
        assert_eq!(escape_property_value("a=b"), "a=b");
        assert_eq!(escape_property_value("中文"), "中文");
        assert_eq!(escape_property_value("0"), "0");
    }

    #[test]
    fn escape_unescape_round_trips_a_logical_value() {
        for logical in ["minecraft:normal", "bclib:normal", "a\\b:c", " leading", "plain"] {
            assert_eq!(unescape_property_value(&escape_property_value(logical)), logical, "{logical}");
        }
    }

    #[tokio::test]
    async fn read_unescapes_sequences_in_the_json_view() {
        let fixture = fixture(
            "srv",
            "1.19.2",
            Some("level-type=minecraft\\:normal\nmotd=a\\=b\nlevel-name=a\\\\b\nlevel-seed=a\\tb\n"),
        )
        .await;
        let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
            .await
            .unwrap();
        let value = |key: &str| {
            view.entries
                .iter()
                .find(|entry| entry.key == key)
                .unwrap()
                .value
                .clone()
        };
        assert_eq!(value("level-type").as_deref(), Some("minecraft:normal"));
        assert_eq!(value("motd").as_deref(), Some("a=b"));
        assert_eq!(value("level-name").as_deref(), Some("a\\b"));
        assert_eq!(value("level-seed").as_deref(), Some("a\tb"));
        // The logical value now matches the enum option the dropdown renders.
        let level_type = view.entries.iter().find(|entry| entry.key == "level-type").unwrap();
        assert!(level_type
            .options
            .as_ref()
            .unwrap()
            .iter()
            .any(|option| option.value == "minecraft:normal"));
    }

    #[tokio::test]
    async fn read_unescapes_unicode_and_leading_space_in_the_json_view() {
        let fixture = fixture("srv", "1.20.1", Some("motd=\\u4e2d\\u6587\nlevel-name=\\ leading\n")).await;
        let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
            .await
            .unwrap();
        let value = |key: &str| {
            view.entries
                .iter()
                .find(|entry| entry.key == key)
                .unwrap()
                .value
                .clone()
        };
        assert_eq!(value("motd").as_deref(), Some("中文"));
        assert_eq!(value("level-name").as_deref(), Some(" leading"));
    }

    #[tokio::test]
    async fn put_escapes_separators_and_backslash() {
        let fixture = fixture("srv", "1.19.2", Some("level-type=minecraft\\:normal\n")).await;
        let _ = put_properties(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[("level-type", "bclib:normal"), ("motd", "a\\b")]),
            })),
        )
        .await
        .unwrap();
        let file = read_file(&fixture.dir);
        // `:` is escaped; a literal backslash is doubled.
        assert!(file.contains("level-type=bclib\\:normal"), "{file}");
        assert!(file.contains("motd=a\\\\b"), "{file}");
    }

    /// A logical leading space is written as `\ ` (the String validator trims,
    /// so this is exercised through the byte-preserving rewrite directly).
    #[test]
    fn write_escapes_a_leading_space() {
        let parsed = ParsedFile::parse("level-name=old\n");
        let out = apply_updates(&parsed, &[("level-name".into(), " leading".into())]);
        assert_eq!(out, "level-name=\\ leading\n");
    }

    /// Read a logical value and PUT exactly that back: the file must be
    /// byte-for-byte identical (no double escaping, no added escapes).
    #[tokio::test]
    async fn logical_round_trip_is_byte_identical() {
        for original in [
            "# modern\nlevel-type=minecraft\\:normal\nlevel-name=world\nmotd=Hi\n",
            "level-type=bclib\\:normal\n",
            "# modded namespace\nlevel-type=bclib\\:normal\nlevel-seed=42\n",
        ] {
            let fixture = fixture("srv", "1.19.2", Some(original)).await;
            let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
                .await
                .unwrap();
            let logical = view
                .entries
                .iter()
                .find(|entry| entry.key == "level-type")
                .unwrap()
                .value
                .clone()
                .unwrap();
            let _ = put_properties(
                State(state(fixture.app.clone())),
                Path("srv".into()),
                Ok(Json(UpdateRequest {
                    updates: updates(&[("level-type", logical.as_str())]),
                })),
            )
            .await
            .unwrap();
            assert_eq!(read_file(&fixture.dir), original, "original: {original:?}");
        }
    }

    #[tokio::test]
    async fn raw_endpoints_return_the_escaped_file_verbatim() {
        let original = "level-type=minecraft\\:normal\nbclib.extra=bclib\\:normal\n";
        let fixture = fixture("srv", "1.19.2", Some(original)).await;
        let Json(raw) = get_raw(State(state(fixture.app.clone())), Path("srv".into()))
            .await
            .unwrap();
        assert_eq!(raw.content, original);
        // A structured PUT that happens to rewrite a line with the same logical
        // value leaves the raw file byte-identical.
        let _ = put_properties(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[("level-type", "minecraft:normal")]),
            })),
        )
        .await
        .unwrap();
        let Json(raw2) = get_raw(State(state(fixture.app.clone())), Path("srv".into()))
            .await
            .unwrap();
        assert_eq!(raw2.content, original);
        assert_eq!(read_file(&fixture.dir), original);
    }

    #[tokio::test]
    async fn validation_uses_logical_values() {
        // Logical and already-escaped forms both accept and normalize to the
        // canonical option; the file gets the escaped form.
        let modern = fixture("srv", "1.19.2", Some("level-type=minecraft:normal\n")).await;
        for input in ["minecraft:flat", "minecraft\\:flat"] {
            let _ = put_properties(
                State(state(modern.app.clone())),
                Path("srv".into()),
                Ok(Json(UpdateRequest {
                    updates: updates(&[("level-type", input)]),
                })),
            )
            .await
            .unwrap();
            assert_eq!(read_file(&modern.dir), "level-type=minecraft\\:flat\n");
        }

        // A value wrong for the version is still rejected with a 400 and the
        // file is untouched.
        let legacy = fixture("legacy", "1.7.10", Some("gamemode=0\n")).await;
        let error = put_properties(
            State(state(legacy.app.clone())),
            Path("legacy".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[("gamemode", "survival")]),
            })),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ApiError::Invalid { .. }));
        assert_eq!(read_file(&legacy.dir), "gamemode=0\n");
    }

    /// A 1.7.10 file with `gamemode=0` still reads as the logical `0` (no
    /// spurious unescaping of an ordinary digit).
    #[tokio::test]
    async fn legacy_gamemode_zero_still_reads_as_zero() {
        let fixture = fixture("srv", "1.7.10", Some("gamemode=0\ndifficulty=1\n")).await;
        let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
            .await
            .unwrap();
        let value = |key: &str| {
            view.entries
                .iter()
                .find(|entry| entry.key == key)
                .unwrap()
                .value
                .clone()
        };
        assert_eq!(value("gamemode").as_deref(), Some("0"));
        assert_eq!(value("difficulty").as_deref(), Some("1"));
    }

    // ---- GET ------------------------------------------------------------

    #[tokio::test]
    async fn get_returns_schema_entries_and_absent_key_is_null() {
        let fixture = fixture(
            "srv",
            "1.20.4",
            Some("# c\nmax-players=20\nonline-mode=true\nrcon.password=secret\n"),
        )
        .await;
        let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
            .await
            .unwrap();

        assert_eq!(view.instance_id, "srv");
        assert_eq!(view.mc_version, "1.20.4");
        assert!(view.widget_support.supported);
        assert!(view.file.exists);
        assert!(view.file.size > 0);

        let max_players = view.entries.iter().find(|entry| entry.key == "max-players").unwrap();
        assert_eq!(max_players.value.as_deref(), Some("20"));
        assert!(max_players.present);
        assert!(max_players.important);
        assert_eq!(max_players.bounds.as_ref().unwrap().min, 0);
        assert!(max_players.options.is_none());

        // Absent key: present=false, value=null.
        let level_seed = view.entries.iter().find(|entry| entry.key == "level-seed").unwrap();
        assert!(!level_seed.present);
        assert!(level_seed.value.is_none());

        // Sensitive key: value masked, has_value reported.
        let rcon = view.entries.iter().find(|entry| entry.key == "rcon.password").unwrap();
        assert!(rcon.sensitive);
        assert!(rcon.value.is_none());
        assert!(rcon.has_value);
        assert!(rcon.present);

        // Enum entries carry options.
        let difficulty = view.entries.iter().find(|entry| entry.key == "difficulty").unwrap();
        assert!(difficulty.options.as_ref().unwrap().iter().any(|option| option.value == "peaceful"));

        // Serialized shape matches the frontend contract.
        let value = serde_json::to_value(&max_players).unwrap();
        assert_eq!(value["type"], "int");
        assert_eq!(value["group"], "gameplay");
        assert_eq!(value["has_value"], false);
        assert!(value["bounds"]["min"].is_number());
    }

    #[tokio::test]
    async fn sensitive_with_empty_value_reports_has_value_false() {
        let fixture = fixture("srv", "1.20.4", Some("rcon.password=\n")).await;
        let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
            .await
            .unwrap();
        let rcon = view.entries.iter().find(|entry| entry.key == "rcon.password").unwrap();
        assert!(rcon.present);
        assert!(!rcon.has_value);
    }

    #[tokio::test]
    async fn unknown_keys_are_listed_in_first_seen_order() {
        let fixture = fixture(
            "srv",
            "1.20.4",
            Some("some.custom.key=1\nmax-players=20\nanother.custom=2\nsome.custom.key=3\n"),
        )
        .await;
        let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
            .await
            .unwrap();
        assert_eq!(view.unknown_keys, vec!["some.custom.key", "another.custom"]);
    }

    #[tokio::test]
    async fn missing_file_is_reported_as_absent() {
        let fixture = fixture("srv", "1.20.4", None).await;
        let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
            .await
            .unwrap();
        assert!(!view.file.exists);
        assert!(view.entries.iter().all(|entry| !entry.present));
    }

    #[tokio::test]
    async fn serialized_entry_matches_the_frontend_contract() {
        let fixture = fixture(
            "srv",
            "1.20.4",
            Some("max-players=20\nonline-mode=false\nrcon.password=secret\nsome.custom=1\n"),
        )
        .await;
        let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
            .await
            .unwrap();
        let json = serde_json::to_value(&view).unwrap();

        // Top-level shape.
        assert_eq!(
            json.as_object().unwrap().keys().cloned().collect::<Vec<_>>(),
            vec![
                "entries",
                "file",
                "instance_id",
                "mc_version",
                "unknown_keys",
                "widget_support"
            ]
        );
        assert_eq!(json["widget_support"], json!({"supported": true, "reason": null}));
        assert!(json["file"]["exists"].as_bool().unwrap());
        assert!(json["file"]["size"].is_number());
        assert!(json["file"]["modified_ms"].is_number());
        assert_eq!(json["unknown_keys"], json!(["some.custom"]));

        // Int entry.
        let max_players = json["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["key"] == "max-players")
            .unwrap();
        assert_eq!(max_players["type"], "int");
        assert_eq!(max_players["group"], "gameplay");
        assert_eq!(max_players["value"], "20");
        assert_eq!(max_players["default"], "20");
        assert_eq!(max_players["present"], true);
        assert_eq!(max_players["sensitive"], false);
        assert_eq!(max_players["has_value"], false);
        assert_eq!(max_players["requires_restart"], true);
        assert_eq!(max_players["bounds"], json!({"min": 0, "max": 2147483647}));
        assert_eq!(max_players["options"], serde_json::Value::Null);

        // Sensitive entry: plaintext withheld, has_value set.
        let rcon = json["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["key"] == "rcon.password")
            .unwrap();
        assert_eq!(rcon["value"], serde_json::Value::Null);
        assert_eq!(rcon["has_value"], true);
        assert_eq!(rcon["sensitive"], true);

        // Enum entry carries labelled options.
        let difficulty = json["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["key"] == "difficulty")
            .unwrap();
        assert_eq!(difficulty["type"], "enum");
        assert_eq!(difficulty["bounds"], serde_json::Value::Null);
        assert_eq!(difficulty["options"][0], json!({"value": "peaceful", "label": "和平"}));

        // Evidence for the report.
        println!("MAX_PLAYERS={}", serde_json::to_string(max_players).unwrap());
        println!("RCON={}", serde_json::to_string(rcon).unwrap());
        println!("WIDGET={}", serde_json::to_string(&json["widget_support"]).unwrap());
        println!("FILE={}", serde_json::to_string(&json["file"]).unwrap());
    }

    // ---- widget_support -------------------------------------------------

    #[tokio::test]
    async fn widget_support_is_false_for_old_and_unparseable_versions() {
        for (id, version) in [("old", "1.6.4"), ("weird", "not-a-version")] {
            let fixture = fixture(id, version, Some("max-players=20\n")).await;
            let Json(view) = get_properties(State(state(fixture.app.clone())), Path(id.into()))
                .await
                .unwrap();
            assert!(!view.widget_support.supported, "{version} must not be supported");
            assert!(view.widget_support.reason.is_some());
            // Entries are still returned (so raw editing can be offered).
            assert!(!view.entries.is_empty());
            assert!(view.entries.iter().all(|entry| !entry.supported));
            assert!(view.entries.iter().all(|entry| entry.unsupported_reason.is_some()));
        }
    }

    #[tokio::test]
    async fn per_entry_support_tracks_the_version() {
        let fixture = fixture("srv", "1.7.10", Some("max-players=20\n")).await;
        let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
            .await
            .unwrap();
        assert!(view.widget_support.supported);
        let simulation = view.entries.iter().find(|entry| entry.key == "simulation-distance").unwrap();
        assert!(!simulation.supported);
        assert!(simulation.unsupported_reason.is_some());
        let max_players = view.entries.iter().find(|entry| entry.key == "max-players").unwrap();
        assert!(max_players.supported);
    }

    // ---- PUT ------------------------------------------------------------

    #[tokio::test]
    async fn put_updates_a_key_and_preserves_the_rest_of_the_file() {
        let original = "# header\nmax-players=20\npause-when-empty-seconds=0\nmotd=Hello\n";
        let fixture = fixture("srv", "1.20.4", Some(original)).await;
        let Json(view) = put_properties(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[("max-players", "30")]),
            })),
        )
        .await
        .unwrap();

        assert_eq!(
            read_file(&fixture.dir),
            "# header\nmax-players=30\npause-when-empty-seconds=0\nmotd=Hello\n"
        );
        let max_players = view.entries.iter().find(|entry| entry.key == "max-players").unwrap();
        assert_eq!(max_players.value.as_deref(), Some("30"));
    }

    #[tokio::test]
    async fn put_appends_a_new_key() {
        let fixture = fixture("srv", "1.20.4", Some("server-port=25565\n")).await;
        let _ = put_properties(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[("view-distance", "8")]),
            })),
        )
        .await
        .unwrap();
        assert_eq!(read_file(&fixture.dir), "server-port=25565\nview-distance=8\n");
    }

    #[tokio::test]
    async fn put_rejects_int_range_enum_and_unknown_keys_together() {
        let fixture = fixture("srv", "1.20.4", Some("max-players=20\n")).await;
        let error = put_properties(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[
                    ("max-players", "-5"),
                    ("difficulty", "impossible"),
                    ("totally.unknown", "1"),
                ]),
            })),
        )
        .await
        .unwrap_err();
        let errors = match error {
            ApiError::Invalid { errors, .. } => errors,
            other => panic!("expected validation error, got {other:?}"),
        };
        let keys: Vec<&str> = errors.iter().map(|entry| entry.key.as_str()).collect();
        assert!(keys.contains(&"max-players"));
        assert!(keys.contains(&"difficulty"));
        assert!(keys.contains(&"totally.unknown"));
        // The file is untouched on a rejected write.
        assert_eq!(read_file(&fixture.dir), "max-players=20\n");
    }

    #[tokio::test]
    async fn put_rejects_a_key_unsupported_by_the_version() {
        let fixture = fixture("srv", "1.7.10", Some("max-players=20\n")).await;
        let error = put_properties(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[("simulation-distance", "8")]),
            })),
        )
        .await
        .unwrap_err();
        match error {
            ApiError::Invalid { errors, .. } => {
                assert_eq!(errors.len(), 1);
                assert_eq!(errors[0].key, "simulation-distance");
                assert!(errors[0].reason.contains("1.18"));
            }
            other => panic!("expected validation error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn put_accepts_a_valid_enum_and_normalizes_case() {
        let fixture = fixture("srv", "1.20.4", Some("difficulty=easy\n")).await;
        let _ = put_properties(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[("difficulty", "HARD")]),
            })),
        )
        .await
        .unwrap();
        assert_eq!(read_file(&fixture.dir), "difficulty=hard\n");
    }

    fn option_values(view: &PropertiesView, key: &str) -> Vec<&'static str> {
        view.entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap()
            .options
            .as_ref()
            .unwrap()
            .iter()
            .map(|option| option.value)
            .collect()
    }

    /// The GET view offers version-appropriate options for the three
    /// format-changing keys (the frontend renders these unchanged).
    #[tokio::test]
    async fn get_offers_version_appropriate_enum_options() {
        let legacy = fixture("srv", "1.7.10", Some("gamemode=0\ndifficulty=1\nlevel-type=DEFAULT\n")).await;
        let Json(view) = get_properties(State(state(legacy.app.clone())), Path("srv".into()))
            .await
            .unwrap();
        assert_eq!(option_values(&view, "gamemode"), vec!["0", "1", "2"]);
        assert_eq!(option_values(&view, "difficulty"), vec!["0", "1", "2", "3"]);
        assert_eq!(
            option_values(&view, "level-type"),
            vec!["DEFAULT", "FLAT", "LARGEBIOMES", "AMPLIFIED", "CUSTOMIZED", "BUFFET", "DEFAULT_1_1"]
        );

        // 1.13–1.15.2: the dropdown shows every value the API accepts,
        // including the CUSTOMIZED/BUFFET/DEFAULT_1_1 only removed in 1.16.
        for version in ["1.13.2", "1.14.4", "1.15.2"] {
            let mid = fixture("srv-mid", version, Some("level-type=DEFAULT\n")).await;
            let Json(view) = get_properties(State(state(mid.app.clone())), Path("srv-mid".into()))
                .await
                .unwrap();
            assert_eq!(
                option_values(&view, "level-type"),
                vec!["DEFAULT", "FLAT", "LARGEBIOMES", "AMPLIFIED", "CUSTOMIZED", "BUFFET", "DEFAULT_1_1"],
                "1.13–1.15.2 displayed set"
            );
        }

        // 1.16–1.18.2: CUSTOMIZED is gone; only the four remain.
        for version in ["1.16.5", "1.17.1", "1.18.2"] {
            let late = fixture("srv-late", version, Some("level-type=DEFAULT\n")).await;
            let Json(view) = get_properties(State(state(late.app.clone())), Path("srv-late".into()))
                .await
                .unwrap();
            assert_eq!(
                option_values(&view, "level-type"),
                vec!["DEFAULT", "FLAT", "LARGEBIOMES", "AMPLIFIED"],
                "1.16–1.18.2 displayed set"
            );
        }

        let modern = fixture("srv2", "1.20.1", Some("gamemode=survival\n")).await;
        let Json(view) = get_properties(State(state(modern.app.clone())), Path("srv2".into()))
            .await
            .unwrap();
        assert_eq!(
            option_values(&view, "gamemode"),
            vec!["survival", "creative", "adventure", "spectator"]
        );
        assert_eq!(
            option_values(&view, "level-type"),
            vec!["minecraft:normal", "minecraft:flat", "minecraft:large_biomes", "minecraft:amplified", "minecraft:single_biome_surface"]
        );
    }

    /// A modern string value on a legacy instance is a `400` with a Chinese
    /// reason naming the version.
    #[tokio::test]
    async fn put_rejects_modern_gamemode_on_legacy_version() {
        let fixture = fixture("srv", "1.7.10", Some("gamemode=0\n")).await;
        let error = put_properties(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[("gamemode", "survival")]),
            })),
        )
        .await
        .unwrap_err();
        match error {
            ApiError::Invalid { errors, .. } => {
                assert_eq!(errors.len(), 1);
                assert_eq!(errors[0].key, "gamemode");
                assert!(errors[0].reason.contains("1.7.10"), "{}", errors[0].reason);
                assert!(
                    errors[0].reason.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                    "{}",
                    errors[0].reason
                );
            }
            other => panic!("expected validation error, got {other:?}"),
        }
        // The file is untouched on a rejected write.
        assert_eq!(read_file(&fixture.dir), "gamemode=0\n");
    }

    /// The legacy numeric form is documented as still accepted from 1.14.
    #[tokio::test]
    async fn put_accepts_legacy_numeric_gamemode_on_modern_version() {
        let fixture = fixture("srv", "1.20.1", Some("gamemode=survival\n")).await;
        let _ = put_properties(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[("gamemode", "0")]),
            })),
        )
        .await
        .unwrap();
        assert_eq!(read_file(&fixture.dir), "gamemode=0\n");
    }

    /// 1.19+ accepts a modded `namespace:path` world preset id.
    #[tokio::test]
    async fn put_accepts_custom_preset_id_on_1_19() {
        let fixture = fixture("srv", "1.19.2", Some("level-type=minecraft:normal\n")).await;
        let _ = put_properties(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[("level-type", "bclib:normal")]),
            })),
        )
        .await
        .unwrap();
        assert_eq!(read_file(&fixture.dir), "level-type=bclib\\:normal\n");
    }

    #[tokio::test]
    async fn put_allows_running_and_is_refused_while_transitioning() {
        let fixture = fixture("srv", "1.20.4", Some("max-players=20\n")).await;

        // `Stopped`, a live `Running` instance and a genuinely dead `Crashed`
        // instance are all writable. The server reads `server.properties` only
        // at startup, so a change to a Running instance takes effect on its
        // next restart.
        for (lifecycle, value) in [
            (InstanceState::Stopped, "30"),
            (InstanceState::Running, "31"),
            (InstanceState::Crashed, "32"),
        ] {
            set_state(&fixture.store, "srv", lifecycle).await;
            let _ = put_properties(
                State(state(fixture.app.clone())),
                Path("srv".into()),
                Ok(Json(UpdateRequest {
                    updates: updates(&[("max-players", value)]),
                })),
            )
            .await
            .unwrap_or_else(|error| panic!("{lifecycle:?} must be writable, got {error:?}"));
        }
        assert_eq!(read_file(&fixture.dir), "max-players=32\n");

        // Only the two transitional states are a 409 and leave the file alone.
        for blocked in [InstanceState::Starting, InstanceState::Stopping] {
            set_state(&fixture.store, "srv", blocked).await;
            let error = put_properties(
                State(state(fixture.app.clone())),
                Path("srv".into()),
                Ok(Json(UpdateRequest {
                    updates: updates(&[("max-players", "99")]),
                })),
            )
            .await
            .unwrap_err();
            assert!(matches!(error, ApiError::App(AppError::Conflict(_))), "{blocked:?}");
        }
        assert_eq!(read_file(&fixture.dir), "max-players=32\n");
    }

    #[tokio::test]
    async fn put_refuses_crashed_with_recovery_required() {
        let fixture = fixture("srv", "1.20.4", Some("max-players=20\n")).await;
        set_state(&fixture.store, "srv", InstanceState::Crashed).await;
        set_recovery_required(&fixture.store, "srv", true).await;
        let error = put_properties(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[("max-players", "30")]),
            })),
        )
        .await
        .unwrap_err();
        match error {
            ApiError::App(AppError::Conflict(message)) => {
                assert!(message.contains("恢复"), "{message}");
            }
            other => panic!("expected conflict, got {other:?}"),
        }
        assert_eq!(read_file(&fixture.dir), "max-players=20\n");
    }

    #[tokio::test]
    async fn unknown_instance_is_not_found() {
        let fixture = fixture("srv", "1.20.4", Some("max-players=20\n")).await;
        let error = get_properties(State(state(fixture.app.clone())), Path("ghost".into()))
            .await
            .unwrap_err();
        assert!(matches!(error, ApiError::App(AppError::NotFound)));
    }

    // ---- error shapes ---------------------------------------------------

    #[tokio::test]
    async fn error_bodies_have_the_documented_shape() {
        use axum::body::to_bytes;

        let response = ApiError::invalid_entries(vec![InvalidEntry {
            key: "max-players".into(),
            reason: "不能小于 0".into(),
        }])
        .into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], "invalid_request");
        assert_eq!(body["errors"][0]["key"], "max-players");
        assert_eq!(body["errors"][0]["reason"], "不能小于 0");
        println!("VALIDATION_ERROR={}", serde_json::to_string(&body).unwrap());

        let response = ApiError::App(AppError::Conflict("实例正在启动或停止中".into())).into_response();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        println!("CONFLICT_ERROR={}", serde_json::to_string(&body).unwrap());
    }

    // ---- raw ------------------------------------------------------------

    #[tokio::test]
    async fn raw_get_and_put_round_trip_with_validated_false() {
        let fixture = fixture("srv", "1.20.4", Some("max-players=20\n")).await;
        let Json(raw) = get_raw(State(state(fixture.app.clone())), Path("srv".into()))
            .await
            .unwrap();
        assert_eq!(raw.content, "max-players=20\n");
        assert_eq!(raw.line_count, 1);

        let Json(saved) = put_raw(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(RawUpdateRequest {
                content: "# raw edit\nmax-players=99\n".into(),
            })),
        )
        .await
        .unwrap();
        assert!(!saved.validated);
        assert_eq!(saved.content, "# raw edit\nmax-players=99\n");
        assert_eq!(read_file(&fixture.dir), "# raw edit\nmax-players=99\n");
    }

    #[tokio::test]
    async fn world_name_is_locked_in_widgets_and_raw_writes_cannot_bypass_it() {
        let fixture = fixture("srv", "1.20.4", Some("level-name=world\nmotd=before\n")).await;
        let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into())).await.unwrap();
        let entry = view.entries.iter().find(|entry| entry.key == "level-name").unwrap();
        assert!(entry.read_only);
        for value in ["world", "other"] {
            assert!(put_properties(State(state(fixture.app.clone())), Path("srv".into()), Ok(Json(UpdateRequest {
                updates: updates(&[("level-name", value)]),
            }))).await.is_err());
        }
        for content in ["level-name=DO_NOT_LEAK\n", "level-name=world \n", "level\\u002dname=DO_NOT_LEAK\n", "level-name=world\nlevel\\u002dname=DO_NOT_LEAK\n", "level-name=\n"] {
            let error = put_raw(State(state(fixture.app.clone())), Path("srv".into()), Ok(Json(RawUpdateRequest { content: content.into() }))).await.unwrap_err();
            assert!(!format!("{error:?}").contains("DO_NOT_LEAK"));
            assert_eq!(read_file(&fixture.dir), "level-name=world\nmotd=before\n");
        }
        // Explicitly restoring world (including a legacy non-default file) is possible in the raw editor.
        std::fs::write(fixture.dir.join(PROPERTIES_FILE), "level-name=old-world\n").unwrap();
        let content = "level-name=world\nmod.custom=anything\nserver-port=invalid\n";
        let _ = put_raw(State(state(fixture.app.clone())), Path("srv".into()), Ok(Json(RawUpdateRequest { content: content.into() }))).await.unwrap();
        assert_eq!(read_file(&fixture.dir), content);
        assert!(crate::properties_validation::validate(content, "1.20.4").is_err());
    }

    #[tokio::test]
    async fn effective_escaped_values_are_displayed_and_unsafe_widget_rewrites_are_rejected() {
        let original = "max-players=20\nmax\\u002dplayers=30\nlevel\\u002dname=world\n";
        let fixture = fixture("srv", "1.20.4", Some(original)).await;
        let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into())).await.unwrap();
        assert_eq!(view.entries.iter().find(|entry| entry.key == "max-players").unwrap().value.as_deref(), Some("30"));
        assert_eq!(view.entries.iter().find(|entry| entry.key == "level-name").unwrap().value.as_deref(), Some("world"));
        assert!(put_properties(State(state(fixture.app.clone())), Path("srv".into()), Ok(Json(UpdateRequest {
            updates: updates(&[("max-players", "40")]),
        }))).await.is_err());
        assert_eq!(read_file(&fixture.dir), original);
    }

    #[test]
    fn raw_validation_rejects_empty_nul_bad_line_and_oversize() {
        assert!(validate_raw_content("").is_err());
        assert!(validate_raw_content("max-players=20\0\n").is_err());
        assert!(validate_raw_content("this is not a kv line\n").is_err());
        assert!(validate_raw_content("=missing-key\n").is_err());
        // Comments and blank lines are fine; key=value with empty value is fine.
        assert!(validate_raw_content("# c\n\nkey=\n").is_ok());

        let oversize = format!("motd={}\n", "a".repeat(MAX_PROPERTIES_BYTES));
        assert!(validate_raw_content(&oversize).is_err());
    }

    #[tokio::test]
    async fn raw_put_allows_running_and_is_refused_while_transitioning() {
        let fixture = fixture("srv", "1.20.4", Some("max-players=20\n")).await;

        // Only the two transitional states are a 409 and leave the file alone.
        for blocked in [InstanceState::Starting, InstanceState::Stopping] {
            set_state(&fixture.store, "srv", blocked).await;
            let error = put_raw(
                State(state(fixture.app.clone())),
                Path("srv".into()),
                Ok(Json(RawUpdateRequest {
                    content: "max-players=99\n".into(),
                })),
            )
            .await
            .unwrap_err();
            assert!(matches!(error, ApiError::App(AppError::Conflict(_))), "{blocked:?}");
        }
        assert_eq!(read_file(&fixture.dir), "max-players=20\n");

        // The default `Stopped`, a live `Running` instance and a Crashed
        // instance with a known-dead process are all writable.
        for (lifecycle, content) in [
            (InstanceState::Stopped, "max-players=21\n"),
            (InstanceState::Running, "max-players=22\n"),
            (InstanceState::Crashed, "max-players=23\n"),
        ] {
            set_state(&fixture.store, "srv", lifecycle).await;
            let _ = put_raw(
                State(state(fixture.app.clone())),
                Path("srv".into()),
                Ok(Json(RawUpdateRequest {
                    content: content.into(),
                })),
            )
            .await
            .unwrap_or_else(|error| panic!("{lifecycle:?} must be writable, got {error:?}"));
        }
        assert_eq!(read_file(&fixture.dir), "max-players=23\n");

        // The same `Crashed` state awaiting recovery is refused.
        set_recovery_required(&fixture.store, "srv", true).await;
        let error = put_raw(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(RawUpdateRequest {
                content: "max-players=99\n".into(),
            })),
        )
        .await
        .unwrap_err();
        match error {
            ApiError::App(AppError::Conflict(message)) => assert!(message.contains("恢复"), "{message}"),
            other => panic!("expected conflict, got {other:?}"),
        }
        assert_eq!(read_file(&fixture.dir), "max-players=23\n");
    }

    #[tokio::test]
    async fn raw_put_writes_atomically_and_preserves_crlf() {
        let fixture = fixture("srv", "1.20.4", Some("max-players=20\r\n")).await;
        let _ = put_raw(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(RawUpdateRequest {
                content: "# keep\r\nmax-players=21\r\n".into(),
            })),
        )
        .await
        .unwrap();
        assert_eq!(read_file(&fixture.dir), "# keep\r\nmax-players=21\r\n");
    }
}
