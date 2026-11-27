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
//! The file is read and written through the instance's existing [`crate::instance::InstanceVfs`]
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

mod codec;
mod storage;
mod types;
mod validation;

#[cfg(test)]
mod tests;

use self::codec::{apply_updates, line_count, ParsedFile};
use self::storage::{build_view, read_properties, write_properties};
use self::types::{ApiError, PropertiesView, RawPutView, RawUpdateRequest, RawView, UpdateRequest};
use self::validation::{ensure_editable, validate_raw_content, validate_updates};
use crate::application::Application;
use crate::auth::{self, Authenticator};
use crate::properties_schema::parse_version;
use axum::{
    extract::{rejection::JsonRejection, DefaultBodyLimit, Path, State},
    routing::get,
    Json, Router,
};
use serde_json::json;
use std::sync::Arc;

#[cfg(test)]
use self::codec::{escape_property_value, unescape_property_value};
#[cfg(test)]
use self::types::InvalidEntry;
#[cfg(test)]
use crate::application::{AppError, StoredInstance};
#[cfg(test)]
use crate::instance::InstanceState;
#[cfg(test)]
use axum::{http::StatusCode, response::IntoResponse};
#[cfg(test)]
use std::collections::{BTreeMap, HashMap};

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
        let operation =
            crate::short_operation::ShortOperation::begin(&state.app, &id, "properties_update")
                .await?;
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
            let snapshot =
                read_properties(&instance.metadata.instance_dir, MAX_PROPERTIES_BYTES as u64)
                    .await?;
            let parsed = ParsedFile::parse(&snapshot.content);
            let updated = apply_updates(&parsed, &normalized);
            crate::properties_validation::world_is_default(&updated).map_err(ApiError::invalid)?;
            let effective =
                crate::properties_validation::parse(&updated).map_err(ApiError::invalid)?;
            for (key, value) in &normalized {
                if effective.get(key) != Some(value) {
                    return Err(ApiError::invalid(format!(
                        "配置项 {key} 包含无法安全重写的转义键或续行，请使用原始文本编辑"
                    )));
                }
            }
            write_properties(&instance.metadata.instance_dir, &updated).await?;
            committed = true;
            Ok(Json(build_view(&instance).await?))
        }
        .await;
        let outcome = properties_outcome(&result, committed).summary(json!({
            "mode": "form", "fields": fields, "field_count": fields.len(),
        }));
        operation.finish(&state.app, outcome).await;
        result
    })
    .await
    .map_err(|_| ApiError::unavailable())?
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
        let operation =
            crate::short_operation::ShortOperation::begin(&state.app, &id, "properties_raw")
                .await?;
        let mut committed = false;
        let result = async {
            ensure_editable(&instance)?;
            validate_raw_content(&request.content)?;
            write_properties(&instance.metadata.instance_dir, &request.content).await?;
            committed = true;
            let snapshot =
                read_properties(&instance.metadata.instance_dir, MAX_RAW_READ_BYTES).await?;
            Ok(Json(RawPutView {
                line_count: line_count(&snapshot.content),
                content: snapshot.content,
                size: snapshot.size,
                modified_ms: snapshot.modified_ms,
                validated: false,
            }))
        }
        .await;
        let outcome = properties_outcome(&result, committed).summary(json!({
            "mode": "raw", "fields": ["server.properties"], "field_count": 1, "bytes": request.content.len(),
        }));
        operation.finish(&state.app, outcome).await;
        result
    })
    .await
    .map_err(|_| ApiError::unavailable())?
}

fn properties_outcome<T>(
    result: &Result<T, ApiError>,
    committed: bool,
) -> crate::short_operation::Outcome {
    use crate::short_operation::Outcome;
    match result {
        Ok(_) => Outcome::succeeded(json!({"changed": committed})),
        Err(_) if committed => Outcome::succeeded(json!({"changed": true, "requires_reload": true}))
            .warning("response_read_failed"),
        Err(ApiError::App(error)) => Outcome::app_error(error),
        Err(ApiError::Invalid { .. }) => Outcome::http_error(400),
    }
}
