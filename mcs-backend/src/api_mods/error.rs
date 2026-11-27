use super::*;

// ---------------------------------------------------------------------------
// Transport error
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) enum ApiError {
    App(AppError),
    Mods(ModsError),
}

impl From<AppError> for ApiError {
    fn from(error: AppError) -> Self {
        ApiError::App(error)
    }
}

impl From<ModsError> for ApiError {
    fn from(error: ModsError) -> Self {
        ApiError::Mods(error)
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
            ApiError::App(AppError::Invalid(message)) => (
                StatusCode::BAD_REQUEST,
                json!({"error": "invalid_request", "message": message}),
            ),
            ApiError::App(AppError::Preflight(_)) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"error": "preflight_failed", "message": "预检查未通过"}),
            ),
            ApiError::App(AppError::Unavailable) => (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": "application_unavailable", "message": "应用存储或进程监管暂不可用"}),
            ),
            ApiError::Mods(ModsError::NotFound) => (
                StatusCode::NOT_FOUND,
                json!({"error": "not_found", "message": "模组文件不存在"}),
            ),
            ApiError::Mods(ModsError::Invalid(message)) => (
                StatusCode::BAD_REQUEST,
                json!({"error": "invalid_file", "message": message}),
            ),
            ApiError::Mods(ModsError::BridgeProtected { action }) => (
                StatusCode::CONFLICT,
                json!({
                    "error": "bridge_protected",
                    "message": format!(
                        "禁止{}平台桥接模组（{BRIDGE_COMPANION}）：它是实例与平台通信的必需组件，删除或改动会导致桥接失效。",
                        action
                    )
                }),
            ),
            ApiError::Mods(ModsError::ForceRequired { message, reason }) => (
                StatusCode::CONFLICT,
                json!({
                    "error": "force_required",
                    "reason": reason,
                    "force_required": true,
                    "message": message
                }),
            ),
            ApiError::Mods(ModsError::AlreadyInState { enabled }) => (
                StatusCode::CONFLICT,
                json!({
                    "error": "state_conflict",
                    "message": if enabled { "该模组已经处于启用状态。" } else { "该模组已经处于禁用状态。" }
                }),
            ),
            ApiError::Mods(ModsError::Io(message)) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": "io_error", "message": message}),
            ),
            ApiError::Mods(ModsError::Scan(ScanError::NotFound)) => (
                StatusCode::NOT_FOUND,
                json!({"error": "not_found", "message": "模组文件不存在"}),
            ),
            ApiError::Mods(ModsError::Scan(ScanError::Invalid(message))) => (
                StatusCode::BAD_REQUEST,
                json!({"error": "invalid_request", "message": message}),
            ),
            ApiError::Mods(ModsError::Scan(ScanError::Unavailable)) => (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": "scanner_unavailable", "message": "模组扫描服务暂不可用"}),
            ),
            ApiError::Mods(ModsError::Scan(other)) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": "scan_error", "message": other.to_string()}),
            ),
            ApiError::Mods(ModsError::NotAssociated) => (
                StatusCode::NOT_FOUND,
                json!({"error": "not_associated", "message": "该模组未关联对应的平台项目，无法获取平台详细介绍。"}),
            ),
            ApiError::Mods(ModsError::Enrichment(EnrichmentError::InvalidProviderId { .. })) => (
                StatusCode::BAD_REQUEST,
                json!({"error": "invalid_provider_id", "message": "关联的平台项目标识无效"}),
            ),
            ApiError::Mods(ModsError::Enrichment(EnrichmentError::MissingApiKey)) => (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": "missing_api_key", "message": "服务端未配置 CurseForge API Key，无法获取 CurseForge 详细介绍。"}),
            ),
            ApiError::Mods(ModsError::Enrichment(other)) => (
                StatusCode::BAD_GATEWAY,
                json!({"error": "provider_error", "message": format!("无法从平台获取详细介绍：{other}")}),
            ),
        };
        (status, Json(body)).into_response()
    }
}

#[derive(Debug)]
pub(super) enum ModsError {
    NotFound,
    Invalid(String),
    BridgeProtected { action: &'static str },
    ForceRequired { message: String, reason: String },
    AlreadyInState { enabled: bool },
    Io(String),
    Scan(ScanError),
    NotAssociated,
    Enrichment(EnrichmentError),
}

impl From<ScanError> for ApiError {
    fn from(error: ScanError) -> Self {
        ApiError::Mods(ModsError::Scan(error))
    }
}
