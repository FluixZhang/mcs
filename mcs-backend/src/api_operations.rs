//! Unified Operation reads and terminal-only, disconnect-tolerant deletion.
use crate::application::{Application, OperationQuery, OperationPage, OperationDetail, ActivitySummary, AppError};
use crate::api::ApiError;
use axum::{extract::{Path,Query,State,rejection::QueryRejection},http::StatusCode,routing::get,Json,Router,Extension};
use crate::{auth::Actor,application::operation::ActivityQuery};
use std::sync::Arc;

/// Merged into the existing lifecycle router BEFORE its shared auth/CSRF layer.
pub(crate) fn routes() -> Router<Arc<Application>> {
    Router::new()
        .route("/api/operations",get(global))
        .route("/api/operations/activity",get(activity))
        .route("/api/instances/:id/operations",get(instance).delete(clear_instance))
        .route("/api/instances/:id/operations/:operation_id",get(detail).delete(delete))
}

use crate::application::operation::ClearHistoryResult;
use axum::extract::RawQuery;

async fn clear_instance(State(app):State<Arc<Application>>, Extension(actor):Extension<Actor>, Path(id):Path<String>, RawQuery(query):RawQuery) -> Result<Json<ClearHistoryResult>,ApiError> {
    // Never silently turn a filtered DELETE into an unfiltered sweep.
    if query.is_some_and(|q| !q.is_empty()) { return Err(ApiError(AppError::Invalid("clear does not accept query filters".into()))); }
    let result = tokio::spawn(async move { app.clear_operation_history(id, actor.sub).await })
        .await.map_err(|_|ApiError(AppError::Unavailable))??;
    Ok(Json(result))
}

fn query(input: Result<Query<OperationQuery>,QueryRejection>) -> Result<OperationQuery,ApiError> {
    let Query(query)=input.map_err(|e|ApiError(AppError::Invalid(e.body_text())))?;
    if query.before.is_some_and(|n|n<=0) { return Err(ApiError(AppError::Invalid("before must be a positive sequence".into()))); }
    Ok(query)
}

async fn global(State(app):State<Arc<Application>>,Extension(actor):Extension<Actor>,input:Result<Query<OperationQuery>,QueryRejection>) -> Result<Json<OperationPage>,ApiError> {
    let mut query=query(input)?; query.actor_sub=Some(actor.sub);
    Ok(Json(app.operations(query).await?))
}

async fn instance(State(app):State<Arc<Application>>,Extension(actor):Extension<Actor>,Path(id):Path<String>,input:Result<Query<OperationQuery>,QueryRejection>) -> Result<Json<OperationPage>,ApiError> {
    let mut query=query(input)?; query.instance_id=Some(id); query.actor_sub=Some(actor.sub);
    Ok(Json(app.operations(query).await?))
}

async fn activity(State(app):State<Arc<Application>>,Extension(actor):Extension<Actor>,input:Result<Query<ActivityQuery>,QueryRejection>) -> Result<Json<ActivitySummary>,ApiError> {
    let Query(mut query)=input.map_err(|e|ApiError(AppError::Invalid(e.body_text())))?;
    query.actor_sub=Some(actor.sub);
    Ok(Json(app.operation_activity_scoped(query).await?))
}

async fn detail(State(app):State<Arc<Application>>,Extension(actor):Extension<Actor>,Path((instance,id)):Path<(String,String)>) -> Result<Json<OperationDetail>,ApiError> {
    Ok(Json(app.operation_for_actor(&instance,&id,&actor.sub).await?))
}

async fn delete(State(app):State<Arc<Application>>,Extension(actor):Extension<Actor>,Path((instance,id)):Path<(String,String)>) -> Result<StatusCode,ApiError> {
    tokio::spawn(async move { app.delete_operation_for_actor(&instance,&id,&actor.sub).await })
        .await.map_err(|_|ApiError(AppError::Unavailable))??;
    Ok(StatusCode::NO_CONTENT)
}
