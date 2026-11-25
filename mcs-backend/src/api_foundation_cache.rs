//! Bounded inventory and path-free maintenance. Both routes use the same
//! authenticated, same-origin mutation middleware as other system actions.
use crate::foundation_cache::{library_index, ROOT};
use axum::{
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use tokio::sync::watch;
type Error = (StatusCode, Json<Value>);
fn failure(code: StatusCode, key: &str) -> Error {
    (code, Json(json!({"error":key,"message":key})))
}
#[derive(Clone)]
struct CacheApi {
    data_root: PathBuf,
    cache_ready: watch::Receiver<bool>,
}
pub(crate) fn routes(data_root: PathBuf, cache_ready: watch::Receiver<bool>) -> Router {
    Router::new()
        .route("/api/system/foundation-cache", get(browse))
        .route("/api/system/foundation-cache/clear", post(clear))
        .layer(DefaultBodyLimit::max(2048))
        .with_state(CacheApi {
            data_root,
            cache_ready,
        })
}
use axum::extract::Query;
use axum::response::{IntoResponse, Response};
use std::io;
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Page {
    offset: Option<u32>,
    limit: Option<u32>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyQuery {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirm {
    confirm: bool,
}
fn unavailable() -> Error {
    failure(
        StatusCode::SERVICE_UNAVAILABLE,
        "foundation_cache_unavailable",
    )
}
fn map_io(e: io::Error) -> Error {
    if e.kind() == io::ErrorKind::WouldBlock {
        failure(StatusCode::CONFLICT, "foundation_cache_busy")
    } else {
        tracing::warn!(%e,"foundation cache operation failed");
        unavailable()
    }
}
async fn browse(State(s): State<CacheApi>, Query(p): Query<Page>) -> Result<Response, Error> {
    let offset = p.offset.unwrap_or(0);
    let limit = p.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(failure(StatusCode::BAD_REQUEST, "invalid_page_limit"));
    }
    if !*s.cache_ready.borrow() {
        return Err(unavailable());
    }
    let root = s.data_root.join(ROOT);
    tokio::task::spawn_blocking(move || {
        library_index::LibraryIndex::open(&root)?.browse(offset, limit)
    })
    .await
    .map_err(|_| unavailable())?
    .map(|v| {
        (
            [(axum::http::header::CACHE_CONTROL, "private, no-store")],
            Json(v),
        )
            .into_response()
    })
    .map_err(map_io)
}
async fn clear(
    State(s): State<CacheApi>,
    Query(_): Query<EmptyQuery>,
    Json(body): Json<Confirm>,
) -> Result<Json<Value>, Error> {
    if !body.confirm {
        return Err(failure(StatusCode::BAD_REQUEST, "confirmation_required"));
    }
    if !*s.cache_ready.borrow() {
        return Err(unavailable());
    }
    let data = s.data_root;
    let (count, bytes) = tokio::task::spawn_blocking(move || {
        let (_guard, root) = crate::foundation_cache::locked(&data)?;
        library_index::LibraryIndex::open(&root)?.clear()
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(map_io)?;
    Ok(Json(json!({"removed_objects":count,"removed_bytes":bytes})))
}
