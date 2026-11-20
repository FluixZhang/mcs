//! Backup transport; authentication/CSRF and body cap are inherited from api::router.
use crate::{
    api::ApiError,
    application::{AppError, Application, BackupSettings},
    auth::Actor,
};
use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::StatusCode,
    routing::{delete, get, post},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) fn routes() -> Router<Arc<Application>> {
    Router::new()
        .route("/api/instances/:id/backups", get(list).post(create))
        .route(
            "/api/instances/:id/backups/settings",
            get(settings).put(update_settings),
        )
        .route("/api/instances/:id/backups/restore", post(restore))
        .route("/api/instances/:id/backups/:name", delete(remove))
}
async fn settings(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
) -> Result<Json<BackupSettings>, ApiError> {
    Ok(Json(app.backup_settings(&id).await?))
}
async fn update_settings(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    input: Result<Json<BackupSettings>, JsonRejection>,
) -> Result<Json<BackupSettings>, ApiError> {
    let Json(req) = input.map_err(|e| ApiError(AppError::Invalid(e.body_text())))?;
    Ok(Json(app.update_backup_settings(&id, req).await?))
}
async fn list(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(app.list_backups(&id).await?))
}
async fn remove(
    State(app): State<Arc<Application>>,
    Path((id, name)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    tokio::spawn(async move { app.delete_backup(&id, name).await })
        .await
        .map_err(|_| ApiError(AppError::Unavailable))??;
    Ok(StatusCode::NO_CONTENT)
}
async fn create(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    Extension(actor): Extension<Actor>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"operation_id":app.submit_backup(&id,&actor.sub,false).await?})),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Restore {
    name: Option<String>,
    path: Option<String>,
}
async fn restore(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    Extension(actor): Extension<Actor>,
    input: Result<Json<Restore>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let Json(req) = input.map_err(|e| ApiError(AppError::Invalid(e.body_text())))?;
    let op = app
        .submit_restore(&id, &actor.sub, req.name, req.path)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(json!({"operation_id":op}))))
}
