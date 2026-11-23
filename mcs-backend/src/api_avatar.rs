//! Authenticated, instance-scoped avatars. Never accept a name, URL, or skin
//! from the caller. Check live membership even on a disk cache hit.
mod cache;
mod mojang;
#[cfg(test)]
mod tests;

use crate::{api::ApiError, application::Application, bridge::TelemetrySnapshot};
use axum::{
    extract::{Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Extension, Router,
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};

const PIXELS: usize = 8 * 8 * 3;
#[derive(Clone, Debug, PartialEq, Eq)]
enum Failure {
    Missing,
    Unavailable,
}

type Avatar = Result<[u8; PIXELS], Failure>;

// Canonicalize only the compact and standard hyphenated UUID forms.
fn uuid(raw: &str) -> Option<String> {
    if !matches!(raw.len(), 32 | 36) {
        return None;
    }
    let mut id = String::with_capacity(32);
    for (i, b) in raw.bytes().enumerate() {
        if raw.len() == 36 && matches!(i, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return None;
            }
        } else if b.is_ascii_hexdigit() {
            id.push(char::from(b.to_ascii_lowercase()));
        } else {
            return None;
        }
    }
    Some(id)
}
fn permitted(snapshot: Option<&TelemetrySnapshot>, id: &str) -> bool {
    snapshot
        .filter(|s| !s.stale)
        .and_then(|s| s.data["players"].as_array())
        .is_some_and(|p| {
            p.iter()
                .any(|p| p["uuid"].as_str().and_then(uuid).as_deref() == Some(id))
        })
}
struct Limits {
    slots: [AsyncMutex<()>; 256],
    pending: Semaphore,
    fetching: Semaphore,
    starts: Mutex<VecDeque<Instant>>,
    client: reqwest::Client,
}
impl Limits {
    fn admit(&self, now: Instant) -> bool {
        let mut starts = self.starts.lock().unwrap();
        while starts
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
        {
            starts.pop_front();
        }
        if starts.len() >= 60 {
            return false;
        }
        starts.push_back(now);
        true
    }
}
pub(crate) fn routes() -> Router<Arc<Application>> {
    let limits = limits();
    Router::new()
        .route("/api/instances/:id/players/:uuid/avatar", get(get_avatar))
        .layer(Extension(Arc::new(limits)))
        .layer(axum::middleware::map_response(
            |mut response: Response| async move {
                // A 404 (not currently online) is just as private and transient as a hit.
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, "private, no-store".parse().unwrap());
                response
            },
        ))
}
fn limits() -> Limits {
    Limits {
        slots: std::array::from_fn(|_| AsyncMutex::new(())),
        pending: Semaphore::new(64),
        fetching: Semaphore::new(6),
        starts: Default::default(),
        client: reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(4))
            .build()
            .expect("avatar TLS client"),
    }
}
async fn get_avatar(
    State(app): State<Arc<Application>>,
    Extension(limits): Extension<Arc<Limits>>,
    Path((instance, raw)): Path<(String, String)>,
) -> Response {
    let Some(id) = uuid(&raw) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(_pending) = limits.pending.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let instance_dir = match app.get(&instance).await {
        Ok(v) => v.metadata.instance_dir,
        Err(e) => return ApiError(e).into_response(),
    };
    match app.bridge_telemetry(&instance).await {
        Ok(s) if permitted(s.as_ref(), &id) => (),
        Ok(_) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return ApiError(e).into_response(),
    }
    let work = cached(
        &limits,
        instance_dir,
        &id,
        mojang::fetch(&limits.client, &id),
    );
    match tokio::time::timeout(Duration::from_secs(12), work).await {
        Ok(Ok(value)) => response(value),
        Ok(Err(status)) => status.into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn cached(
    limits: &Limits,
    root: std::path::PathBuf,
    id: &str,
    fetch: impl std::future::Future<Output = Avatar>,
) -> Result<Avatar, StatusCode> {
    let slot = cache::slot(id);
    let _guard = limits.slots[slot as usize].lock().await;
    // Pin cache directory before network work. A deleted/recreated instance
    // cannot receive a late result belonging to the old directory.
    let key = id.to_owned();
    let (dir, hit) = tokio::task::spawn_blocking(move || {
        let dir = cache::open(&root)?;
        let hit = cache::load(&dir, slot, &key)?;
        Ok::<_, std::io::Error>((dir, hit))
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if let Some(value) = hit {
        return Ok(value);
    }
    let _permit = limits.fetching.acquire().await.unwrap();
    if !limits.admit(Instant::now()) {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let result = fetch.await;
    let key = id.to_owned();
    tokio::task::spawn_blocking(move || cache::save(&dir, slot, &key, &result).map(|()| result))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}
fn response(avatar: Avatar) -> Response {
    match avatar {
        Ok(rgb) => match mojang::encode(&rgb) {
            Ok(png) => (
                [
                    (header::CONTENT_TYPE, "image/png"),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                png,
            )
                .into_response(),
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
        Err(Failure::Missing) => StatusCode::NOT_FOUND.into_response(),
        Err(Failure::Unavailable) => StatusCode::BAD_GATEWAY.into_response(),
    }
}
