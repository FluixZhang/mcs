//! All clients with the same subject and selection share a serialized snapshot.
//! Idle probes only read the shared revision counter. Occasional rebuilds also
//! observe executor capabilities and icon files which aren't persisted in SQLite.
use super::*;
use axum::{
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    http::{header, HeaderMap},
};
use std::{
    collections::HashMap,
    sync::{Mutex, Weak},
    time::{Duration, Instant},
};

type Key = (String, Option<String>);
type View = tokio::sync::Mutex<Option<Cached>>;
struct Cached {
    revision: u64,
    at: Instant,
    frame: Arc<String>,
}
#[derive(Default)]
struct Hub(Mutex<HashMap<Key, Weak<View>>>);
impl Hub {
    fn view(&self, key: &Key) -> Arc<View> {
        let mut views = self.0.lock().unwrap();
        views.retain(|_, view| view.strong_count() != 0);
        if let Some(view) = views.get(key).and_then(Weak::upgrade) {
            return view;
        }
        let view = Arc::new(View::default());
        views.insert(key.clone(), Arc::downgrade(&view));
        view
    }
}

pub(super) fn routes(auth: Arc<dyn Authenticator>) -> Router<Arc<Application>> {
    Router::new()
        .route("/api/workspace/snapshot", get(snapshot))
        .route("/api/workspace/stream", get(stream))
        .layer(Extension(Arc::new(Hub::default())))
        .layer(Extension(auth))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    instance_id: Option<String>,
}

async fn frame(
    app: &Application,
    key: &Key,
    view: &View,
    fresh: bool,
) -> Result<Arc<String>, ApiError> {
    let mut slot = view.lock().await;
    let revision = app.workspace_revision();
    if !fresh {
        if let Some(v) = slot
            .as_ref()
            .filter(|v| v.revision == revision && v.at.elapsed() < Duration::from_secs(5))
        {
            return Ok(v.frame.clone());
        }
    }
    let rows = app.workspace_rows(key.0.clone(), key.1.clone()).await?;
    let instances: Vec<_> = rows
        .instances
        .into_iter()
        .map(|i| displayed(app, i))
        .collect();
    // Instance metadata has HashMaps (launch env, modpack hashes). A new
    // decode may enumerate them differently; do not emit phantom changes.
    let mut value = json!({
        "instances": instances,
        "selected_instance_id": rows.selected_instance_id,
        "global_activity": rows.global_activity,
        "instance_activity": rows.instance_activity,
        "recent_operations": rows.recent_operations,
        "lifecycle_operation": rows.lifecycle_operation,
    });
    value.sort_all_objects();
    let serialized = value.to_string();
    let frame = slot
        .as_ref()
        .filter(|v| *v.frame == serialized)
        .map(|v| v.frame.clone())
        .unwrap_or_else(|| Arc::new(serialized));
    *slot = Some(Cached {
        revision,
        at: Instant::now(),
        frame: frame.clone(),
    });
    Ok(frame)
}
async fn snapshot(
    State(app): State<Arc<Application>>,
    Extension(hub): Extension<Arc<Hub>>,
    Extension(actor): Extension<Actor>,
    Query(q): Query<Selection>,
) -> Result<Response, ApiError> {
    let key = (actor.sub, q.instance_id);
    let view = hub.view(&key);
    let data = frame(&app, &key, &view, true).await?;
    Ok((
        [
            (header::CACHE_CONTROL, "private, no-store"),
            (header::CONTENT_TYPE, "application/json"),
        ],
        (*data).clone(),
    )
        .into_response())
}
async fn stream(
    State(app): State<Arc<Application>>,
    Extension(hub): Extension<Arc<Hub>>,
    Extension(auth): Extension<Arc<dyn Authenticator>>,
    Extension(actor): Extension<Actor>,
    Query(q): Query<Selection>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, auth::AuthError> {
    let token = auth::session_cookie(&headers)?;
    let key = (actor.sub, q.instance_id);
    let view = hub.view(&key);
    Ok(ws
        .max_message_size(4096)
        .max_frame_size(4096)
        .on_upgrade(move |socket| serve(socket, app, key, view, auth, token)))
}
async fn serve(
    mut socket: WebSocket,
    app: Arc<Application>,
    key: Key,
    view: Arc<View>,
    auth: Arc<dyn Authenticator>,
    token: String,
) {
    let mut last = None;
    let mut tick = tokio::time::interval(Duration::from_millis(750));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut heartbeat = Instant::now();
    let mut awaiting_pong = false;
    loop {
        tokio::select! {
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Pong(_))) => { awaiting_pong = false; continue; },
                Some(Ok(Message::Ping(_))) => continue,
                _ => break,
            },
            _ = tick.tick() => {}
        }
        let Ok(data) = frame(&app, &key, &view, last.is_none()).await else {
            break;
        };
        let changed = !last
            .as_ref()
            .is_some_and(|prev| Arc::ptr_eq(prev, &data) || prev == &data);
        let ping = heartbeat.elapsed() >= Duration::from_secs(20);
        if !changed && !ping {
            continue;
        }
        // Cookie revocation/expiry applies to open sockets too. Never use the
        // actor-scoped frame cache as authorization for any individual session.
        if !auth
            .authenticate(&token)
            .await
            .is_ok_and(|actor| actor.sub == key.0)
        {
            let _ = send(
                &mut socket,
                Message::Close(Some(axum::extract::ws::CloseFrame {
                    code: axum::extract::ws::close_code::POLICY,
                    reason: "session unavailable".into(),
                })),
            )
            .await;
            break;
        }
        if ping {
            if awaiting_pong || !send(&mut socket, Message::Ping(vec![])).await {
                break;
            }
            awaiting_pong = true;
            heartbeat = Instant::now();
        }
        if changed {
            if !send(&mut socket, Message::Text((*data).clone())).await {
                break;
            }
            last = Some(data);
        }
    }
}

async fn send(socket: &mut WebSocket, message: Message) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_secs(5), socket.send(message)).await,
        Ok(Ok(()))
    )
}
