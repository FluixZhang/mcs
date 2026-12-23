//! Stage-one API; handlers contain transport concerns, never child ownership.
use crate::{application::{AppError, Application, RegisterInstance, RunRecord, StoredInstance}, auth::{self, Actor, Authenticator}};
use axum::{extract::{DefaultBodyLimit, Path, Query, State, rejection::{JsonRejection, QueryRejection}}, http::StatusCode, response::{IntoResponse, Response}, routing::{get, post}, Extension, Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[path = "api_workspace.rs"]
mod workspace;

pub fn router(app: Arc<Application>, authenticator: Arc<dyn Authenticator>, origin: String) -> Router {
    let foundation = foundation_routes(app.clone(), authenticator.clone(), origin.clone());
    let routes = Router::new()
        .merge(workspace::routes(authenticator.clone()))
        .route("/api/instances", get(list).post(register))
        .route("/api/instances/:id", get(detail).patch(rename_instance).delete(delete_instance))
        .route("/api/instances/:id/icon", get(pack_icon).put(replace_icon).layer(DefaultBodyLimit::max(crate::instance::pack_icon::LIMIT as usize)))
        .route("/api/instances/:id/preflight", get(preflight))
        .route("/api/instances/:id/launch-parameters", get(launch_parameters).put(update_launch_parameters))
        .route("/api/instances/:id/launch-parameters/import", post(import_launch_parameters))
        .route("/api/instances/:id/runs", get(runs))
        .route("/api/instances/:id/start", post(start))
        .route("/api/instances/:id/stop", post(stop))
        .route("/api/instances/:id/lifecycle-action", post(lifecycle_action))
        .route("/api/instances/:id/restart-settings", get(restart_settings).put(update_restart_settings))
        .route("/api/instances/:id/recover", post(recover))
        .merge(crate::api_avatar::routes())
        .merge(crate::api_backups::routes())
        .merge(crate::api_operations::routes())
        .merge(crate::api_patches::routes())
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(app);
    auth::protected_router(routes, authenticator, origin).merge(foundation)
}

/// Start one global migration/scan. Validation is a consumer of its readiness,
/// not the owner of system maintenance or the installation artifact store.
pub(crate) fn foundation_routes(app: Arc<Application>, auth: Arc<dyn Authenticator>, origin: String) -> Router {
    let data_root = app.config().data_root().to_owned();
    let instances_root = app.config().instances_root.clone();
    let ready = crate::foundation_cache::startup::start_with_instances(data_root.clone(), Some(instances_root));
    auth::protected_router(crate::api_foundation_cache::routes_with_tasks(data_root, ready.clone(), app.system_tasks()),auth.clone(),origin.clone())
        .merge(crate::api_bridge_validation::with_cache(app,auth,origin,ready))
}

pub(crate) struct ApiError(pub(crate) AppError);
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
#[derive(serde::Serialize)]
struct InstanceView {
    #[serde(flatten)]
    instance: StoredInstance,
    syncing_mod_info: bool,
    icon_url: Option<String>,
}
fn displayed(app: &Application, mut instance: StoredInstance) -> InstanceView {
    crate::instance::pack_icon::project(&mut instance.metadata);
    let icon_url = crate::instance::pack_icon::display_url(&instance.metadata);
    InstanceView { icon_url, syncing_mod_info: app.syncing_mod_info(&instance.metadata.id), instance }
}
async fn list(State(app): State<Arc<Application>>) -> Result<Json<Vec<InstanceView>>, ApiError> {
    Ok(Json(app.list().await?.into_iter().map(|instance| displayed(&app, instance)).collect()))
}
async fn detail(State(app): State<Arc<Application>>, Path(id): Path<String>) -> Result<Json<InstanceView>, ApiError> {
    Ok(Json(displayed(&app, app.get(&id).await?)))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameEdit { name: String }

async fn rename_instance(State(app): State<Arc<Application>>, Path(id): Path<String>, payload: Result<Json<NameEdit>, JsonRejection>) -> Result<StatusCode, ApiError> {
    let Json(input) = payload.map_err(|e| ApiError(AppError::Invalid(e.body_text())))?;
    mutation(async move { app.rename_instance(&id, input.name).await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn replace_icon(State(app): State<Arc<Application>>, Path(id): Path<String>, headers: axum::http::HeaderMap, bytes: axum::body::Bytes) -> Result<StatusCode, ApiError> {
    let content_type = headers.get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    let icon = crate::instance::pack_icon::upload(bytes.to_vec(), content_type)
        .map_err(|_| ApiError(AppError::Invalid("Expected a PNG, JPEG or WebP icon (at most 512 KiB) with matching Content-Type".into())))?;
    mutation(async move { app.replace_icon(&id, icon).await }).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn pack_icon(State(app): State<Arc<Application>>, Path(id): Path<String>, headers: axum::http::HeaderMap) -> Result<Response, ApiError> {
    let icon = app.pack_icon(&id).await?.ok_or(ApiError(AppError::NotFound))?;
    let etag = format!("\"{}\"", icon.key);
    if headers.get(axum::http::header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) == Some(etag.as_str()) {
        return Ok((StatusCode::NOT_MODIFIED, [(axum::http::header::ETAG, etag), (axum::http::header::CACHE_CONTROL, "private, no-cache".into())]).into_response());
    }
    Ok(([(axum::http::header::CONTENT_TYPE, icon.mime), (axum::http::header::ETAG, etag),
        (axum::http::header::CACHE_CONTROL, "private, no-cache".into()), (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff".into())], icon.bytes).into_response())
}
async fn runs(State(app): State<Arc<Application>>, Path(id): Path<String>) -> Result<Json<Vec<RunRecord>>, ApiError> { Ok(Json(app.runs(&id).await?)) }
async fn preflight(State(app): State<Arc<Application>>, Path(id): Path<String>) -> Result<Json<crate::instance::preflight::PreflightReport>, ApiError> { Ok(Json(app.preflight(&id).await?)) }
async fn launch_parameters(State(app): State<Arc<Application>>, Path(id): Path<String>) -> Result<Json<crate::instance::jvm_parameters::ParameterView>, ApiError> {
    Ok(Json(app.launch_parameters(&id).await?))
}
async fn update_launch_parameters(State(app): State<Arc<Application>>, Path(id): Path<String>, payload: Result<Json<crate::instance::jvm_parameters::ParameterUpdate>, JsonRejection>) -> Result<Json<crate::instance::jvm_parameters::ParameterView>, ApiError> {
    let Json(input) = payload.map_err(|e| ApiError(AppError::Invalid(e.body_text())))?;
    Ok(Json(mutation(async move {
        app.get(&id).await?;
        let operation = crate::short_operation::ShortOperation::begin(&app, &id, "jvm_config").await?;
        let result = app.update_launch_parameters(&id, crate::instance::jvm_parameters::ParameterChange::Edit(input)).await;
        let outcome = match &result {
            Ok(view) => crate::short_operation::Outcome::succeeded(json!({
                "fields": ["xms", "xmx", "flags"], "field_count": 3, "argument_count": view.rows.len(), "started_game": false,
            })),
            Err(error) => crate::short_operation::Outcome::app_error(error),
        };
        operation.finish(&app, outcome).await;
        result
    }).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArgumentImport { revision: String }
async fn import_launch_parameters(State(app): State<Arc<Application>>, Path(id): Path<String>, payload: Result<Json<ArgumentImport>, JsonRejection>) -> Result<Json<crate::instance::jvm_parameters::ParameterView>, ApiError> {
    let Json(input) = payload.map_err(|e| ApiError(AppError::Invalid(e.body_text())))?;
    Ok(Json(mutation(async move {
        app.get(&id).await?;
        let operation = crate::short_operation::ShortOperation::begin(&app, &id, "jvm_import").await?;
        let result = app.update_launch_parameters(&id, crate::instance::jvm_parameters::ParameterChange::Import { revision: input.revision }).await;
        let outcome = match &result {
            Ok(view) => crate::short_operation::Outcome::succeeded(json!({
                "fields": ["jvm_args"], "field_count": 1, "source_file": "user_jvm_args.txt", "argument_count": view.rows.len(), "started_game": false,
            })),
            Err(error) => crate::short_operation::Outcome::app_error(error),
        };
        operation.finish(&app, outcome).await;
        result
    }).await?))
}

// Mutations continue to completion if the HTTP caller disconnects. Their owned
// task holds the application gate through durable state changes and cleanup.
async fn mutation<T: Send + 'static>(future: impl std::future::Future<Output=Result<T, AppError>> + Send + 'static) -> Result<T, ApiError> {
    tokio::spawn(future).await.map_err(|_| ApiError(AppError::Unavailable))?.map_err(ApiError)
}
async fn register(State(app): State<Arc<Application>>, payload: Result<Json<RegisterInstance>, JsonRejection>) -> Result<(StatusCode, Json<InstanceView>), ApiError> {
    let Json(request) = payload.map_err(|error| ApiError(AppError::Invalid(error.body_text())))?;
    let view_app = app.clone();
    let instance = mutation(async move {
        let instance = app.register(request).await?;
        crate::short_operation::ShortOperation::registered(&app, &instance.metadata.id).await;
        Ok(instance)
    }).await?;
    Ok((StatusCode::CREATED, Json(displayed(&view_app, instance))))
}
async fn start(State(app): State<Arc<Application>>, Path(id): Path<String>, Extension(actor): Extension<Actor>) -> Result<Json<InstanceView>, ApiError> {
    let view_app = app.clone();
    Ok(Json(displayed(&view_app, mutation(async move { app.start(&id, &actor.sub).await }).await?)))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LifecycleRequest { action: String, delay_seconds: u64 }

async fn lifecycle_action(
    State(app): State<Arc<Application>>, Path(id): Path<String>, Extension(actor): Extension<Actor>,
    payload: Result<Json<LifecycleRequest>, JsonRejection>,
) -> Result<impl IntoResponse, ApiError> {
    let Json(input) = payload.map_err(|e| ApiError(AppError::Invalid(e.body_text())))?;
    let operation_id = mutation(async move {
        app.submit_lifecycle_action(&id, &input.action, input.delay_seconds, &actor.sub, false).await
    }).await?;
    Ok((StatusCode::ACCEPTED, Json(json!({"operation_id": operation_id}))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RestartSettingsUpdate { enabled: bool, time: String, delay_seconds: u64 }

async fn restart_settings(State(app): State<Arc<Application>>, Path(id): Path<String>) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(app.restart_settings(&id).await?))
}

async fn update_restart_settings(
    State(app): State<Arc<Application>>, Path(id): Path<String>,
    payload: Result<Json<RestartSettingsUpdate>, JsonRejection>,
) -> Result<impl IntoResponse, ApiError> {
    let Json(input) = payload.map_err(|e| ApiError(AppError::Invalid(e.body_text())))?;
    Ok(Json(mutation(async move {
        app.update_restart_settings(&id, input.enabled, input.time, input.delay_seconds).await
    }).await?))
}

async fn stop(State(app): State<Arc<Application>>, Path(id): Path<String>) -> Result<Json<InstanceView>, ApiError> {
    let view_app = app.clone();
    Ok(Json(displayed(&view_app, mutation(async move { app.stop(&id).await }).await?)))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryConfirmation { confirm_stopped: bool }
async fn recover(State(app): State<Arc<Application>>, Path(id): Path<String>, payload: Result<Json<RecoveryConfirmation>, JsonRejection>) -> Result<Json<InstanceView>, ApiError> {
    let Json(confirmation) = payload.map_err(|error| ApiError(AppError::Invalid(error.body_text())))?;
    if !confirmation.confirm_stopped { return Err(ApiError(AppError::Invalid("Explicit confirm_stopped=true is required".into()))); }
    let view_app = app.clone();
    Ok(Json(displayed(&view_app, mutation(async move {
        match app.get(&id).await {
            Ok(_) => eprintln!("DIAG recover-handler[{id}] get ok"),
            Err(error) => { eprintln!("DIAG recover-handler[{id}] get failed: {error}"); return Err(error); }
        }
        let operation = match crate::short_operation::ExclusiveShortOperation::begin(&app, &id, "instance_recover").await {
            Ok(operation) => { eprintln!("DIAG recover-handler[{id}] begin ok"); operation }
            Err(error) => { eprintln!("DIAG recover-handler[{id}] begin failed: {error}"); return Err(error); }
        };
        let result = app.recover_with_lease(&id, operation.lease()).await;
        let outcome = match &result {
            Ok(_) => crate::short_operation::Outcome::succeeded(json!({"confirm_stopped": true})),
            Err(error) => crate::short_operation::Outcome::app_error(error),
        };
        operation.finish(&app, outcome).await;
        result
    }).await?)))
}

/// Deletion includes the dedicated directory. Explicit false is rejected rather
/// than silently destroying files for an older record-only client.
fn delete_files_default() -> bool { true }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteQuery {
    #[serde(default = "delete_files_default")]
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
