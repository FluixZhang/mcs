//! Instance-scoped ZIP patch transport; lifecycle ownership stays in Application.
use crate::{
    api::ApiError,
    application::{AppError, Application},
    auth::Actor,
    patch_fs,
};
use axum::{
    extract::{rejection::JsonRejection, DefaultBodyLimit, Path, Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Debug)]
pub(crate) enum Error {
    App(AppError),
    Engine(patch_fs::Error),
    Invalid(&'static str),
    Missing,
    Full,
    Conflict,
}
impl From<AppError> for Error {
    fn from(e: AppError) -> Self {
        Self::App(e)
    }
}
impl Error {
    pub(crate) fn reason(&self) -> &'static str {
        match self {
            Self::Engine(patch_fs::Error::Protected) => "protected_path",
            Self::Engine(patch_fs::Error::Changed) => "target_changed",
            Self::Engine(patch_fs::Error::LimitExceeded) => "size_limit",
            Self::Engine(patch_fs::Error::Io(_)) => "filesystem_unavailable",
            Self::Engine(_) => "invalid_archive_or_selection",
            Self::Invalid(_) => "invalid_request",
            Self::Missing => "not_found",
            Self::Full => "capacity_exhausted",
            Self::Conflict => "phase_conflict",
            Self::App(_) => "instance_unavailable",
        }
    }
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::Engine(patch_fs::Error::Protected) => "补丁包含受保护或只读路径，未应用补丁",
            Self::Engine(patch_fs::Error::Changed) => "补丁目标已变化，请重新上传并预览",
            Self::Engine(patch_fs::Error::LimitExceeded) => "补丁超过大小或条目限制",
            Self::Engine(patch_fs::Error::Io(_)) => "补丁文件操作不可用",
            Self::Engine(_) => "补丁格式、路径或选择无效",
            Self::Invalid(message) => message,
            Self::Missing => "补丁任务不存在",
            Self::Full => "补丁任务过多，请等待或取消已有任务",
            Self::Conflict => "补丁任务阶段已变化，请刷新",
            Self::App(_) => "实例状态或存储不可用",
        }
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::App(_) => {
                if let Self::App(e) = self {
                    return ApiError(e).into_response();
                }
                unreachable!()
            }
            Self::Engine(patch_fs::Error::Protected) => StatusCode::FORBIDDEN,
            Self::Engine(patch_fs::Error::Changed) | Self::Conflict => StatusCode::CONFLICT,
            Self::Engine(patch_fs::Error::LimitExceeded) => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Engine(patch_fs::Error::Io(_)) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Missing => StatusCode::NOT_FOUND,
            Self::Full => StatusCode::TOO_MANY_REQUESTS,
            _ => StatusCode::BAD_REQUEST,
        };
        (
            status,
            Json(json!({"error":self.reason(),"message":self.message()})),
        )
            .into_response()
    }
}
pub(crate) fn routes() -> Router<Arc<Application>> {
    Router::new()
        .route("/api/instances/:id/patches", post(create))
        .route("/api/instances/:id/patches/active", get(active))
        .route("/api/instances/:id/patches/:op", get(detail))
        .route(
            "/api/instances/:id/patches/:op/upload",
            put(upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/instances/:id/patches/:op/confirm", post(confirm))
        .route("/api/instances/:id/patches/:op/cancel", post(cancel))
        .layer(axum::middleware::from_fn(
            |request: Request, next: axum::middleware::Next| async move {
                let mut response = next.run(request).await;
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
                response
                    .headers_mut()
                    .insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
                response
            },
        ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    filename: String,
    size: u64,
}
async fn create(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    Extension(actor): Extension<Actor>,
    input: Result<Json<Create>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let Json(input) = input.map_err(|_| Error::Invalid("补丁任务参数无效"))?;
    let operation = tokio::spawn(async move {
        app.create_patch(id, actor.sub, input.filename, input.size)
            .await
    })
    .await
    .map_err(|_| AppError::Unavailable)??;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"operation_id":operation})),
    ))
}
async fn active(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Value>, Error> {
    Ok(Json(
        json!({"operation_id":app.active_patch(&id,&actor.sub).await?}),
    ))
}
async fn detail(
    State(app): State<Arc<Application>>,
    Path((id, op)): Path<(String, String)>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Value>, Error> {
    Ok(Json(app.patch_task(&id, &actor.sub, &op).await?))
}
static UPLOADS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
async fn upload(
    State(app): State<Arc<Application>>,
    Path((id, op)): Path<(String, String)>,
    Extension(actor): Extension<Actor>,
    request: Request,
) -> Result<(StatusCode, Json<Value>), Error> {
    let _permit = UPLOADS.try_acquire().map_err(|_| Error::Full)?;
    // Check actor and task before accepting any large unaffiliated upload body.
    let task = app.patch_task(&id, &actor.sub, &op).await?;
    if task["phase"] != "uploading" {
        return Err(Error::Conflict);
    }
    app.upload_patch(&id, &actor.sub, &op, request.into_body())
        .await?;
    Ok((StatusCode::ACCEPTED, Json(json!({"operation_id":op}))))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirm {
    decisions: Vec<crate::application::PatchDecision>,
}
async fn confirm(
    State(app): State<Arc<Application>>,
    Path((id, op)): Path<(String, String)>,
    Extension(actor): Extension<Actor>,
    input: Result<Json<Confirm>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let Json(input) = input.map_err(|_| Error::Invalid("补丁确认参数无效"))?;
    app.confirm_patch(&id, &actor.sub, &op, input.decisions)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(json!({"operation_id":op}))))
}
async fn cancel(
    State(app): State<Arc<Application>>,
    Path((id, op)): Path<(String, String)>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Value>, Error> {
    app.cancel_patch(&id, &actor.sub, &op).await?;
    Ok(Json(json!({"operation_id":op})))
}
