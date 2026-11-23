//! Read-only per-instance squaremap recommendation. No world files are consulted.
use super::{ApiError, Application, ModsState};
use crate::catalog::Catalog;
use axum::{
    extract::{Path, RawQuery, State},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use std::sync::Arc;

struct SquaremapState {
    app: Arc<Application>,
    catalog: Catalog,
}

pub(super) fn routes(app: Arc<Application>) -> Router<Arc<ModsState>> {
    let catalog = Catalog::new(app.config_store());
    Router::new()
        .route("/api/instances/:id/mods/squaremap-release", get(release))
        .with_state(Arc::new(SquaremapState { app, catalog }))
}

async fn release(
    State(state): State<Arc<SquaremapState>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    // All compatibility input comes from the instance, never query overrides.
    if query.is_some_and(|q| !q.is_empty()) {
        return crate::catalog::Error::bad("unknown_query_field").into_response();
    }
    let instance = match state.app.get(&id).await {
        Ok(instance) => instance,
        Err(error) => return ApiError::App(error).into_response(),
    };
    match state
        .catalog
        .squaremap_release(&instance.metadata.mc_version, instance.metadata.loader)
        .await
    {
        Ok(mut result) => {
            result["instance_id"] = serde_json::json!(id);
            Json(result).into_response()
        }
        Err(error) => error.into_response(),
    }
}

#[cfg(test)]
mod tests;
