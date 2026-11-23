//! Protected game-message archive, realtime and server-say API.
use crate::{
    api::ApiError,
    application::{AppError, Application},
    auth::{self, Authenticator},
    messages::{self, MessageConfig},
};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, Path, Query, State,
    },
    response::Response,
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub fn router(
    app: Arc<Application>,
    authenticator: Arc<dyn Authenticator>,
    origin: String,
) -> Router {
    let routes = Router::new()
        .route("/api/instances/:id/messages", get(snapshot).post(say))
        .route("/api/instances/:id/messages/runs", get(history))
        .route("/api/instances/:id/messages/runs/:run_id", axum::routing::delete(delete_run))
        .route(
            "/api/instances/:id/messages/config",
            get(config).put(save_config),
        )
        .route("/api/instances/:id/messages/ws", get(upgrade))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .with_state(app);
    auth::protected_router(routes, authenticator, origin)
}
fn storage_error(error: std::io::Error) -> ApiError {
    ApiError(if error.kind() == std::io::ErrorKind::NotFound {
        AppError::NotFound
    } else {
        AppError::Unavailable
    })
}
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageQuery {
    run_id: Option<String>,
    #[serde(default)]
    after: u64,
    limit: Option<usize>,
}
fn validate_query(query: &MessageQuery) -> Result<(), ApiError> {
    if query
        .run_id
        .as_ref()
        .is_some_and(|id| id.len() > 64 || !crate::instance::valid_run_log_id(id))
        || query.limit.is_some_and(|limit| limit == 0 || limit > 100)
    {
        return Err(ApiError(AppError::Invalid(
            "Invalid message run id or limit (1..100)".into(),
        )));
    }
    Ok(())
}
async fn view(
    app: &Application,
    id: &str,
    query: &MessageQuery,
    realtime: bool,
) -> Result<Value, ApiError> {
    validate_query(query)?;
    let instance = app.get(id).await?;
    let status = app.message_status(id).await?;
    if let Some(capture) = app.message_capture(id).await.filter(|capture| {
        (realtime || query.run_id.is_none())
            && query
                .run_id
                .as_ref()
                .is_none_or(|run| run == &capture.run_id)
    }) {
        let batches = capture.snapshot(query.after, query.limit.unwrap_or(50));
        let next_after = batches.last().map_or(query.after, |b| b.sequence);
        let truncated = batches
            .first()
            .is_some_and(|b| b.sequence > query.after.saturating_add(1));
        return Ok(
            json!({"instance_id":id,"run_id":capture.run_id,"batches":batches,"next_after":next_after,"status":status,"truncated":truncated}),
        );
    }
    let current = status["run_id"].as_str().map(str::to_owned);
    let path = instance.metadata.instance_dir;
    let requested = query.run_id.clone();
    let realtime = realtime || query.run_id.is_none();
    let after = query.after;
    let limit = query.limit.unwrap_or(50);
    let (run_id, batches) = tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
        let run_id = match requested.or(current) {
            Some(id) => Some(id),
            None => messages::history(&path)
                .map_err(storage_error)?
                .first()
                .map(|r| r.run_id.clone()),
        };
        let batches = match &run_id {
            Some(id) if after == 0 && realtime => {
                messages::read_tail(&path, id, limit).map_err(storage_error)?
            }
            Some(id) => messages::read_run(&path, id, after, limit).map_err(storage_error)?,
            None => vec![],
        };
        Ok((run_id, batches))
    })
    .await
    .map_err(|_| ApiError(AppError::Unavailable))??;
    let next_after = batches.last().map_or(after, |b| b.sequence);
    let truncated = batches
        .first()
        .is_some_and(|b| b.sequence > after.saturating_add(1));
    Ok(
        json!({"instance_id":id,"run_id":run_id,"batches":batches,"next_after":next_after,"status":status,"truncated":truncated}),
    )
}
async fn snapshot(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    Query(query): Query<MessageQuery>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(view(&app, &id, &query, false).await?))
}
async fn history(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let instance = app.get(&id).await?;
    let status = app.message_status(&id).await?;
    let runs =
        tokio::task::spawn_blocking(move || messages::history(&instance.metadata.instance_dir))
            .await
            .map_err(|_| ApiError(AppError::Unavailable))?
            .map_err(storage_error)?;
    Ok(Json(json!({"runs":runs,"current_run_id":status["run_id"]})))
}
async fn delete_run(
    State(app): State<Arc<Application>>,
    Path((id, run_id)): Path<(String, String)>,
) -> Result<axum::http::StatusCode, ApiError> {
    app.delete_message_run(&id, &run_id).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}
async fn config(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
) -> Result<Json<MessageConfig>, ApiError> {
    let instance = app.get(&id).await?;
    Ok(Json(
        tokio::task::spawn_blocking(move || messages::config(&instance.metadata.instance_dir))
            .await
            .map_err(|_| ApiError(AppError::Unavailable))?
            .map_err(storage_error)?,
    ))
}
async fn save_config(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    Json(config): Json<MessageConfig>,
) -> Result<Json<Value>, ApiError> {
    config
        .validate()
        .map_err(|_| ApiError(AppError::Invalid("Invalid message configuration".into())))?;
    let instance = app.get(&id).await?;
    let result = config.clone();
    tokio::task::spawn_blocking(move || {
        messages::save_config(&instance.metadata.instance_dir, &config)
    })
    .await
    .map_err(|_| ApiError(AppError::Unavailable))?
    .map_err(storage_error)?;
    Ok(Json(json!({"config":result,"effective":"next_run"})))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SayInput {
    message: String,
}
fn say_command(message: &str) -> Result<String, ApiError> {
    if message.trim().is_empty()
        || message.chars().count() > 996
        || message.chars().any(char::is_control)
    {
        return Err(ApiError(AppError::Invalid(
            "Message must contain 1..996 characters and no control characters".into(),
        )));
    }
    // Always prefix say, including when the user starts with '/'. Never execute raw input.
    Ok(format!("say {message}"))
}
async fn say(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    Json(input): Json<SayInput>,
) -> Result<Json<Value>, ApiError> {
    say_command(&input.message)?;
    app.get(&id).await?;
    app.send_message(&id, &input.message).await?;
    // A flushed stdin command is not proof of a broadcast. Only ingest bridge events.
    Ok(Json(json!({"accepted":true})))
}
async fn upgrade(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    Query(query): Query<MessageQuery>,
    axum::Extension(session): axum::Extension<auth::SocketSession>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    validate_query(&query)?;
    app.get(&id).await?;
    Ok(ws.on_upgrade(move |socket| session.guard(stream(socket, app, id, query))))
}
async fn stream(mut socket: WebSocket, app: Arc<Application>, id: String, mut query: MessageQuery) {
    let selected = query.run_id.clone();
    let mut capture = app
        .message_capture(&id)
        .await
        .filter(|c| selected.as_ref().is_none_or(|s| s == &c.run_id));
    // Subscribe before snapshot so a concurrent flush cannot be missed.
    let mut changed = capture.as_ref().map(|c| c.subscribe());
    let mut initial = match view(&app, &id, &query, true).await {
        Ok(v) => v,
        Err(_) => return,
    };
    initial["type"] = json!("snapshot");
    query.after = initial["next_after"].as_u64().unwrap_or(0);
    let mut last_status = initial["status"].clone();
    if !send_frame(&mut socket, initial).await {
        return;
    }
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
    let mut drain_backlog = false;
    loop {
        tokio::select! {
            received=socket.recv()=>match received {Some(Ok(Message::Close(_)))|None|Some(Err(_))=>break,_=>()},
            _=async { if !drain_backlog { match changed.as_mut() {Some(rx)=>{let _=rx.changed().await;},None=>std::future::pending::<()>().await} } }=> {
                drain_backlog = false;
                if let Some(capture)=&capture {
                    let batches=capture.snapshot(query.after,100);
                    if batches.is_empty() {continue;}
                    // The ring can contain 128 batches. Don't strand the last 28
                    // waiting for a new game event after a slow client catches up.
                    drain_backlog = batches.len() == 100;
                    query.after=batches.last().unwrap().sequence;
                    if !send_frame(&mut socket,json!({"type":"messages","instance_id":id,"run_id":capture.run_id,"batches":batches,"next_after":query.after,"status":last_status})).await {break;}
                }
            },
            _=tick.tick()=> {
                let next=app.message_capture(&id).await.filter(|c|selected.as_ref().is_none_or(|s|s==&c.run_id));
                if next.as_ref().map(|c|&c.run_id)!=capture.as_ref().map(|c|&c.run_id) {
                    capture=next; changed=capture.as_ref().map(|c|c.subscribe()); query.after=0;
                    // Only a run transition reads a snapshot; idle polls touch memory only.
                    let mut value=match view(&app,&id,&query,true).await {Ok(v)=>v,Err(_)=>break};
                    value["type"]=json!("snapshot");query.after=value["next_after"].as_u64().unwrap_or(0);
                    last_status=value["status"].clone();
                    if !send_frame(&mut socket,value).await {break;}
                } else {
                    let status=match app.message_status(&id).await {Ok(s)=>s,Err(_)=>break};
                    if status!=last_status {
                        last_status=status;
                        let run_id=capture.as_ref().map(|c|c.run_id.clone()).or(selected.clone());
                        if !send_frame(&mut socket,json!({"type":"messages","instance_id":id,"run_id":run_id,"batches":[],"next_after":query.after,"status":last_status})).await {break;}
                    }
                }
            }
        }
    }
}
async fn send_frame(socket: &mut WebSocket, value: Value) -> bool {
    matches!(
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            socket.send(Message::Text(value.to_string()))
        )
        .await,
        Ok(Ok(()))
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn say_cannot_inject_commands() {
        assert_eq!(say_command("/stop").ok().unwrap(), "say /stop");
        for input in ["", "  ", "hello\nstop", "hello\rstop", "hello\0", "\u{1b}"] {
            assert!(say_command(input).is_err());
        }
        assert!(say_command(&"a".repeat(997)).is_err());
    }
    #[test]
    fn query_is_bounded() {
        assert!(validate_query(&MessageQuery {
            run_id: Some("../../secret".into()),
            ..Default::default()
        })
        .is_err());
        assert!(validate_query(&MessageQuery {
            limit: Some(101),
            ..Default::default()
        })
        .is_err());
    }
}
