//! Mod Additions API endpoints and module facade.
//!
//! Provides community mod additions with dependency review/selection, streaming custom jar
//! upload with deep validation, plan confirmation cycles, single-flight task execution,
//! and crash recovery endpoints for interrupted commits.

pub mod community;
mod inventory;
mod language_runtime;
pub mod resolver;
pub mod service;
pub mod staging;
pub mod storage;
pub mod types;
pub mod upload;
pub mod validation;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod cache_consistency_tests;
#[cfg(test)]
mod community_download_tests;

pub use service::Service;
pub use types::*;
use self::upload::receive_upload_stream;
use crate::application::AppError;
use crate::auth::Actor;
use axum::{
    extract::{DefaultBodyLimit, Multipart, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde_json::json;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Error Handling
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum AdditionsError {
    BadRequest(String),
    NotFound(String),
    Conflict(String),
    Internal(String),
}

impl From<AppError> for AdditionsError {
    fn from(err: AppError) -> Self {
        match err {
            AppError::NotFound => Self::NotFound("实例不存在".into()),
            AppError::Conflict(msg) => Self::Conflict(msg),
            AppError::Invalid(msg) => Self::BadRequest(msg),
            AppError::Preflight(_) => Self::BadRequest("预检查未通过".into()),
            AppError::Unavailable => Self::Internal("应用服务暂不可用".into()),
        }
    }
}

impl From<String> for AdditionsError {
    fn from(err: String) -> Self {
        Self::Conflict(err)
    }
}

impl IntoResponse for AdditionsError {
    fn into_response(self) -> Response {
        let (status, err_type, msg) = match self {
            Self::BadRequest(m) => (StatusCode::BAD_REQUEST, "invalid_request", m),
            Self::NotFound(m) => (StatusCode::NOT_FOUND, "not_found", m),
            Self::Conflict(m) => (StatusCode::CONFLICT, "state_conflict", m),
            Self::Internal(m) => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error", m),
        };
        (status, Json(json!({ "error": err_type, "message": msg }))).into_response()
    }
}

// ---------------------------------------------------------------------------
// Route Handlers
// ---------------------------------------------------------------------------

/// POST /api/instances/:id/mods/additions/prepare
async fn prepare(Extension(_actor): Extension<Actor>) -> Response {
    // Cutover boundary: no service admission, metadata resolution or staging.
    (StatusCode::CONFLICT, Json(json!({
        "error": "community_flow_upgrade_required",
        "message": "社区安装流程已更新，请刷新页面后先选择需要获取的文件"
    }))).into_response()
}

/// POST /api/instances/:id/mods/additions/upload
async fn upload(
    State(state): State<Arc<super::ModsState>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
    multipart: Multipart,
) -> Result<(StatusCode, Json<Task>), AdditionsError> {
    let additions = state.app.mod_operations().additions.clone();

    // 1. Atomically reserve instance slot, global permit, and staging quota FIRST
    // before reading any byte from the multipart stream.
    let (initial_task, admission) = additions
        .reserve_upload_slot(&id).await.map_err(AdditionsError::Conflict)?;
    additions.ensure_local_operation(&admission,&actor.sub).await.map_err(AdditionsError::Conflict)?;
    let (file_name, _staged_path, size_bytes, sha1, sha512) = receive_upload_stream(
        admission.staging.as_ref().expect("admitted staging"), multipart, admission.job.cancel_rx(),
    ).await.map_err(AdditionsError::BadRequest)?;
    additions.launch_upload_inspect(admission, file_name, size_bytes, sha1, sha512, Some(actor.sub));

    Ok((StatusCode::ACCEPTED, Json(initial_task)))
}

/// GET /api/instances/:id/mods/additions/tasks
async fn list_tasks(
    State(state): State<Arc<super::ModsState>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
) -> Result<Json<TaskListResponse>, AdditionsError> {
    let instance = state.app.get(&id).await?;
    let additions = state.app.mod_operations().additions.clone();
    let tasks = additions.list_tasks_for_actor(&instance, &actor.sub);
    Ok(Json(TaskListResponse { tasks }))
}

/// GET /api/instances/:id/mods/additions/tasks/:task_id
async fn get_task(
    State(state): State<Arc<super::ModsState>>,
    Extension(actor): Extension<Actor>,
    Path((id, task_id)): Path<(String, String)>,
) -> Result<Json<Task>, AdditionsError> {
    let instance = state.app.get(&id).await?;
    let additions = state.app.mod_operations().additions.clone();
    let task = additions
        .get_task_for_actor(&instance, &task_id, &actor.sub)
        .ok_or_else(|| AdditionsError::NotFound("未找到指定的模组任务".into()))?;

    Ok(Json(task))
}

/// POST /api/instances/:id/mods/additions/tasks/:task_id/cancel
async fn cancel_task(
    State(state): State<Arc<super::ModsState>>,
    Extension(actor):Extension<Actor>,
    Path((id, task_id)): Path<(String, String)>,
) -> Result<Json<CancelResponse>, AdditionsError> {
    let additions = state.app.mod_operations().additions.clone();
    let instance=state.app.get(&id).await?;
    let task=additions.get_task_for_actor(&instance,&task_id,&actor.sub).ok_or_else(||AdditionsError::NotFound("未找到指定的模组任务".into()))?;
    if let Some(batch)=&task.batch_id {
        additions.batch_view(&instance,batch,&actor.sub).map_err(|_|AdditionsError::NotFound("未找到指定的模组任务".into()))?;
    }
    let cancelled = additions
        .cancel_task(&id, &task_id)
        .map_err(AdditionsError::Conflict)?;

    Ok(Json(CancelResponse {
        id: cancelled.id,
        cancelled: cancelled.cancel_requested,
    }))
}

/// POST /api/instances/:id/mods/additions/plans/:plan_id/select
async fn select_plan(
    State(state): State<Arc<super::ModsState>>,
    Extension(actor): Extension<Actor>,
    Path((id, plan_id)): Path<(String, String)>,
    Json(req): Json<SelectPlanRequest>,
) -> Result<Json<Plan>, AdditionsError> {
    let additions = state.app.mod_operations().additions.clone();
    let updated = additions
        .select_plan(&id, &plan_id, req.include_dependencies, Some(actor.sub))
        .await
        .map_err(AdditionsError::Conflict)?;

    Ok(Json(updated))
}

/// POST /api/instances/:id/mods/additions/commit
async fn commit_plan(
    State(state): State<Arc<super::ModsState>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
    Json(req): Json<CommitRequest>,
) -> Result<(StatusCode, Json<Task>), AdditionsError> {
    if req.plan_id.trim().is_empty() || req.confirmation_token.trim().is_empty() {
        return Err(AdditionsError::BadRequest("缺少 plan_id 或 confirmation_token".into()));
    }
    let additions = state.app.mod_operations().additions.clone();
    let task = additions
        .commit_plan(&id, req, Some(actor.sub))
        .await
        .map_err(AdditionsError::Conflict)?;

    Ok((StatusCode::ACCEPTED, Json(task)))
}

/// GET /api/instances/:id/mods/additions/recovery
async fn get_recovery(
    State(state): State<Arc<super::ModsState>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
) -> Result<Json<RecoveryStatus>, AdditionsError> {
    let additions = state.app.mod_operations().additions.clone();
    let status = additions
        .get_recovery_status(&id, Some(&actor.sub))
        .await
        .map_err(AdditionsError::Conflict)?;

    Ok(Json(status))
}

/// POST /api/instances/:id/mods/additions/recovery/confirm
async fn confirm_recovery(
    State(state): State<Arc<super::ModsState>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
    Json(req): Json<RecoveryConfirmRequest>,
) -> Result<Json<RecoveryConfirmResponse>, AdditionsError> {
    let additions = state.app.mod_operations().additions.clone();
    let response = additions
        .confirm_recovery(&id, req, Some(actor.sub))
        .await
        .map_err(AdditionsError::Conflict)?;

    Ok(Json(response))
}

// ---------------------------------------------------------------------------
// Routes Export
// ---------------------------------------------------------------------------

/// Constructs the additions subrouter mounted on full `/api/instances/...` absolute paths.
///
/// Designed to be merged by parent with `app.merge(additions::routes())` before
/// `.with_state(mods_state)`.
pub(super) fn routes() -> Router<Arc<super::ModsState>> {
    Router::new()
        .merge(service::batches::routes())
        .route("/api/instances/:id/mods/additions/prepare", post(prepare))
        .route(
            "/api/instances/:id/mods/additions/upload",
            post(upload).layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY_LIMIT)),
        )
        .route("/api/instances/:id/mods/additions/tasks", get(list_tasks))
        .route("/api/instances/:id/mods/additions/tasks/:task_id", get(get_task))
        .route(
            "/api/instances/:id/mods/additions/tasks/:task_id/cancel",
            post(cancel_task),
        )
        .route(
            "/api/instances/:id/mods/additions/plans/:plan_id/select",
            post(select_plan),
        )
        .route("/api/instances/:id/mods/additions/commit", post(commit_plan))
        .route("/api/instances/:id/mods/additions/recovery", get(get_recovery))
        .route(
            "/api/instances/:id/mods/additions/recovery/confirm",
            post(confirm_recovery),
        )
}

/// Checks whether an in-progress commit was interrupted (e.g. by application crash or restart).
///
/// Designed to be called by startup preflight to prevent launching an instance with
/// corrupted/incomplete mod additions.
///
/// MUST BE FAIL-CLOSED: if reading the journal yields an error, startup is blocked!
pub fn pending_commit(instance_dir: &std::path::Path) -> Result<bool, String> {
    storage::pending_commit(instance_dir)
}
