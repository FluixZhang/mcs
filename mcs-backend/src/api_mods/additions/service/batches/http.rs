//! HTTP facade. Passive GET reads metadata only; every working POST has a receipt.
use super::{types::*, coordinator::Work};
use crate::{api_mods::{ModsState, additions::{staging::StagingDir, types::{MAX_UPLOAD_BODY_LIMIT, MAX_SINGLE_FILE_BYTES}}}, auth::Actor};
use axum::{extract::{State, Path, Multipart, DefaultBodyLimit}, Extension, Json, Router, routing::{get, post},
    http::StatusCode, response::{IntoResponse, Response}};
use std::sync::Arc;
const BASE: &str = "/api/instances/:id/mods/additions";
#[derive(Debug)]
struct Error(String);
impl From<String> for Error { fn from(value: String) -> Self { Self(value) } }
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (status, code) = match self.0.as_str() {
            message if message.starts_with("outcome_unknown:") => (StatusCode::SERVICE_UNAVAILABLE, "outcome_unknown"),
            "批次不存在" | "请求不存在" => (StatusCode::NOT_FOUND, "not_found"),
            "request_id_conflict" => (StatusCode::CONFLICT, "request_id_conflict"),
            "revision_conflict" => (StatusCode::CONFLICT, "revision_conflict"),
            "context_stale" => (StatusCode::CONFLICT, "context_stale"),
            "batch_unavailable" => (StatusCode::CONFLICT, "batch_unavailable"),
            "expired" => (StatusCode::CONFLICT, "expired"),
            "busy" => (StatusCode::CONFLICT, "busy"),
            "selection_incomplete" => (StatusCode::CONFLICT, "selection_incomplete"),
            "method_not_allowed" => (StatusCode::CONFLICT, "method_not_allowed"),
            "recovery_required" => (StatusCode::CONFLICT, "recovery_required"),
            "instance_not_stopped" => (StatusCode::CONFLICT, "instance_not_stopped"),
            "instance_deleting" => (StatusCode::CONFLICT, "instance_deleting"),
            "upload_request_already_received" => (StatusCode::CONFLICT, "upload_request_already_received"),
            "invalid_multipart" | "请求标识无效" => (StatusCode::BAD_REQUEST, "invalid_request"),
            _ => (StatusCode::CONFLICT, "state_conflict"),
        };
        (status, Json(serde_json::json!({"error":code,"message":self.0}))).into_response()
    }
}
type Accepted = Result<(StatusCode, Json<OperationResponse>), Error>;
async fn create(State(state): State<Arc<ModsState>>, Extension(actor): Extension<Actor>, Path(id): Path<String>, Json(request): Json<CreateBatchRequest>) -> Accepted {
    Ok((StatusCode::ACCEPTED, Json(state.app.mod_operations().additions.create_batch(&id, request, &actor.sub).await?)))
}
async fn view(State(state): State<Arc<ModsState>>, Extension(actor): Extension<Actor>, Path((id, batch)): Path<(String, String)>) -> Result<Json<BatchView>, Error> {
    let instance = state.app.get(&id).await.map_err(|e| Error(e.to_string()))?;
    Ok(Json(state.app.mod_operations().additions.batch_view(&instance, &batch, &actor.sub)?))
}
async fn receipt(State(state): State<Arc<ModsState>>, Extension(actor): Extension<Actor>, Path((id, request)): Path<(String, String)>) -> Result<Json<OperationResponse>, Error> {
    let instance = state.app.get(&id).await.map_err(|e| Error(super::runtime::outcome_unknown(e)))?;
    Ok(Json(state.app.mod_operations().additions.batch_request(&instance, &request, &actor.sub)?))
}
async fn select(State(state): State<Arc<ModsState>>, Extension(actor): Extension<Actor>, Path((id, batch)): Path<(String, String)>, Json(request): Json<SelectBatchRequest>) -> Accepted {
    Ok((StatusCode::ACCEPTED, Json(state.app.mod_operations().additions.select_batch(&id, &batch, request, &actor.sub).await?)))
}
async fn acquire(State(state): State<Arc<ModsState>>, Extension(actor): Extension<Actor>, Path((id, batch)): Path<(String, String)>, Json(request): Json<AcquireBatchRequest>) -> Accepted {
    Ok((StatusCode::ACCEPTED, Json(state.app.mod_operations().additions.acquire_batch(&id, &batch, request, &actor.sub).await?)))
}
async fn sync(State(state): State<Arc<ModsState>>, Extension(actor): Extension<Actor>, Path((id, batch)): Path<(String, String)>, Json(request): Json<FileActionRequest>) -> Accepted {
    Ok((StatusCode::ACCEPTED, Json(state.app.mod_operations().additions.sync_batch(&id, &batch, request, &actor.sub).await?)))
}
async fn cancel(State(state): State<Arc<ModsState>>, Extension(actor): Extension<Actor>, Path((id, batch)): Path<(String, String)>, Json(request): Json<CancelBatchRequest>) -> Accepted {
    Ok((StatusCode::ACCEPTED, Json(state.app.mod_operations().additions.cancel_batch(&id, &batch, request, &actor.sub).await?)))
}
async fn text_part(multipart: &mut Multipart, name: &str) -> Result<String, String> {
    let mut field = multipart.next_field().await.map_err(|_| "invalid_multipart")?.ok_or("invalid_multipart")?;
    if field.name() != Some(name) || field.file_name().is_some() { return Err("invalid_multipart".into()); }
    let mut bytes = Vec::new();
    while let Some(chunk) = field.chunk().await.map_err(|_| "invalid_multipart")? {
        if bytes.len() + chunk.len() > 128 { return Err("invalid_multipart".into()); }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| "invalid_multipart".into())
}
async fn upload(State(state): State<Arc<ModsState>>, Extension(actor): Extension<Actor>, Path((id, batch)): Path<(String, String)>, mut multipart: Multipart) -> Accepted {
    // Bound pre-admission scalar parsing. No file part is requested before the
    // global worker/quota admission below. Replays are rejected before file bytes.
    static HEADERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let header_slot = HEADERS.try_acquire().map_err(|_| Error("busy".into()))?;
    let (request_id, revision) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let id = text_part(&mut multipart, "client_request_id").await?;
        let revision = text_part(&mut multipart, "expected_revision").await?.parse::<u64>().map_err(|_| "invalid_multipart")?;
        if !valid_request_id(&id) { return Err("请求标识无效".into()); }
        Ok::<_, String>((id, revision))
    }).await.map_err(|_| Error("invalid_multipart".into()))??;
    drop(header_slot);
    let service = state.app.mod_operations().additions.clone();
    let instance = state.app.get(&id).await.map_err(|e| Error(super::runtime::outcome_unknown(e)))?;
    let mut work = service.admit_batch_upload(&id, &batch, revision, &request_id, &actor.sub).await?;
    let audit = crate::api_mods::additions::community::begin_task_audit(&state.app, &id, &work.admission.root,
        &work.receipt.view.task_id, "mod_add_upload", "接收上传文件，核对大小和哈希".into(), serde_json::json!({})).await;
    let logging = audit.is_ok();
    let result = match audit { Ok(()) => receive(&mut work, &state.app, multipart).await, Err(error) => Err(error) };
    let accepted = match result {
        Ok(()) => {
            let app = state.app.clone();
            let accepted = work.receipt.view.clone();
            tokio::spawn(async move {
                let result = super::workers::finalize(&mut work, &app).await;
                let line = if work.admission.job.view().cancel_requested { "已取消添加模组，未安装文件" } else { match &result {
                    Ok(BatchPhase::FinalReview) => "已生成安装计划，请查看后确认；尚未安装",
                    Ok(BatchPhase::AwaitingFiles) => "还有文件需要补齐，尚未安装",
                    Ok(BatchPhase::Completed) => "所需文件均已存在，无需安装",
                    _ => "未能生成安装计划，请查看任务详情",
                }};
                work.write_log(&app, &[line.into()], true).await;
                match result {
                    Ok(phase) => work.finish(phase, None),
                    Err(error) => work.finish(BatchPhase::Stale, Some(("context_stale", error))),
                }
            });
            accepted
        }
        Err(error) => {
            let (phase, code) = if error.starts_with("context_stale:") { (BatchPhase::Stale, "context_stale") }
                else if error.starts_with("batch_unavailable:") { (BatchPhase::Unavailable, "batch_unavailable") }
                else { (BatchPhase::AwaitingFiles, if error == "artifact_unmatched" { "artifact_unmatched" } else { "upload_failed" }) };
            if logging {
                let line = if work.admission.job.view().cancel_requested { "上传已取消" }
                    else if code == "artifact_unmatched" { "上传文件与所需文件不匹配，请检查版本" }
                    else { "上传未完成，请查看任务详情" };
                work.write_log(&state.app, &[line.into()], true).await;
            }
            work.finish(phase, Some((code, error)));
            let accepted = work.receipt.view.clone();
            drop(work);
            accepted
        }
    };
    Ok((StatusCode::ACCEPTED, Json(service.accepted_response(&instance, accepted, &actor.sub))))
}
async fn receive(work: &mut Work, app: &Arc<crate::application::Application>, mut multipart: Multipart) -> Result<(), String> {
    use sha2::Digest;
    use std::io::{Read, Write};
    super::workers::snapshot(work, app, false).await.map_err(|e| format!("context_stale: {e}"))?;
    let maximum = work.batch.record.lock().unwrap().graph.files().iter()
        .filter(|f| f.state != FileState::Verified && f.allowed_methods.contains(&AcquisitionMethod::UploadExact))
        .filter_map(|f| f.expected_size).max().ok_or("没有可精确匹配的缺失文件")?.min(MAX_SINGLE_FILE_BYTES);
    let temporary = StagingDir::create_with_root(&work.admission.root, &work.receipt.view.task_id, maximum)?;
    work.admission.job.update(|t| t.phase = "receiving_upload".into());
    let mut cancel = work.admission.job.cancel_rx();
    let receive = async {
        let mut field = multipart.next_field().await.map_err(|_| "上传数据读取失败")?.ok_or("需要一个 file 字段")?;
        if field.name() != Some("file") { return Err("需要一个 file 字段".into()); }
        let mut file = temporary.create_file("received.jar").map_err(|e| e.to_string())?;
        let mut sha1 = sha1::Sha1::new(); let mut sha512 = sha2::Sha512::new(); let mut size = 0u64;
        while let Some(chunk) = field.chunk().await.map_err(|_| "上传数据读取失败")? {
            size = size.saturating_add(chunk.len() as u64);
            if size > maximum { return Err("上传大小超过缺失文件的可信大小上限".into()); }
            file.write_all(&chunk).map_err(|e| e.to_string())?;
            sha1.update(&chunk); sha512.update(&chunk);
        }
        file.sync_all().map_err(|e| e.to_string())?; drop(file); drop(field);
        if multipart.next_field().await.map_err(|_| "上传数据读取失败")?.is_some() { return Err("一次只能上传一个文件，不接受额外字段".into()); }
        Ok::<_, String>((size, format!("{:x}", sha1.finalize()), format!("{:x}", sha512.finalize())))
    };
    let (size, sha1, sha512) = tokio::select! {
        biased;
        _ = cancel.wait_for(|v| *v) => return Err("上传已取消".into()),
        result = tokio::time::timeout(std::time::Duration::from_secs(120), receive) => result.map_err(|_| "上传超过 120 秒期限")??,
    };
    work.receipt.upload_size = Some(size); work.receipt.upload_sha512 = Some(sha512.clone());
    let matches: Vec<_> = work.batch.record.lock().unwrap().graph.nodes.iter()
        .filter(|n| n.item.selected && n.item.needs_acquisition == Some(true)).filter_map(|n| n.candidate.as_ref())
        .filter(|c| c.file.state != FileState::Verified && c.file.allowed_methods.contains(&AcquisitionMethod::UploadExact)
            && c.matches(size, &sha1, &sha512)).map(|c| (c.file.file_id.clone(), c.file.filename.clone())).collect();
    if matches.is_empty() { work.receipt.save(&work.admission.root)?; return Err("artifact_unmatched".into()); }
    let staging = work.admission.staging.as_ref().ok_or("批次暂存租约缺失")?;
    for (id, name) in matches {
        if *cancel.borrow() { return Err("上传已取消".into()); }
        let copied = (|| -> Result<(), String> {
            let mut input = temporary.open_read("received.jar").map_err(|e| e.to_string())?.take(size + 1);
            let mut output = staging.create_file(&name).map_err(|e| e.to_string())?;
            if std::io::copy(&mut input, &mut output).map_err(|e| e.to_string())? != size { return Err("上传临时文件大小变化".into()); }
            output.sync_all().map_err(|e| e.to_string())?; Ok(())
        })();
        if let Err(error) = copied {
            staging.unlink_file(&name).map_err(|e| format!("batch_unavailable: 无法清理未完成文件: {e}"))?;
            return Err(error);
        }
        let mut record = work.batch.record.lock().unwrap();
        let candidate = record.graph.nodes.iter_mut().filter_map(|n| n.candidate.as_mut()).find(|c| c.file.file_id == id).ok_or("缺失文件标识变化")?;
        candidate.file.state = FileState::Verified;
        candidate.file.observed_hashes = Some(Hashes { sha1: Some(sha1.clone()), sha512: Some(sha512.clone()) });
        candidate.file.acquired_via = Some(AcquiredVia::ManualUpload); candidate.file.acquired_identity = None;
        candidate.file.reason_code = None; candidate.file.message = None;
        record.save(&work.admission.root).map_err(|e| format!("batch_unavailable: {e}"))?;
        work.receipt.view.matched_file_ids.push(id); work.receipt.save(&work.admission.root).map_err(|e| format!("batch_unavailable: {e}"))?;
    }
    let verified: Vec<_> = work.batch.record.lock().unwrap().graph.files().iter()
        .filter(|file| work.receipt.view.matched_file_ids.contains(&file.file_id))
        .map(|file| format!("已校验并暂存：{}", file.filename)).collect();
    work.write_log(app, &verified, false).await;
    Ok(())
}
pub(in crate::api_mods::additions) fn routes() -> Router<Arc<ModsState>> {
    Router::new()
        .route(&format!("{BASE}/batches"), post(create).layer(DefaultBodyLimit::max(32 * 1024)))
        .route(&format!("{BASE}/batches/:batch_id"), get(view))
        .route(&format!("{BASE}/requests/:client_request_id"), get(receipt))
        .route(&format!("{BASE}/batches/:batch_id/select"), post(select).layer(DefaultBodyLimit::max(32 * 1024)))
        .route(&format!("{BASE}/batches/:batch_id/acquire"), post(acquire).layer(DefaultBodyLimit::max(32 * 1024)))
        .route(&format!("{BASE}/batches/:batch_id/sync-modrinth"), post(sync).layer(DefaultBodyLimit::max(32 * 1024)))
        .route(&format!("{BASE}/batches/:batch_id/cancel"), post(cancel).layer(DefaultBodyLimit::max(4096)))
        .route(&format!("{BASE}/batches/:batch_id/files"), post(upload).layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY_LIMIT)))
}
