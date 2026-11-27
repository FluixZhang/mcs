use super::*;

pub(super) async fn get_import(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(state.owned(&id, &actor.sub, "import")?.snapshot))
}

pub(super) async fn get_installation(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(state.owned(&id, &actor.sub, "installation")?.snapshot))
}

pub(super) async fn delete_import(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let _ = state.owned(&id, &actor.sub, "import")?;
    let (snapshot, event, was_running) = {
        let mut jobs = state.jobs.lock().map_err(unavailable)?;
        let record = jobs
            .get_mut(&id)
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Job not found".into()))?;
        if record.in_use {
            return Err(ApiError(StatusCode::CONFLICT, "Import is in use by an installation".into()));
        }
        let was_running = record.snapshot.get("status").and_then(Value::as_str) == Some("running");
        record.snapshot["status"] = json!("cancelled");
        record.snapshot["stage"] = json!("cancelled");
        state.persist(&id, record).map_err(unavailable)?;
        (record.snapshot.clone(), task_snapshot(record), was_running)
    };
    state.publish(&actor.sub, json!({"type": "task", "task": event}));
    // A running worker still owns its archive/inspection files: it observes the
    // cancellation flag and cleans up after its own writes stop. Only delete
    // immediately when the job is idle, so we never announce cleanup while a
    // write is still in flight.
    if !was_running {
        cleanup_artifacts(&state.dir(&id));
    }
    Ok(Json(snapshot))
}

pub(super) async fn install_base(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<BaseInstallInput>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let Json(request) = payload.map_err(|error| invalid(error.body_text()))?;
    let (loader, loader_version) = validate_base(&request).map_err(invalid)?;
    // Re-check interactive selection against the active metadata catalog to prevent
    // installing stale or unselectable combinations after a catalog update.
    let versions_svc = state.app.server_versions();
    if versions_svc.feature_flags().await.use_local_catalog
        && versions_svc.metadata().active_generation().is_ok()
    {
        if let Err(err) = versions_svc
            .validate_base_selection(&request.mc_version, loader, loader_version.as_deref())
            .await
        {
            return match err {
                crate::server_versions::CatalogError::SelectionStale(msg) => Err(ApiError(
                    StatusCode::CONFLICT,
                    format!("selection_stale: {msg}"),
                )),
                crate::server_versions::CatalogError::BadRequest(msg) => Err(invalid(msg)),
                other => Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, other.to_string())),
            };
        }
    }
    // One installation at a time, held for the whole durable commit.
    let permit = state
        .install_gate
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::CONFLICT, "Another installation is active".into()))?;
    if state
        .app
        .list()
        .await
        .map_err(unavailable)?
        .iter()
        .any(|instance| instance.metadata.id == request.instance_id)
    {
        return Err(ApiError(StatusCode::CONFLICT, "Instance ID already exists".into()));
    }
    if state
        .app
        .config()
        .instances_root
        .join(&request.instance_id)
        .try_exists()
        .map_err(unavailable)?
    {
        return Err(ApiError(StatusCode::CONFLICT, "Instance destination directory already exists".into()));
    }
    let snapshot = state.create(
        actor.sub,
        "installation",
        json!({
            "name": request.name,
            "mc_version": request.mc_version,
            "loader": loader.map(loader_slug),
            "loader_version": loader_version,
        }),
    )?;
    let id = snapshot.get("id").and_then(Value::as_str).unwrap().to_string();
    let task = state.clone();
    tokio::spawn(async move {
        let result = task.run_base_install(&id, request, loader, loader_version).await;
        task.finish(&id, result);
        drop(permit);
    });
    Ok((StatusCode::ACCEPTED, Json(snapshot)))
}

pub(super) async fn upload(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let content = headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !matches!(content.as_str(), "application/zip" | "application/octet-stream") {
        return Err(ApiError(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Expected a ZIP binary body (application/zip or application/octet-stream)".into(),
        ));
    }
    let limits = crate::installer::file_limits::FileLimits::from_store(state.config_store.as_ref()).await;
    if headers
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > limits.archive)
    {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("整合包超过配置上限 {} MB", limits.archive / 1024 / 1024),
        ));
    }
    // Filename is a display hint only; it is never used as a filesystem path.
    let raw_name = headers
        .get("x-mcs-filename")
        .and_then(|value| value.to_str().ok())
        .map(percent_decode)
        .unwrap_or_else(|| "archive.zip".into());
    let base_name: String = raw_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("archive.zip")
        .chars()
        .take(200)
        .collect();
    let filename = if base_name.trim().is_empty() { "archive.zip".to_string() } else { base_name };

    let snapshot = state.create(actor.sub, "import", json!({"filename": filename}))?;
    let id = snapshot.get("id").and_then(Value::as_str).unwrap().to_string();
    let Some(budget) = state.archive_budget().await else {
        state.finish(&id, Err("Retained archive quota reached".into()));
        return Err(ApiError(
            StatusCode::INSUFFICIENT_STORAGE,
            "导入包与人工上传缓存已达到配置的总量上限；请清理已完成任务".into(),
        ));
    };
    let allowed = budget.min(limits.archive) as usize;
    let mut guard = UploadGuard { state: state.clone(), id: id.clone(), armed: true };
    let archive = state.dir(&id).join("archive.zip");
    let streamed = tokio::time::timeout(UPLOAD_TIMEOUT, async {
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&archive)
            .await
            .map_err(|_| "Cannot create the archive file".to_string())?;
        let mut stream = body.into_data_stream();
        let mut size = 0usize;
        while let Some(chunk) = stream.next().await {
            if state.cancelled(&id) {
                return Err("Upload cancelled".to_string());
            }
            let chunk = chunk.map_err(|_| "Upload body interrupted".to_string())?;
            size = size
                .checked_add(chunk.len())
                .ok_or("Archive byte count overflow")?;
            if size > allowed {
                return Err(format!("整合包超过本次上传或剩余缓存配额（{} MB）", allowed / 1024 / 1024));
            }
            file.write_all(&chunk)
                .await
                .map_err(|_| "Cannot write the archive file".to_string())?;
        }
        if size == 0 {
            return Err("Empty archive".to_string());
        }
        file.sync_all().await.map_err(|_| "Cannot sync the archive file".to_string())?;
        Ok(())
    })
    .await;
    let result = match streamed {
        Ok(inner) => inner,
        Err(_) => Err("Upload timed out before completion".to_string()),
    };
    if let Err(error) = result {
        state.finish(&id, Err(error.clone()));
        let _ = std::fs::remove_file(&archive);
        guard.disarm();
        return Err(invalid(error));
    }
    guard.disarm();
    let task = state.clone();
    let job = id.clone();
    tokio::spawn(async move {
        task.analyze_job(job, None).await;
    });
    Ok((StatusCode::ACCEPTED, Json(snapshot)))
}

pub(super) async fn remote_import(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<RemoteRequest>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let Json(mut request) = payload.map_err(|error| invalid(error.body_text()))?;
    // Accept both `curseforge` and the `curse_forge` spelling used by some clients.
    request.provider = remote::normalize_provider(&request.provider);
    remote::validate(&request).map_err(invalid)?;
    let Some(budget) = state.archive_budget().await else {
        return Err(ApiError(
            StatusCode::INSUFFICIENT_STORAGE,
            "导入包与人工上传缓存已达到配置的总量上限；请清理已完成任务".into(),
        ));
    };
    let snapshot = state.create(
        actor.sub,
        "import",
        json!({"filename": format!("{}-{}.zip", request.provider, request.version_id), "remote_request": &request}),
    )?;
    let id = snapshot.get("id").and_then(Value::as_str).unwrap().to_string();
    let task = state.clone();
    tokio::spawn(async move {
        task.analyze_job(id, Some((request, budget))).await;
    });
    Ok((StatusCode::ACCEPTED, Json(snapshot)))
}

pub(super) async fn install(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<InstallInput>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let Json(request) = payload.map_err(|error| invalid(error.body_text()))?;
    if !valid_id(&request.instance_id) || !valid_name(&request.name) {
        return Err(invalid(
            "instance_id must be 1..64 ASCII letters/digits/-/_ and name 1..200 characters without control characters",
        ));
    }
    let import = state.owned(&request.import_id, &actor.sub, "import")?;
    if import.snapshot.get("status").and_then(Value::as_str) != Some("succeeded") {
        return Err(ApiError(StatusCode::CONFLICT, "Import is not ready for installation".into()));
    }
    // One installation at a time, held for the whole durable commit.
    let permit = state
        .install_gate
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::CONFLICT, "Another installation is active".into()))?;
    if state
        .app
        .list()
        .await
        .map_err(unavailable)?
        .iter()
        .any(|instance| instance.metadata.id == request.instance_id)
    {
        return Err(ApiError(StatusCode::CONFLICT, "Instance ID already exists".into()));
    }
    if state
        .app
        .config()
        .instances_root
        .join(&request.instance_id)
        .try_exists()
        .map_err(unavailable)?
    {
        return Err(ApiError(StatusCode::CONFLICT, "Instance destination directory already exists".into()));
    }
    {
        let mut jobs = state.jobs.lock().map_err(unavailable)?;
        let record = jobs
            .get_mut(&request.import_id)
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Import not found".into()))?;
        if record.snapshot.get("status").and_then(Value::as_str) != Some("succeeded") || record.in_use {
            return Err(ApiError(StatusCode::CONFLICT, "Import is unavailable".into()));
        }
        record.in_use = true;
        state.persist(&request.import_id, record).map_err(unavailable)?;
    }
    let snapshot = match state.create(
        actor.sub.clone(),
        "installation",
        json!({"import_id": request.import_id, "name": request.name, "install_request": &request}),
    ) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let _ = state.mutate(&request.import_id, |record| record.in_use = false);
            return Err(error);
        }
    };
    let id = snapshot.get("id").and_then(Value::as_str).unwrap().to_string();
    let task = state.clone();
    tokio::spawn(async move {
        let result = task.run_install(&id, &request, import).await;
        task.finish_pack_install(&id, &request, result).await;
        let blocked = task.jobs.lock().ok()
            .and_then(|jobs| jobs.get(&id).map(|r| r.snapshot["status"] == "blocked"))
            .unwrap_or(false);
        let _ = task.mutate(&request.import_id, |record| record.in_use = blocked);
        if !blocked { let _ = std::fs::remove_dir_all(task.dir(&id).join("installer")); }
        drop(permit);
    });
    Ok((StatusCode::ACCEPTED, Json(snapshot)))
}
