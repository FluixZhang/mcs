//! HTTP endpoints for Design 2 version browsing:
//! - `GET /api/server-versions/minecraft?release_only=true&include_historical=false&limit=50&cursor=...`
//! - `GET /api/server-versions/loaders?mc=1.20.4&loader=fabric&release_only=true&limit=50&cursor=...`

use super::service::{CatalogError, ServerVersionCatalogService};
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MinecraftQuery {
    #[serde(default)]
    release_only: Option<String>,
    #[serde(default)]
    include_historical: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoadersQuery {
    #[serde(default)]
    mc: Option<String>,
    #[serde(default)]
    loader: Option<String>,
    #[serde(default)]
    release_only: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    cursor: Option<String>,
}

fn parse_bool_with_default(
    raw: Option<&str>,
    name: &str,
    default: bool,
) -> Result<bool, CatalogError> {
    match raw.map(str::trim) {
        None | Some("") => Ok(default),
        Some("true") | Some("1") => Ok(true),
        Some("false") | Some("0") => Ok(false),
        Some(other) => Err(CatalogError::BadRequest(format!(
            "invalid boolean value for {name}: {other}"
        ))),
    }
}

fn err_response(err: CatalogError) -> Response {
    let (status, code) = match &err {
        CatalogError::BadRequest(_) => (StatusCode::BAD_REQUEST, "invalid_request"),
        CatalogError::McNotFound(_) => (StatusCode::NOT_FOUND, "mc_version_not_found"),
        CatalogError::McReleaseTimeUnknown(_) => {
            (StatusCode::UNPROCESSABLE_ENTITY, "mc_release_time_unknown")
        }
        CatalogError::GenerationExpired(_) => (StatusCode::CONFLICT, "catalog_generation_expired"),
        CatalogError::SelectionStale(_) => (StatusCode::CONFLICT, "selection_stale"),
        CatalogError::Unavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "catalog_unavailable"),
    };
    (
        status,
        Json(json!({
            "error": code,
            "message": err.to_string(),
        })),
    )
        .into_response()
}

pub fn routes(service: Arc<ServerVersionCatalogService>) -> Router {
    Router::new()
        .route("/api/server-versions/minecraft", get(list_minecraft_handler))
        .route("/api/server-versions/loaders", get(list_loaders_handler))
        .with_state(service)
}

async fn list_minecraft_handler(
    State(service): State<Arc<ServerVersionCatalogService>>,
    query: Result<Query<MinecraftQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Query(q) = match query {
        Ok(q) => q,
        Err(e) => return err_response(CatalogError::BadRequest(e.body_text())),
    };
    let release_only = match parse_bool_with_default(q.release_only.as_deref(), "release_only", true) {
        Ok(v) => v,
        Err(e) => return err_response(e),
    };
    let include_historical = match parse_bool_with_default(
        q.include_historical.as_deref(),
        "include_historical",
        false,
    ) {
        Ok(v) => v,
        Err(e) => return err_response(e),
    };
    match service.list_minecraft(
        release_only,
        include_historical,
        q.limit,
        q.cursor.as_deref(),
    ) {
        Ok(page) => (
            [(axum::http::header::CACHE_CONTROL, "private, no-store")],
            Json(page),
        )
            .into_response(),
        Err(e) => err_response(e),
    }
}

async fn list_loaders_handler(
    State(service): State<Arc<ServerVersionCatalogService>>,
    query: Result<Query<LoadersQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Query(q) = match query {
        Ok(q) => q,
        Err(e) => return err_response(CatalogError::BadRequest(e.body_text())),
    };
    let Some(mc) = q.mc.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return err_response(CatalogError::BadRequest(
            "mc query parameter is required".into(),
        ));
    };
    let release_only = match parse_bool_with_default(q.release_only.as_deref(), "release_only", true) {
        Ok(v) => v,
        Err(e) => return err_response(e),
    };
    match service
        .list_loaders(
            mc,
            q.loader.as_deref(),
            release_only,
            q.limit,
            q.cursor.as_deref(),
        )
        .await
    {
        Ok(page) => (
            [(axum::http::header::CACHE_CONTROL, "private, no-store")],
            Json(page),
        )
            .into_response(),
        Err(e) => err_response(e),
    }
}
