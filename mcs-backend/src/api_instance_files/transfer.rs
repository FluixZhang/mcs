//! Transfer transport stays inside the existing auth/CSRF router and lifecycle lease.
use super::*;
use fs::transfer::{Mode, Request};
use crate::short_operation::{Outcome, ShortOperation};

static TRANSFER: Semaphore = Semaphore::const_new(2);

pub(super) async fn preflight(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    Json(request): Json<Request>,
) -> Result<Response, Error> {
    let permit = READ.try_acquire().map_err(|_| Error(429, "预检繁忙"))?;
    // This lease provides the exact same lifecycle/read-only checks as execution.
    // Preflight never creates an operation record or alters the filesystem.
    tokio::spawn(async move {
        let _permit = permit;
        let pin = app.pin_mod_write_instance(&id).await?;
        let pin_ref = &pin;
        let id_ref = &id;
        app.mod_files_write(&id, &pin, |instance| async move {
            let root = Root::new(pin_ref.try_clone()?)?.scoped(id_ref, &instance.metadata.created_at);
            let report = tokio::task::spawn_blocking(move || root.transfer_preflight(&request))
                .await.map_err(|_| Error(503, "预检失败"))??;
            Ok::<_, Error>(value(json!(report)))
        }).await
    }).await.map_err(|_| Error(503, "预检失败"))?
}

pub(super) async fn execute(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    Extension(actor): Extension<Actor>,
    Json(request): Json<Request>,
) -> Result<Response, Error> {
    let permit = MUTATION.try_acquire().map_err(|_| Error(429, "写入繁忙"))?;
    let transfer_permit = TRANSFER.try_acquire().map_err(|_| Error(429, "复制或移动繁忙"))?;
    // Cancellation only detaches the HTTP waiter; writes, audit, permits and the
    // lifecycle lease remain owned until all blocking work has drained.
    tokio::spawn(async move {
        let _permit = permit;
        let _transfer_permit = transfer_permit;
        let pin = app.pin_mod_write_instance(&id).await?;
        let app_ref = &app;
        let id_ref = &id;
        let pin_ref = &pin;
        app.mod_files_write(&id, &pin, |instance| async move {
            let app = app_ref;
            let id = id_ref;
            let root = Root::new(pin_ref.try_clone()?)?.scoped(id, &instance.metadata.created_at);
            let kind = if request.mode == Mode::Copy { "file_copy_batch" } else { "file_move_batch" };
            let action = if request.mode == Mode::Copy { "copy" } else { "move" };
            let display_action = if request.mode == Mode::Copy { "copy" } else { "cut" };
            let mut summary = history::summary(action, None, Some(&request.destination), request.items.len());
            if request.mode == Mode::Move { summary["label"] = json!("剪切移动"); }
            // History is bounded independently of the executor's recursive node budget.
            let requested: Vec<Value> = request.items.iter().take(64).filter_map(|item| {
                if fs::valid(&item.path).is_err() || fs::valid(&request.destination).is_err() { return None; }
                let name = item.path.rsplit('/').next().unwrap_or("");
                let destination = if request.destination.is_empty() { name.to_owned() }
                    else { format!("{}/{name}", request.destination) };
                Some(json!({"source": item.path, "destination": destination, "status": "not_attempted"}))
            }).collect();
            let short = ShortOperation::begin(app, id, kind).await?;
            let operation_id = short.id().to_owned();
            let result: Result<_, Error> = async {
                // Raw request bodies, file contents and revisions are never copied
                // into operation history. The result contains validated relative paths.
                app.record_mod_event(id, "file_intent", &history::message(display_action, "started"), None,
                    json!({"unified_operation_id": operation_id, "actor": actor.sub,
                        "operation": kind, "summary": summary, "items": requested})).await?;
                tokio::task::spawn_blocking(move || root.transfer(&request))
                    .await.map_err(|_| Error(503, "操作结果未知，请刷新核对"))?
            }.await;
            let (items, item_total, state) = match &result {
                Ok(report) => (report.items.iter().take(64).map(|item| json!(item)).collect::<Vec<_>>(), report.items.len(),
                    if report.committed_unknown > 0 { "committed_unknown" } else if report.failed > 0 { "partial" } else if report.skipped > 0 { "skipped" } else { "committed" }),
                Err(error) => {
                    summary["reason"] = json!(error.1);
                    let requested = requested.into_iter().map(|mut item| {
                        if error.0 >= 500 { item["status"] = json!("outcome_unknown"); }
                        item
                    }).collect();
                    (requested, summary["item_count"].as_u64().unwrap_or(0) as usize, if error.0 >= 500 { "outcome_unknown" } else { "failed" })
                }
            };
            summary["message"] = json!(history::message(display_action, state));
            summary["item_result_count"] = json!(item_total);
            summary["items_truncated"] = json!(item_total > items.len());
            summary["item_result_limit"] = json!(64);
            let payload = match &result {
                Ok(report) => json!({"completed": report.completed, "skipped": report.skipped,
                    "failed": report.failed, "requires_reload": report.requires_reload, "message": report.message}),
                Err(error) => json!({"http_status": error.0, "requires_reload": error.0 >= 500}),
            };
            let mut outcome = match &result {
                Ok(report) if report.committed_unknown > 0 => Outcome::committed_unknown(),
                Ok(report) if report.failed > 0 => Outcome::failed("batch_incomplete", payload.clone()),
                Ok(_) => Outcome::succeeded(payload.clone()),
                Err(error) => Outcome::http_error(error.0),
            };
            // Keep legacy committed-unknown counters nested under summary, while
            // exposing the same path fields and bounded items for every outcome.
            if let Ok(report) = &result {
                summary["completed"] = json!(report.completed);
                summary["skipped"] = json!(report.skipped);
                summary["failed"] = json!(report.failed);
                summary["requires_reload"] = json!(report.requires_reload);
                if let Some(reason) = &report.message { summary["reason"] = json!(reason); }
            }
            outcome = outcome.summary(summary.clone());
            let audit = app.record_mod_event(id, "file_result", &history::message(display_action, state), None,
                json!({"unified_operation_id": operation_id, "operation": kind, "result": payload,
                    "summary": summary, "item_results": items})).await;
            if audit.is_err() { outcome = outcome.warning("audit_pending"); }
            let recorded = short.finish_with_items(app, outcome, items).await;
            let report = result?;
            let status = if report.committed_unknown > 0 { StatusCode::ACCEPTED } else { StatusCode::OK };
            let mut body = json!(report);
            body["audit_pending"] = json!(audit.is_err() || !recorded);
            let mut response = reply((status, Json(body)).into_response());
            if !recorded {
                response.headers_mut().insert("x-mcs-operation-audit-pending", "1".parse().expect("static header"));
            }
            Ok::<_, Error>(response)
        }).await
    }).await.map_err(|_| Error(503, "操作结果未知，请刷新核对"))?
}
