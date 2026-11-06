//! Stage-one API; handlers contain transport concerns, never child ownership.
use crate::{application::{AppError, Application, RegisterInstance, RunRecord, StoredInstance}, auth::{self, Actor, Authenticator}};
use axum::{extract::{DefaultBodyLimit, Path, Query, State, rejection::{JsonRejection, QueryRejection}}, http::StatusCode, response::{IntoResponse, Response}, routing::{get, post}, Extension, Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

pub fn router(app: Arc<Application>, authenticator: Arc<dyn Authenticator>, origin: String) -> Router {
    let routes = Router::new()
        .route("/api/me", get(me))
        .route("/api/instances", get(list).post(register))
        .route("/api/instances/:id", get(detail).delete(delete_instance))
        .route("/api/instances/:id/preflight", get(preflight))
        .route("/api/instances/:id/runs", get(runs))
        .route("/api/instances/:id/start", post(start))
        .route("/api/instances/:id/stop", post(stop))
        .route("/api/instances/:id/recover", post(recover))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(app);
    auth::protected_router(routes, authenticator, origin)
}

struct ApiError(AppError);
impl From<AppError> for ApiError { fn from(error: AppError) -> Self { Self(error) } }
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self.0 {
            AppError::Invalid(_) => (StatusCode::BAD_REQUEST, "invalid_request"),
            AppError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            AppError::Conflict(_) => (StatusCode::CONFLICT, "state_conflict"),
            AppError::Preflight(_) => (StatusCode::UNPROCESSABLE_ENTITY, "preflight_failed"),
            AppError::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "application_unavailable"),
        };
        let mut body = json!({"error": code, "message": self.0.to_string()});
        if let AppError::Preflight(report) = self.0 { body["preflight"] = json!(report); }
        (status, Json(body)).into_response()
    }
}
async fn me(Extension(actor): Extension<Actor>) -> Json<serde_json::Value> {
    Json(json!({"authenticated":true,"user_id":actor.sub,"username":actor.username,"role":"admin","app":"mcs"}))
}
async fn list(State(app): State<Arc<Application>>) -> Result<Json<Vec<StoredInstance>>, ApiError> { Ok(Json(app.list().await?)) }
async fn detail(State(app): State<Arc<Application>>, Path(id): Path<String>) -> Result<Json<StoredInstance>, ApiError> { Ok(Json(app.get(&id).await?)) }
async fn runs(State(app): State<Arc<Application>>, Path(id): Path<String>) -> Result<Json<Vec<RunRecord>>, ApiError> { Ok(Json(app.runs(&id).await?)) }
async fn preflight(State(app): State<Arc<Application>>, Path(id): Path<String>) -> Result<Json<crate::instance::preflight::PreflightReport>, ApiError> { Ok(Json(app.preflight(&id).await?)) }

// Mutations continue to completion if the HTTP caller disconnects. Their owned
// task holds the application gate through durable state changes and cleanup.
async fn mutation<T: Send + 'static>(future: impl std::future::Future<Output=Result<T, AppError>> + Send + 'static) -> Result<T, ApiError> {
    tokio::spawn(future).await.map_err(|_| ApiError(AppError::Unavailable))?.map_err(ApiError)
}
async fn register(State(app): State<Arc<Application>>, payload: Result<Json<RegisterInstance>, JsonRejection>) -> Result<(StatusCode, Json<StoredInstance>), ApiError> {
    let Json(request) = payload.map_err(|error| ApiError(AppError::Invalid(error.body_text())))?;
    let instance = mutation(async move { app.register(request).await }).await?;
    Ok((StatusCode::CREATED, Json(instance)))
}
async fn start(State(app): State<Arc<Application>>, Path(id): Path<String>, Extension(actor): Extension<Actor>) -> Result<Json<StoredInstance>, ApiError> {
    Ok(Json(mutation(async move { app.start(&id, &actor.sub).await }).await?))
}
async fn stop(State(app): State<Arc<Application>>, Path(id): Path<String>) -> Result<Json<StoredInstance>, ApiError> {
    Ok(Json(mutation(async move { app.stop(&id).await }).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryConfirmation { confirm_stopped: bool }
async fn recover(State(app): State<Arc<Application>>, Path(id): Path<String>, payload: Result<Json<RecoveryConfirmation>, JsonRejection>) -> Result<Json<StoredInstance>, ApiError> {
    let Json(confirmation) = payload.map_err(|error| ApiError(AppError::Invalid(error.body_text())))?;
    if !confirmation.confirm_stopped { return Err(ApiError(AppError::Invalid("Explicit confirm_stopped=true is required".into()))); }
    Ok(Json(mutation(async move { app.recover(&id).await }).await?))
}

/// Optional query for the delete route. `delete_files` defaults to `false`, so a
/// bare `DELETE` preserves the instance directory (e.g. to keep the world data).
#[derive(Deserialize, Default)]
struct DeleteQuery {
    #[serde(default)]
    delete_files: bool,
}
/// `DELETE /api/instances/:id[?delete_files=true]`. Runs through the same
/// disconnect-tolerant `mutation` helper as the other writes and returns
/// `204 No Content`; an unknown instance is `404` and a running one `409`.
async fn delete_instance(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    query: Result<Query<DeleteQuery>, QueryRejection>,
) -> Result<StatusCode, ApiError> {
    let Query(query) = query.map_err(|error| ApiError(AppError::Invalid(error.body_text())))?;
    mutation(async move { app.delete(&id, query.delete_files).await }).await?;
    Ok(StatusCode::NO_CONTENT)
}
