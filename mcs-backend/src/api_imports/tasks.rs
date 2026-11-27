use super::*;

pub(super) fn enrich_metadata_task(mut task: Value) -> Value {
    if let Value::Object(map) = &mut task {
        map.entry("scope".to_string()).or_insert_with(|| json!("system"));
        let status = map.get("status").and_then(Value::as_str).unwrap_or("");
        if status == "running" {
            if let Some(id) = map.get("id").and_then(Value::as_str).map(str::to_owned) {
                map.entry("cancel_url".to_string())
                    .or_insert_with(|| json!(format!("/api/system/server-metadata/sync/{id}/cancel")));
                map.entry("cancel_method".to_string()).or_insert_with(|| json!("POST"));
            }
        }
    }
    task
}

/// Project one job into the task-list snapshot: the per-id shape plus `kind` and
/// `created`. Shared by `/api/tasks`, the initial stream frame and every pushed
/// `task` frame so all three are byte-for-byte the same shape.
pub(super) fn task_snapshot(record: &Record) -> Value {
    let mut snapshot = record.snapshot.clone();
    if let Value::Object(map) = &mut snapshot {
        map.insert("kind".into(), json!(record.kind));
        map.insert("scope".into(), json!("user"));
        map.insert("created".into(), json!(record.created));
        if record.kind == "installation" {
            if let Some(import_id) = map
                .get("import_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
            {
                map.entry("depends_on".to_string())
                    .or_insert_with(|| json!([import_id]));
            }
        }
        let status = map.get("status").and_then(Value::as_str).unwrap_or("");
        if matches!(status, "running" | "blocked") {
            if let Some(id) = map.get("id").and_then(Value::as_str).map(str::to_owned) {
                let cancel_url = match record.kind.as_str() {
                    "import" if !record.in_use => Some(format!("/api/imports/{id}")),
                    "installation" => Some(format!("/api/installations/{id}")),
                    _ => None,
                };
                if let Some(url) = cancel_url {
                    map.insert("cancel_url".into(), json!(url));
                    map.insert("cancel_method".into(), json!("DELETE"));
                }
            }
        }
    }
    snapshot
}

/// Project each job into the task-list snapshot: the same per-id shape plus
/// `kind` and `created`, newest first. Only the calling actor's jobs are shown.
pub(super) fn task_snapshots(jobs: &HashMap<String, Record>, owner: &str) -> Vec<Value> {
    let mut records: Vec<&Record> = jobs.values().filter(|record| record.owner == owner).collect();
    records.sort_by(|left, right| {
        right
            .created
            .cmp(&left.created)
            .then_with(|| {
                right
                    .snapshot
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .cmp(left.snapshot.get("id").and_then(Value::as_str).unwrap_or(""))
            })
    });
    records.into_iter().map(task_snapshot).collect()
}

/// `GET /api/tasks`: every retained job owned by the caller, newest first, with
/// `kind` and `created` added to the same snapshot shape the per-id routes use.
pub(super) async fn list_tasks(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
) -> ApiResult<Json<Value>> {
    let tasks = state.actor_snapshot(&actor.sub).map_err(unavailable)?;
    Ok(Json(json!({ "tasks": tasks })))
}

/// `GET /api/tasks/stream`: actor-scoped WebSocket live updates. The first frame
/// is a `snapshot` of every retained job owned by the caller (identical to the
/// `/api/tasks` body); afterwards `task` frames carry each changed job and
/// `removed` frames announce swept/evicted jobs. Changes are coalesced per
/// flush (~5 frames/second) so a fast extraction cannot flood the socket.
pub(super) async fn tasks_stream(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    axum::Extension(session): axum::Extension<auth::SocketSession>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| session.guard(stream_tasks(socket, state, actor.sub)))
}

async fn stream_tasks(mut socket: WebSocket, state: Arc<Coordinator>, owner: String) {
    // Subscribe before snapshotting so no event between the two is lost; a
    // duplicate frame is harmless because every frame is a full snapshot.
    let mut receiver = state.subscribe(&owner);
    let mut system_receiver = state.app.server_metadata_tasks().subscribe();
    let mut hub_receiver = state.app.system_tasks().subscribe();
    let initial = match state.actor_snapshot(&owner) {
        Ok(tasks) => tasks,
        Err(_) => return,
    };
    let snapshot = json!({"type": "snapshot", "tasks": initial});
    if socket.send(Message::Text(snapshot.to_string())).await.is_err() {
        return;
    }
    // Coalesce per job: only the newest snapshot of each job is kept, and the
    // outbox is flushed at most once per [`STREAM_FLUSH`].
    let mut pending: HashMap<String, Value> = HashMap::new();
    let mut removed: Vec<String> = Vec::new();
    let mut dirty = false;
    let mut ticker = tokio::time::interval(STREAM_FLUSH);
    // Do not burst-flush missed ticks after an idle period: skip them so the
    // 5 frames/second cap is never exceeded.
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // nginx closes an upstream WebSocket after 60s without upstream traffic.
    // Keep an idle task drawer connected without a fake application-level update.
    let period = Duration::from_secs(20);
    let mut heartbeat = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let mut outbox: Vec<Message> = Vec::new();
        tokio::select! {
            _ = heartbeat.tick() => outbox.push(Message::Ping(Vec::new())),
            incoming = socket.recv() => match incoming {
                // A clean close or a dropped client ends the stream.
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                _ => {}
            },
            event = receiver.recv() => match event {
                Ok(value) => match value.get("type").and_then(Value::as_str) {
                    Some("task") => {
                        if let Some(task) = value.get("task") {
                            if let Some(id) = task.get("id").and_then(Value::as_str) {
                                pending.insert(id.to_string(), task.clone());
                                dirty = true;
                            }
                        }
                    }
                    Some("removed") => {
                        if let Some(id) = value.get("id").and_then(Value::as_str) {
                            pending.remove(id);
                            removed.push(id.to_string());
                            dirty = true;
                        }
                    }
                    _ => {}
                },
                // Too far behind: drop the backlog and resynchronize.
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    pending.clear();
                    removed.clear();
                    dirty = false;
                    match state.actor_snapshot(&owner) {
                        Ok(tasks) => outbox.push(Message::Text(
                            json!({"type": "snapshot", "tasks": tasks}).to_string(),
                        )),
                        Err(_) => break,
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            sys_event = system_receiver.recv() => match sys_event {
                Ok(value) => match value.get("type").and_then(Value::as_str) {
                    Some("task") => {
                        if let Some(task) = value.get("task") {
                            let enriched = enrich_metadata_task(task.clone());
                            if let Some(id) = enriched.get("id").and_then(Value::as_str) {
                                pending.insert(id.to_string(), enriched);
                                dirty = true;
                            }
                        }
                    }
                    Some("removed") => {
                        if let Some(id) = value.get("id").and_then(Value::as_str) {
                            pending.remove(id);
                            removed.push(id.to_string());
                            dirty = true;
                        }
                    }
                    _ => {}
                },
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    pending.clear();
                    removed.clear();
                    dirty = false;
                    match state.actor_snapshot(&owner) {
                        Ok(tasks) => outbox.push(Message::Text(
                            json!({"type": "snapshot", "tasks": tasks}).to_string(),
                        )),
                        Err(_) => break,
                    }
                }
                Err(broadcast::error::RecvError::Closed) => {}
            },
            hub_event = hub_receiver.recv() => match hub_event {
                Ok(value) => match value.get("type").and_then(Value::as_str) {
                    Some("task") => {
                        if let Some(task) = value.get("task") {
                            if let Some(id) = task.get("id").and_then(Value::as_str) {
                                pending.insert(id.to_string(), task.clone());
                                dirty = true;
                            }
                        }
                    }
                    Some("removed") => {
                        if let Some(id) = value.get("id").and_then(Value::as_str) {
                            pending.remove(id);
                            removed.push(id.to_string());
                            dirty = true;
                        }
                    }
                    _ => {}
                },
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    pending.clear();
                    removed.clear();
                    dirty = false;
                    match state.actor_snapshot(&owner) {
                        Ok(tasks) => outbox.push(Message::Text(
                            json!({"type": "snapshot", "tasks": tasks}).to_string(),
                        )),
                        Err(_) => break,
                    }
                }
                Err(broadcast::error::RecvError::Closed) => {}
            },
            _ = ticker.tick(), if dirty => {
                dirty = false;
                for id in removed.drain(..) {
                    outbox.push(Message::Text(json!({"type": "removed", "id": id}).to_string()));
                }
                for task in pending.drain().map(|(_, task)| task) {
                    outbox.push(Message::Text(json!({"type": "task", "task": task}).to_string()));
                }
            }
        }
        // Sends happen only after the jobs mutex has been released and outside
        // the `select!` borrow of the socket.
        for message in outbox {
            if socket.send(message).await.is_err() {
                return;
            }
        }
    }
    let _ = socket.send(Message::Close(None)).await;
}
