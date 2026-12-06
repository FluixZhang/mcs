//! Authenticated instance-file transport. Writes are drained after disconnection;
//! network upload staging never holds the application lifecycle gate.
use crate::{
    application::{AppError, Application},
    auth::{self, Actor, Authenticator},
    instance::InstanceState,
    instance_files::{self as fs, Error, Root},
};
use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs::File,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Semaphore,
};
mod history;
mod transfer;
mod world;
static SEARCH: Semaphore = Semaphore::const_new(2);
static READ: Semaphore = Semaphore::const_new(8);
static NBT: Semaphore = Semaphore::const_new(2);
static MUTATION: Semaphore = Semaphore::const_new(8);
static DOWNLOAD: Semaphore = Semaphore::const_new(8);
static UPLOAD: std::sync::LazyLock<Arc<Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(Semaphore::new(2)));

/// Dropping a disconnected upload drains any already-dispatched disk write
/// before closing its anonymous staging FD and releasing upload capacity.
struct UploadStage {
    file: Option<tokio::fs::File>,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
}
impl Drop for UploadStage {
    fn drop(&mut self) {
        if let Some(mut file) = self.file.take() {
            let permit = self.permit.take();
            tokio::spawn(async move {
                let _ = file.flush().await;
                drop(file.into_std().await);
                drop(permit);
            });
        }
    }
}
impl From<AppError> for Error {
    fn from(e: AppError) -> Self {
        match e {
            AppError::NotFound => Error(404, "实例不存在"),
            AppError::Conflict(_) => Error(409, "实例状态冲突，请刷新或停止实例"),
            _ => Error(503, "实例暂不可用"),
        }
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        reply(
            (
                StatusCode::from_u16(self.0).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                Json(json!({"error":format!("file_{}",self.0),"message":self.1})),
            )
                .into_response(),
        )
    }
}
fn reply(mut r: Response) -> Response {
    r.headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    r.headers_mut()
        .insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    r
}
fn value(v: Value) -> Response {
    reply(Json(v).into_response())
}
pub fn router(
    app: Arc<Application>,
    authenticator: Arc<dyn Authenticator>,
    origin: String,
) -> Router {
    let r = Router::new()
        .merge(world::routes())
        .route("/api/instances/:id/files", get(list))
        .route("/api/instances/:id/files/text", get(text::<false>).put(edit))
        .route("/api/instances/:id/files/download", get(download))
        .route("/api/instances/:id/files/image", get(image))
        .route("/api/instances/:id/files/nbt", get(nbt::<false>).put(edit_nbt::<false>))
        .route("/api/instances/:id/world/nbt", get(nbt::<true>).put(edit_nbt::<true>))
        .route("/api/instances/:id/world/text", get(text::<true>).put(edit_world_text))
        .route("/api/instances/:id/files/search", post(search))
        .route("/api/instances/:id/files/create", post(create))
        .route("/api/instances/:id/files/delete", post(delete))
        .route("/api/instances/:id/files/move", post(move_file))
        .route("/api/instances/:id/files/transfer/preflight", post(transfer::preflight))
        .route("/api/instances/:id/files/transfer", post(transfer::execute))
        .layer(DefaultBodyLimit::max(6 * 1024 * 1024))
        .route(
            "/api/instances/:id/files/upload",
            post(upload).layer(DefaultBodyLimit::max(fs::UPLOAD_LIMIT as usize + 65536)),
        )
        .with_state(app);
    // Cover extractor/auth/method errors as well as successful handler responses.
    auth::protected_router(r, authenticator, origin).layer(axum::middleware::from_fn(
        |request: axum::extract::Request, next: axum::middleware::Next| async move {
            reply(next.run(request).await)
        },
    ))
}
#[derive(Deserialize, Default)]
struct Location {
    #[serde(default)]
    path: String,
    #[serde(default)]
    expected_revision: String,
}
async fn context(app: &Application, id: &str) -> Result<(Root, bool), Error> {
    let i = app.get(id).await?;
    let stopped = i.metadata.state == InstanceState::Stopped
        && i.metadata.pid.is_none()
        && !i.recovery_required
        && !app.syncing_mod_info(id);
    let root = Root::new(app.pin_mod_write_instance(id).await?)?.scoped(id, &i.metadata.created_at);
    Ok((root, stopped))
}
async fn list(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    Query(q): Query<Location>,
) -> Result<Response, Error> {
    let permit = READ.try_acquire().map_err(|_| Error(429, "读取繁忙"))?;
    let (r, s) = context(&app, &id).await?;
    let v = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        r.list(&q.path, s)
    })
    .await
    .map_err(|_| Error(503, "读取失败"))??;
    Ok(value(v))
}
async fn text<const WORLD: bool>(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    Query(q): Query<Location>,
) -> Result<Response, Error> {
    let permit = READ.try_acquire().map_err(|_| Error(429, "读取繁忙"))?;
    let (r, s) = context(&app, &id).await?;
    let v = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if WORLD { r.authorize_editor(&q.path, true)?; }
        if !q.expected_revision.is_empty() { r.check(&q.path, &q.expected_revision, false)?; }
        let (content, rev) = r.text(&q.path)?;
        let edit_error = r.editor_source(&q.path, WORLD).err();
        let editable = s && edit_error.is_none() && fs::newline(&content) != "mixed";
        let reason = if WORLD { None } else { fs::readonly_reason(&q.path) }
            .or(edit_error.map(|e| e.1)).unwrap_or(if editable { "" } else { "混合换行或实例未停止，仅可查看" });
        if !q.expected_revision.is_empty() { r.check(&q.path, &q.expected_revision, false)?; }
        Ok::<_, Error>(json!({"path":q.path,"bom":content.starts_with('\u{feff}'),"newline":fs::newline(&content),
            "content":content,"revision":rev,"encoding":"utf-8","editable":editable,
            "reason":reason,"truncated":false}))
    }).await.map_err(|_| Error(503, "读取失败"))??;
    Ok(value(v))
}
async fn image(
    State(app): State<Arc<Application>>, Path(id): Path<String>, Query(q): Query<Location>,
) -> Result<Response, Error> {
    let permit = READ.try_acquire().map_err(|_| Error(429, "读取繁忙"))?;
    let (root, _) = context(&app, &id).await?;
    let (bytes, mime) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if !q.expected_revision.is_empty() { root.check(&q.path, &q.expected_revision, false)?; }
        let result = root.image(&q.path)?;
        if !q.expected_revision.is_empty() { root.check(&q.path, &q.expected_revision, false)?; }
        Ok::<_, Error>(result)
    }).await.map_err(|_| Error(503, "图片读取失败"))??;
    let mut response = reply(bytes.into_response());
    response.headers_mut().insert(header::CONTENT_TYPE, mime.parse().unwrap());
    response.headers_mut().insert(header::CONTENT_DISPOSITION, "inline".parse().unwrap());
    response.headers_mut().insert(header::CONTENT_SECURITY_POLICY, "default-src 'none'; sandbox".parse().unwrap());
    response.headers_mut().insert("cross-origin-resource-policy", "same-origin".parse().unwrap());
    Ok(response)
}

async fn nbt<const WORLD: bool>(
    State(app): State<Arc<Application>>, Path(id): Path<String>, Query(q): Query<fs::nbt::Query>,
) -> Result<Response, Error> {
    let permit = NBT.try_acquire().map_err(|_| Error(429, "NBT 读取繁忙，请稍后重试"))?;
    let (root, stopped) = context(&app, &id).await?;
    let cancel = Arc::new(AtomicBool::new(false));
    let _cancel = Cancel(Arc::clone(&cancel));
    // Cancellation never releases capacity while a blocking read is still running.
    let worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if WORLD { root.authorize_editor(&q.path, true)?; }
        let mut result = root.nbt(&q, &cancel, Instant::now())?;
        let editable = stopped && match result["kind"].as_str() {
            Some("nbt") => {
                if let Some(ext_path) = fs::nbt::external_chunk_path(&q.path, &result["metadata"]["chunk"]) {
                    root.editor_source(&ext_path, WORLD)
                        .and_then(|f| Ok(f.metadata()?.len() <= fs::NBT_BACKUP_LIMIT))
                        .unwrap_or(false)
                } else {
                    result["size"].as_u64().is_some_and(|s| s <= fs::NBT_BACKUP_LIMIT)
                        && root.editor_source(&q.path, WORLD).is_ok()
                }
            }
            Some("region") => {
                result["size"].as_u64().is_some_and(|s| s <= fs::NBT_BACKUP_LIMIT)
                    && root.editor_source(&q.path, WORLD).is_ok()
            }
            _ => false,
        };
        result["editable"] = json!(editable);
        Ok::<_, Error>(result)
    });
    let result = tokio::time::timeout(Duration::from_secs(4), worker).await
        .map_err(|_| Error(408, "NBT 读取超时，请稍后手动重试"))?
        .map_err(|_| Error(503, "NBT 读取失败"))??;
    Ok(value(result))
}

async fn download(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    Query(q): Query<Location>,
) -> Result<Response, Error> {
    let permit = DOWNLOAD.try_acquire().map_err(|_| Error(429, "下载繁忙"))?;
    let (r, _) = context(&app, &id).await?;
    let f = r.open(&q.path)?;
    let m = f.metadata()?;
    if !m.is_file() {
        return Err(Error(415, "只允许下载普通文件"));
    }
    let size = m.len();
    let stream = futures_util::stream::try_unfold(
        (tokio::fs::File::from_std(f), size, permit),
        |(mut f, left, permit)| async move {
            if left == 0 {
                return Ok::<_, std::io::Error>(None);
            }
            let mut b = vec![0u8; 65536.min(left as usize)];
            let n = f.read(&mut b).await?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "file changed",
                ));
            }
            b.truncate(n);
            Ok(Some((b, (f, left - n as u64, permit))))
        },
    );
    // ASCII fallback only: no path, quotes, control bytes, or header injection.
    let filename: String = q
        .path
        .rsplit('/')
        .next()
        .unwrap_or("download")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(180)
        .collect();
    let mut response = Body::from_stream(stream).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        "application/octet-stream".parse().unwrap(),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        format!(
            "attachment; filename=\"{}\"; filename*=UTF-8''{}",
            filename,
            q.path
                .rsplit('/')
                .next()
                .unwrap_or("download")
                .as_bytes()
                .iter()
                .map(|b| format!("%{b:02X}"))
                .collect::<String>()
        )
        .parse()
        .map_err(|_| Error(400, "文件名不合法"))?,
    );
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, size.into());
    Ok(reply(response))
}
#[derive(Deserialize, Default)]
struct Change {
    #[serde(skip)]
    nbt: Option<fs::nbt::Edit>,
    path: String,
    #[serde(default)]
    expected_revision: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    destination: String,
    #[serde(default)]
    destination_revision: String,
    #[serde(default)]
    confirmed: bool,
}
async fn mutate(
    app: Arc<Application>,
    id: String,
    actor: Actor,
    c: Change,
    kind: &'static str,
    stage: Option<(File, tokio::sync::OwnedSemaphorePermit)>,
    pinned: Option<File>,
) -> Result<Response, Error> {
    // Owned task keeps gate + pinned descriptors until writes/audit complete, even
    // when the awaiting HTTP task is cancelled. Never contains network reads.
    let permit = MUTATION.try_acquire().map_err(|_| Error(429, "写入繁忙"))?;
    tokio::spawn(async move {
        let _mutation_permit = permit;
        let (stage, _upload_permit) = match stage {
            Some((file, permit)) => (Some(file), Some(permit)),
            None => (None, None),
        };
        let pin = match pinned {
            Some(pin) => pin,
            None => app.pin_mod_write_instance(&id).await?,
        };
        let app_ref = &app;
        let id_ref = &id;
        let pin_ref = &pin;
        app.mod_files_write(&id, &pin, |instance| async move {
            let app = app_ref;
            let id = id_ref;
            let pin = pin_ref;
            let operation_kind = match kind {
                "edit" | "world_text" | "files_nbt" | "world_nbt" => "file_edit", "create" => "file_create", "upload" => "file_upload",
                "delete" => "file_delete", "move" => "file_move", _ => return Err(Error(400, "未知操作")),
            };
            let short = crate::short_operation::ShortOperation::begin(app, id, operation_kind).await?;
            let mut summary = history::summary(kind, Some(&c.path), (kind == "move").then_some(c.destination.as_str()), 1);
            summary["bytes"] = json!(if matches!(kind, "edit" | "world_text" | "upload") {
                Some(stage.as_ref().and_then(|f| f.metadata().ok()).map_or(c.content.len() as u64, |m| m.len()))
            } else { None });
            let mut committed_outcome = None;
            let result: Result<Response, Error> = async {
            fs::valid(&c.path)?;
            if c.expected_revision.is_empty() {
                return Err(Error(428, "需要revision"));
            }
            if matches!(kind, "delete" | "move") && !c.confirmed {
                return Err(Error(400, "需要明确确认"));
            }
            let root = Root::new(pin.try_clone()?)?.scoped(id, &instance.metadata.created_at);
            if matches!(kind, "edit" | "world_text" | "world_nbt" | "files_nbt") {
                if c.expected_revision.len() > 128 { return Err(Error(400, "revision无效")); }
                if instance.metadata.state != InstanceState::Stopped { return Err(Error(409, "编辑前请先停止实例")); }
                let reserve = if let Some(edit) = c.nbt.as_ref() {
                    let size = root.nbt_edit_backup_reserve(edit, kind == "world_nbt")?;
                    if size > fs::NBT_BACKUP_LIMIT { return Err(Error(413, "NBT 文件超过编辑备份限额")); }
                    size
                } else { fs::TEXT_LIMIT };
                app.check_file_backup_budget(reserve).await?;
            }
            let operation = crate::operation_id("files");
            let bytes = match &stage {
                Some(file) => Some(file.metadata()?.len()),
                None if c.nbt.is_some() => None, // encoded replacement size not known before commit
                None => Some(c.content.len() as u64),
            };
            let detail = json!({
                "unified_operation_id": short.id(),
                "operation_id": operation, "actor": actor.sub,
                "path": c.path, "destination": summary["destination"],
                "operation": kind, "old_revision": c.expected_revision, "bytes": bytes,
            });
            app.record_mod_event(id, "file_intent", &history::message(kind, "started"), None, detail.clone()).await?;
            let result = tokio::task::spawn_blocking(move || {
                let mut stage = stage;
                match kind {
                    "files_nbt" | "world_nbt" => {
                        let _permit = NBT.try_acquire().map_err(|_| Error(429, "NBT 编辑繁忙"))?;
                        root.edit_nbt(c.nbt.as_ref().ok_or(Error(400, "缺少 NBT 编辑参数"))?, kind == "world_nbt")
                    }
                    "world_text" => root.edit_world_text(&c.path, &c.expected_revision, &c.content),
                    "edit" => root.edit(&c.path, &c.expected_revision, &c.content),
                    "create" => {
                        if !matches!(c.kind.as_str(), "file" | "directory") {
                            return Err(Error(400, "kind必须为file或directory"));
                        }
                        root.create(&c.path, &c.expected_revision, c.kind == "directory", None)
                    }
                    "upload" => root.create(&c.path, &c.expected_revision, false, stage.as_mut()),
                    "delete" => root.delete(&c.path, &c.expected_revision).map(|_| String::new()),
                    "move" => root.move_file(&c.path, &c.destination, &c.expected_revision, &c.destination_revision),
                    _ => Err(Error(400, "未知操作")),
                }
            }).await.map_err(|_| Error(503, "操作结果未知，请刷新核对"))?;
            let uncertain = result.as_ref().err().is_some_and(|e| e.0 == 202);
            let mut finished = detail;
            finished["result"] = json!(if result.is_ok() {
                "committed"
            } else if uncertain {
                "committed_unknown"
            } else {
                "failed"
            });
            if let Ok(revision) = &result {
                finished["new_revision"] = json!(revision);
            }
            let state = if result.is_ok() { "committed" } else if uncertain { "committed_unknown" } else if result.as_ref().err().is_some_and(|e| e.0 >= 500) { "outcome_unknown" } else { "failed" };
            summary["message"] = json!(history::message(kind, state));
            if let Err(error) = &result { summary["reason"] = json!(error.1); }
            finished["summary"] = summary.clone();
            let audit = app.record_mod_event(id, "file_result", &history::message(kind, state), None, finished).await;
            let outcome = if uncertain { crate::short_operation::Outcome::committed_unknown() }
                else if result.is_ok() { crate::short_operation::Outcome::succeeded(json!({"committed": true})) }
                else { crate::short_operation::Outcome::http_error(result.as_ref().unwrap_err().0) };
            let outcome = outcome.summary(summary.clone());
            committed_outcome = Some(if audit.is_err() { outcome.warning("audit_pending") } else { outcome });
            // After a filesystem commit, never invite blind retry by reporting
            // an ordinary uncommitted failure. Keep the pre-intent for operators.
            if uncertain {
                return Ok(reply((StatusCode::ACCEPTED, Json(json!({
                    "revision": null, "operation_id": operation, "committed": true,
                    "requires_reload": true, "durability_warning": true,
                    "audit_pending": audit.is_err(),
                }))).into_response()));
            }
            let revision = result?;
            Ok(value(json!({
                "revision": revision, "operation_id": operation, "audit_pending": audit.is_err(),
            })))
            }.await;
            let outcome = committed_outcome.unwrap_or_else(|| {
                summary["message"] = json!(history::message(kind, if result.as_ref().err().is_some_and(|e| e.0 >= 500) { "outcome_unknown" } else { "failed" }));
                match &result {
                    Ok(_) => crate::short_operation::Outcome::succeeded(json!({})).summary(summary.clone()),
                    Err(error) => {
                        summary["reason"] = json!(error.1);
                        crate::short_operation::Outcome::http_error(error.0).summary(summary.clone())
                    }
                }
            });
            let recorded = short.finish(app, outcome).await;
            // Do not disguise an already committed filesystem mutation as failure.
            let mut result = result;
            if !recorded {
                if let Ok(response) = &mut result {
                    response.headers_mut().insert("x-mcs-operation-audit-pending", "1".parse().expect("static header"));
                }
            }
            result
        }).await
    }).await.map_err(|_| Error(503, "操作结果未知，请刷新核对"))?
}
async fn edit(
    State(a): State<Arc<Application>>,
    Path(id): Path<String>,
    Extension(actor): Extension<Actor>,
    Json(c): Json<Change>,
) -> Result<Response, Error> {
    mutate(a, id, actor, c, "edit", None, None).await
}
#[derive(Deserialize)]
struct TextEdit {
    path: String,
    content: String,
    #[serde(default)]
    expected_revision: String,
}
async fn edit_world_text(
    State(a): State<Arc<Application>>, Path(id): Path<String>, Extension(actor): Extension<Actor>,
    Json(edit): Json<TextEdit>,
) -> Result<Response, Error> {
    let c = Change { path: edit.path, content: edit.content, expected_revision: edit.expected_revision, ..Default::default() };
    mutate(a, id, actor, c, "world_text", None, None).await
}
async fn edit_nbt<const WORLD: bool>(
    State(a): State<Arc<Application>>, Path(id): Path<String>, Extension(actor): Extension<Actor>,
    Json(edit): Json<fs::nbt::Edit>,
) -> Result<Response, Error> {
    let c = Change { path: edit.path.clone(), expected_revision: edit.expected_revision.clone(), nbt: Some(edit), ..Default::default() };
    mutate(a, id, actor, c, if WORLD { "world_nbt" } else { "files_nbt" }, None, None).await
}
async fn create(
    State(a): State<Arc<Application>>,
    Path(id): Path<String>,
    Extension(actor): Extension<Actor>,
    Json(c): Json<Change>,
) -> Result<Response, Error> {
    mutate(a, id, actor, c, "create", None, None).await
}
async fn delete(
    State(a): State<Arc<Application>>,
    Path(id): Path<String>,
    Extension(actor): Extension<Actor>,
    Json(c): Json<Change>,
) -> Result<Response, Error> {
    mutate(a, id, actor, c, "delete", None, None).await
}
async fn move_file(
    State(a): State<Arc<Application>>,
    Path(id): Path<String>,
    Extension(actor): Extension<Actor>,
    Json(c): Json<Change>,
) -> Result<Response, Error> {
    mutate(a, id, actor, c, "move", None, None).await
}
async fn upload(
    State(a): State<Arc<Application>>,
    Path(id): Path<String>,
    Extension(actor): Extension<Actor>,
    Query(q): Query<Location>,
    mut multipart: Multipart,
) -> Result<Response, Error> {
    let _permit = UPLOAD
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error(429, "上传繁忙"))?;
    fs::valid(&q.path)?;
    if !fs::writable(&q.path) {
        return Err(Error(403, "路径只读"));
    }
    if q.expected_revision.is_empty() {
        return Err(Error(428, "需要revision"));
    }
    let pin = a.pin_mod_write_instance(&id).await?;
    // Anonymous 0600 tempfile: no user-controlled names, unlink on cancellation;
    // tokio file owns pending writes until completion, then closes/unlinks it.
    let staging_pin = pin.try_clone()?;
    let path = q.path.clone();
    let expected = q.expected_revision.clone();
    let instance_id = id.clone();
    let (stage_file, commit_revision) = a.mod_files_write(&id, &pin, |instance| async move {
        let root = Root::new(staging_pin)?.scoped(&instance_id, &instance.metadata.created_at);
        if !root.write_allowed(&path) {
            return Err(Error(403, "路径只读"));
        }
        let (_, parent, _) = root.parent(&path)?;
        root.check(&parent, &expected, false)?;
        let initializes_root = parent.is_empty() && matches!(root.open(".mcs"), Err(Error(404, _)));
        let file = root.staging()?;
        // The gate still owns the accepted precondition. Creating our private .mcs
        // directory changes the root revision; checkpoint that known internal change
        // before releasing the gate or receiving bytes, not after the transfer.
        let expected = if initializes_root {
            root.revision("", &mut root.open("")?, false)?
        } else { expected };
        Ok::<_, Error>((file, expected))
    }).await?;
    let mut staging = UploadStage {
        file: Some(tokio::fs::File::from_std(stage_file)),
        permit: Some(_permit),
    };
    let stage = staging.file.as_mut().expect("staging file present");
    let mut total = 0u64;
    let transfer = async {
        let mut field = tokio::time::timeout(Duration::from_secs(15), multipart.next_field())
            .await
            .map_err(|_| Error(408, "上传空闲超时"))?
            .map_err(|_| Error(400, "multipart不合法"))?
            .ok_or(Error(400, "需要file字段"))?;
        if field.name() != Some("file") {
            return Err(Error(400, "需要file字段"));
        }
        while let Some(bytes) = tokio::time::timeout(Duration::from_secs(15), field.chunk())
            .await
            .map_err(|_| Error(408, "上传空闲超时"))?
            .map_err(|_| Error(413, "上传超过限制或中断"))?
        {
            total += bytes.len() as u64;
            if total > fs::UPLOAD_LIMIT {
                return Err(Error(413, "上传超过64MiB"));
            }
            stage.write_all(&bytes).await?;
        }
        drop(field);
        if tokio::time::timeout(Duration::from_secs(15), multipart.next_field())
            .await
            .map_err(|_| Error(408, "上传空闲超时"))?
            .map_err(|_| Error(400, "multipart不合法"))?
            .is_some()
        {
            return Err(Error(400, "仅允许一个file字段"));
        }
        Ok::<_, Error>(())
    };
    tokio::time::timeout(Duration::from_secs(120), transfer)
        .await
        .map_err(|_| Error(408, "上传总时限已到"))??;
    stage.flush().await?;
    stage.sync_all().await?;
    // flush + fsync completed; conversion has no outstanding writes left.
    let stage = staging.file.take().expect("staging file present").into_std().await;
    let permit = staging.permit.take().expect("upload permit present");
    let c = Change {
        nbt: None,
        path: q.path,
        expected_revision: commit_revision,
        content: String::new(),
        kind: String::new(),
        destination: String::new(),
        destination_revision: String::new(),
        confirmed: false,
    };
    mutate(a, id, actor, c, "upload", Some((stage, permit)), Some(pin)).await
}
mod search_include;
#[derive(Deserialize)]
struct Search {
    // Legacy `path` is intentionally ignored: searches always start at the
    // pinned instance root, independently of the current browser directory.
    #[serde(default)]
    query: String,
    mode: String,
    #[serde(default)]
    include: String,
    #[serde(default)]
    include_logs: bool,
}
struct Cancel(Arc<AtomicBool>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed)
    }
}
async fn search(
    State(a): State<Arc<Application>>,
    Path(id): Path<String>,
    Json(q): Json<Search>,
) -> Result<Response, Error> {
    let include = search_include::Includes::parse(&q.include)?;
    if (q.query.is_empty() && include.is_empty()) || q.query.len() > 256 || !matches!(q.mode.as_str(), "name" | "content") {
        return Err(Error(400, "搜索参数不合法"));
    }
    // Include-only means a path search, not an empty match on every text line.
    let content = q.mode == "content" && !q.query.is_empty();
    let permit = SEARCH.try_acquire().map_err(|_| Error(429, "搜索繁忙"))?;
    let (r, _) = context(&a, &id).await?;
    let flag = Arc::new(AtomicBool::new(false));
    let _cancel = Cancel(flag.clone());
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let start = Instant::now();
        let cancelled = || flag.load(Ordering::Relaxed) || start.elapsed() > Duration::from_secs(5);
        let mut stack_bytes: usize = 0;
        let mut stack = vec![(String::new(), 0)];
        let mut scanned = 0;
        let mut hits = Vec::new();
        let mut partial = false;
        let mut reason = "";
        let needle = q.query.to_lowercase();
        let mut bytes = 0;
        'scan: while let Some((path, depth)) = stack.pop() {
            stack_bytes = stack_bytes.saturating_sub(path.len());
            if cancelled() {
                partial = true;
                reason = "time_or_cancel";
                break;
            }
            let (names, incomplete) = match r.names_budget(&path, 20000 - scanned, &flag, start) {
                Ok(value) => value,
                Err(_) => {
                    partial = true;
                    reason = "unreadable";
                    continue;
                }
            };
            if incomplete {
                partial = true;
                reason = "items";
            }
            if cancelled() {
                partial = true;
                reason = "time_or_cancel";
                break;
            }
            for name in names {
                scanned += 1;
                if cancelled() || scanned >= 20000 || hits.len() >= 500 {
                    partial = true;
                    reason = "budget";
                    break 'scan;
                }
                let path = fs::join(&path, &name);
                let is_log = path == "logs" || path == "crash-reports" || path.starts_with("logs/") || path.starts_with("crash-reports/");
                // Skip whole protected/log trees before opening or scheduling
                // them, so excluded runtime/world data cannot eat the budget.
                if content && (fs::protected(&path) || (is_log && !q.include_logs)) { continue; }
                let opened = if content { r.open(&path) } else { r.open_view(&path) };
                let file = match opened { Ok(file) => file, Err(_) => continue };
                let metadata = match file.metadata() { Ok(metadata) => metadata, Err(_) => continue };
                let included = include.matches(&path);
                if !content && included && path.to_lowercase().contains(&needle) {
                    hits.push(json!({"path": path, "kind": if metadata.is_dir() { "directory" } else { "file" }}));
                }
                if metadata.is_dir() {
                    if !include.may_descend(&path) { continue; }
                    if depth >= 32 || stack.len() >= 2000 || stack_bytes + path.len() > 8 * 1024 * 1024 {
                        partial = true;
                        reason = "depth_or_memory";
                    } else {
                        stack_bytes += path.len();
                        stack.push((path, depth + 1));
                    }
                    continue;
                }
                if !content || !included || metadata.len() > fs::TEXT_LIMIT {
                    continue;
                }
                bytes += metadata.len();
                if bytes > 32 * 1024 * 1024 {
                    partial = true;
                    reason = "bytes";
                    break 'scan;
                }
                if let Ok((text, _)) = r.text(&path) {
                    let mut count = 0;
                    for (line, text) in text.lines().enumerate() {
                        if cancelled() {
                            partial = true;
                            reason = "time_or_cancel";
                            break 'scan;
                        }
                        if text.to_lowercase().contains(&needle) {
                            hits.push(json!({"path": path, "kind": "file", "line": line + 1, "snippet": text.chars().take(200).collect::<String>()}));
                            count += 1;
                            if count == 20 || hits.len() >= 500 {
                                partial = true;
                                reason = "results";
                                break;
                            }
                        }
                    }
                }
            }
        }
        json!({"hits": hits, "scanned": scanned, "partial": partial, "stop_reason": reason})
    }).await.map_err(|_| Error(503, "搜索失败"))?;
    Ok(value(result))
}
#[cfg(test)]
mod tests;
