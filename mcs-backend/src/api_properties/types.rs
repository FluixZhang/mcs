use crate::application::AppError;
use crate::properties_schema::{PropertyGroup, PropertyType};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

/// One rejected key of a structured update, surfaced to the UI per row.
#[derive(Debug, Serialize)]
pub(super) struct InvalidEntry {
    pub(super) key: String,
    pub(super) reason: String,
}

/// Transport error for this module. `AppError` carries instance lookup /
/// lifecycle conflicts; `Invalid` carries `400`s (optionally with per-key rows).
#[derive(Debug)]
pub(super) enum ApiError {
    App(AppError),
    Invalid {
        message: String,
        errors: Vec<InvalidEntry>,
    },
}

impl ApiError {
    pub(super) fn invalid(message: impl Into<String>) -> Self {
        ApiError::Invalid {
            message: message.into(),
            errors: Vec::new(),
        }
    }

    pub(super) fn invalid_entries(errors: Vec<InvalidEntry>) -> Self {
        ApiError::Invalid {
            message: "部分配置项校验失败".into(),
            errors,
        }
    }

    pub(super) fn unavailable() -> Self {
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
pub(super) struct WidgetSupport {
    pub(super) supported: bool,
    pub(super) reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct FileView {
    pub(super) exists: bool,
    pub(super) size: u64,
    pub(super) modified_ms: u64,
}

#[derive(Debug, Serialize)]
pub(super) struct Bounds {
    pub(super) min: i64,
    pub(super) max: i64,
}

#[derive(Debug, Serialize)]
pub(super) struct OptionView {
    pub(super) value: &'static str,
    pub(super) label: &'static str,
}

#[derive(Debug, Serialize)]
pub(super) struct PropertyEntry {
    pub(super) key: &'static str,
    pub(super) label: &'static str,
    pub(super) description: &'static str,
    pub(super) group: PropertyGroup,
    #[serde(rename = "type")]
    pub(super) ty: PropertyType,
    /// Raw file value, or `null` when absent. Always `null` for `sensitive`.
    pub(super) value: Option<String>,
    pub(super) default: &'static str,
    pub(super) present: bool,
    pub(super) important: bool,
    pub(super) sensitive: bool,
    /// Whether a (non-empty) value is configured. Meaningful for `sensitive`
    /// entries whose plaintext is withheld; `false` for the rest.
    pub(super) has_value: bool,
    pub(super) supported: bool,
    pub(super) read_only: bool,
    pub(super) unsupported_reason: Option<String>,
    pub(super) requires_restart: bool,
    /// Present only for `int` entries; `null` otherwise.
    pub(super) bounds: Option<Bounds>,
    /// Present only for `enum` entries; `null` otherwise.
    pub(super) options: Option<Vec<OptionView>>,
}

#[derive(Debug, Serialize)]
pub(super) struct PropertiesView {
    pub(super) instance_id: String,
    pub(super) mc_version: String,
    pub(super) widget_support: WidgetSupport,
    pub(super) file: FileView,
    pub(super) entries: Vec<PropertyEntry>,
    pub(super) unknown_keys: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct RawView {
    pub(super) content: String,
    pub(super) size: u64,
    pub(super) modified_ms: u64,
    pub(super) line_count: usize,
}

#[derive(Debug, Serialize)]
pub(super) struct RawPutView {
    pub(super) content: String,
    pub(super) size: u64,
    pub(super) modified_ms: u64,
    pub(super) line_count: usize,
    /// Explicit marker that raw editing bypasses the schema.
    pub(super) validated: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UpdateRequest {
    pub(super) updates: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawUpdateRequest {
    pub(super) content: String,
}
