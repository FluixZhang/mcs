//! Owner-scoped, resumable manual acquisition of platform-restricted mod files.
//! Uploads stay private to the job. The installer rechecks each hash before copying
//! bytes into its fresh sandbox; an upload never writes to a registered instance.
use super::*;
use crate::installer::types::ManualModRequirement;

pub(super) fn retained_bytes(jobs: &HashMap<String, Record>, root: &FsPath) -> u64 {
    let mut total = 0u64;
    for id in jobs.keys() {
        for name in ["archive.zip", "archive.download.tmp", "server-archive.zip", "server-archive.download.tmp", "client-manifest.zip"] {
            total = total.saturating_add(std::fs::metadata(root.join(id).join(name)).map(|m| m.len()).unwrap_or(0));
        }
        if let Ok(files) = std::fs::read_dir(root.join(id).join("installer/manual-mods")) {
            for file in files.flatten() {
                if let Ok(meta) = file.metadata() { total = total.saturating_add(meta.len()); }
            }
        }
    }
    total
}

fn requirements(record: &Record) -> ApiResult<Vec<ManualModRequirement>> {
    serde_json::from_value(record.snapshot["manual_mods"].clone()).map_err(unavailable)
}

fn blocked(record: &Record) -> ApiResult<()> {
    if record.snapshot["status"] != "blocked" || record.worker_active {
        return Err(ApiError(StatusCode::CONFLICT, "任务未处于等待人工上传状态".into()));
    }
    Ok(())
}

/// Read request bytes using the live Config Store limit, before allocating the
/// whole upload. The core functions also recheck limits and file identity.
pub(super) async fn upload_matching_limited(
    State(state): State<Arc<Coordinator>>, Extension(actor): Extension<Actor>,
    Path(id): Path<String>, request: axum::extract::Request,
) -> ApiResult<Json<Value>> {
    blocked(&state.owned(&id, &actor.sub, "installation")?)?;
    let limits = crate::installer::file_limits::FileLimits::from_store(state.config_store.as_ref()).await;
    let headers = request.headers().clone();
    let bytes = axum::body::to_bytes(request.into_body(), limits.manual_file as usize).await
        .map_err(|_| ApiError(StatusCode::PAYLOAD_TOO_LARGE, format!("文件超过配置上限 {} MB", limits.manual_file / 1024 / 1024)))?;
    upload_matching(State(state), Extension(actor), Path(id), headers, bytes).await
}

pub(super) async fn upload_limited(
    State(state): State<Arc<Coordinator>>, Extension(actor): Extension<Actor>,
    Path(key): Path<(String, u64)>, request: axum::extract::Request,
) -> ApiResult<Json<Value>> {
    blocked(&state.owned(&key.0, &actor.sub, "installation")?)?;
    let limits = crate::installer::file_limits::FileLimits::from_store(state.config_store.as_ref()).await;
    let bytes = axum::body::to_bytes(request.into_body(), limits.manual_file as usize).await
        .map_err(|_| ApiError(StatusCode::PAYLOAD_TOO_LARGE, format!("文件超过配置上限 {} MB", limits.manual_file / 1024 / 1024)))?;
    upload(State(state), Extension(actor), Path(key), bytes).await
}

/// A global upload target: the client supplies bytes and a display filename,
/// never a target mod ID. Only provider hash + size determine the matching slots.
/// Multiple files are submitted sequentially by one multi-select UI action, so
/// each accepted file is independently durable even if the batch is interrupted.
pub(super) async fn upload_matching(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    use sha1::{Digest, Sha1};
    let record = state.owned(&id, &actor.sub, "installation")?;
    blocked(&record)?;
    let mods = requirements(&record)?;
    let actual = format!("{:x}", Sha1::digest(&body));
    let matching: Vec<_> = mods.iter().filter(|m| m.size == body.len() as u64
        && m.sha1.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&actual))).collect();
    let filename = headers.get("x-file-name").and_then(|v| v.to_str().ok())
        .map(percent_decode).unwrap_or_else(|| "上传文件".into());
    let filename = truncate(&filename, 255);
    if matching.is_empty() {
        return Ok(Json(json!({
            "task": task_snapshot(&record),
            "upload": {"filename": filename, "status": "unmatched", "matched_file_ids": [],
                "message": "未匹配任何待补齐文件：SHA-1 或文件大小不符，请检查是否下载了整合包指定版本。文件未保存。"}
        })));
    }
    let already = matching.iter().all(|m| m.uploaded);
    let ids: Vec<u64> = matching.iter().map(|m| m.file_id).collect();
    let mut snapshot = task_snapshot(&record);
    for file_id in &ids {
        let Json(updated) = upload(State(state.clone()), Extension(actor.clone()), Path((id.clone(), *file_id)), body.clone()).await?;
        snapshot = updated;
    }
    Ok(Json(json!({
        "task": snapshot,
        "upload": {"filename": filename, "status": if already {"already_uploaded"} else {"accepted"},
            "matched_file_ids": ids,
            "message": if already {"该文件已上传，本次已重新校验并保存。"} else {"已按 SHA-1 与大小匹配并校验通过。"}}
    })))
}

/// Refresh official project slugs/names for durable waiting tasks, including
/// tasks created before slug-based links were implemented. File identity stays
/// pinned to the original file ID, expected size and hash.
pub(super) async fn refresh_links(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let record = state.owned(&id, &actor.sub, "installation")?;
    blocked(&record)?;
    let mods = requirements(&record)?;
    let ids: Vec<u64> = mods.iter().map(|m| m.project_id).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    let projects = state.fetcher.resolve_curseforge_projects(&ids).await
        .map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "获取 CurseForge 项目名称和下载链接失败，请稍后刷新".into()))?;
    let snapshot = {
        let mut jobs = state.jobs.lock().map_err(unavailable)?;
        let record = jobs.get_mut(&id).ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "任务不存在".into()))?;
        blocked(record)?;
        let mut mods = requirements(record)?;
        for requirement in &mut mods {
            requirement.download_url.clear();
            if let Some(project) = projects.iter().find(|p| p.id == requirement.project_id) {
                requirement.apply_project(project);
            }
        }
        record.snapshot["manual_mods"] = json!(mods);
        state.persist(&id, record).map_err(unavailable)?;
        task_snapshot(record)
    };
    state.publish(&actor.sub, json!({"type": "task", "task": snapshot}));
    Ok(Json(snapshot))
}
fn sync_history_result(record: &mut Record, requirement: &ManualModRequirement, success: bool, hint: &str, elapsed_ms: u64) {
    let key = if success { "succeeded" } else { "failed" };
    let count = record.snapshot["modrinth_sync"][key].as_u64().unwrap_or(0) + 1;
    record.snapshot["modrinth_sync"][key] = json!(count);
    if let Some(attempt) = record.snapshot["modrinth_sync_history"].as_array_mut().and_then(|rows| rows.last_mut()) {
        attempt[key] = json!(count);
        if let Some(results) = attempt["results"].as_array_mut() {
            if results.len() >= 64 { results.remove(0); }
            results.push(json!({"file_id":requirement.file_id,"filename":requirement.filename,"success":success,"message":truncate(hint, 512),"elapsed_ms":elapsed_ms}));
        }
    }
}
fn finish_sync(record: &mut Record) {
    record.snapshot["modrinth_sync"]["running"] = json!(false);
    let success = record.snapshot["modrinth_sync"]["succeeded"].as_u64().unwrap_or(0);
    let failed = record.snapshot["modrinth_sync"]["failed"].as_u64().unwrap_or(0);
    let complete = record.snapshot["modrinth_sync"]["total"].as_u64().is_some_and(|total| total > 0 && record.snapshot["modrinth_sync"]["completed"].as_u64() == Some(total));
    let status = if record.snapshot["status"] != "blocked" || !complete { "interrupted" } else if failed == 0 { "succeeded" } else { "incomplete" };
    if let Some(attempt) = record.snapshot["modrinth_sync_history"].as_array_mut().and_then(|rows| rows.last_mut()) { attempt["status"] = json!(status); attempt["finished_ms"] = json!(epoch() * 1000); }
    if record.snapshot["status"] == "blocked" {
        push_log(record, "modrinth_sync", if failed == 0 && complete { "info" } else { "warn" }, &format!("同步结束：已补齐 {success} 个，未完成 {failed} 个{}", if complete && failed == 0 { "，可继续安装" } else { "；具体原因已保留" }));
    }
}

/// Queue an owner-scoped background sync. The installation stays blocked so
/// uploads can continue; the durable flag rejects duplicate requests/resume.
pub(super) async fn sync_modrinth(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let record = state.owned(&id, &actor.sub, "installation")?;
    blocked(&record)?;
    let permit = state.analysis_gate.clone().try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::CONFLICT, "后台解析任务繁忙，请稍后重试".into()))?;
    let snapshot = {
        let mut jobs = state.jobs.lock().map_err(unavailable)?;
        let record = jobs.get_mut(&id).ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "任务不存在".into()))?;
        blocked(record)?;
        if record.snapshot["modrinth_sync"]["running"] == true {
            return Err(ApiError(StatusCode::CONFLICT, "Modrinth 同步正在进行，请勿重复点击".into()));
        }
        let total = requirements(record)?.iter().filter(|m| !m.uploaded).count();
        if total == 0 { return Err(ApiError(StatusCode::CONFLICT, "没有待同步的模组".into())); }
        if !record.snapshot["modrinth_sync_history"].is_array() { record.snapshot["modrinth_sync_history"] = json!([]); }
        let attempt_id = record.next_seq;
        let history = record.snapshot["modrinth_sync_history"].as_array_mut().unwrap();
        if history.len() >= 8 { history.remove(0); }
        history.push(json!({"attempt_id":attempt_id,"started_ms":epoch() * 1000,"status":"running","total":total,"succeeded":0,"failed":0,"results":[]}));
        record.snapshot["modrinth_sync"] = json!({"running": true, "attempt_id":attempt_id, "completed": 0, "total": total, "succeeded":0,"failed":0});
        push_log(record, "modrinth_sync", "info", &format!("开始后台同步：共 {total} 个待处理文件"));
        state.persist(&id, record).map_err(unavailable)?;
        task_snapshot(record)
    };
    state.publish(&actor.sub, json!({"type": "task", "task": snapshot}));
    let task = state.clone();
    tokio::spawn(async move {
        run_modrinth_sync(task.clone(), actor, id.clone()).await;
        let _ = task.mutate(&id, |r| {
            finish_sync(r);
        });
        drop(permit);
    });
    Ok((StatusCode::ACCEPTED, Json(snapshot)))
}

fn sync_log(state: &Coordinator, id: &str, message: &str) {
    let _ = state.mutate(id, |r| {
        if r.snapshot["status"] == "blocked" && r.snapshot["modrinth_sync"]["running"] == true {
            push_log(r, "modrinth_sync", "info", message);
        }
    });
}

async fn run_modrinth_sync(state: Arc<Coordinator>, actor: Actor, id: String) {
    let Ok(record) = state.owned(&id, &actor.sub, "installation") else { return };
    let Ok(mods) = requirements(&record) else { return };
    let pending: Vec<_> = mods.into_iter().filter(|m| !m.uploaded).collect();
    for (index, requirement) in pending.iter().enumerate() {
        let Ok(record) = state.owned(&id, &actor.sub, "installation") else { break };
        if record.snapshot["status"] != "blocked" { break; }
        let already_done = requirements(&record).ok().is_some_and(|mods| mods.iter().any(|m| m.file_id == requirement.file_id && m.uploaded));
        let started = std::time::Instant::now();
        let prefix = format!("[{}/{}] {}", index + 1, pending.len(), requirement.filename);
        let (hint, success) = if already_done {
            ("已由其它上传操作补齐，跳过同步".to_string(), true)
        } else if let Some(sha1) = requirement.sha1.as_deref().filter(|s| s.len() == 40) {
            sync_log(&state, &id, &format!("{prefix}：查询 Modrinth SHA-1 {sha1}"));
            let progress_state = state.clone();
            let progress_id = id.clone();
            let progress_prefix = prefix.clone();
            let progress = Arc::new(move |message: String| sync_log(&progress_state, &progress_id, &format!("{progress_prefix}：{message}")));
            let cancelled = async {
                loop {
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    let stop = state.jobs.lock().map(|jobs| jobs.get(&id).is_none_or(|r| r.snapshot["status"] != "blocked" || r.snapshot["modrinth_sync"]["running"] != true)).unwrap_or(true);
                    if stop { return }
                }
            };
            let fetched = tokio::select! {
                result = state.fetcher.fetch_modrinth_exact_file(sha1, requirement.size, Some(progress)) => result,
                _ = cancelled => return,
            };
            match fetched {
                Ok(Some(file)) => {
                    sync_log(&state, &id, &format!("{prefix}：下载返回 {}，按原整合包要求复核", crate::foundation_cache::format_bytes(file.bytes.len() as u64)));
                    match upload(State(state.clone()), Extension(actor.clone()), Path((id.clone(), requirement.file_id)), axum::body::Bytes::from(file.bytes)).await {
                        Ok(_) => {
                            let stored = state.mutate(&id, |r| {
                                if r.snapshot["status"] != "blocked" { return }
                                // Persist the exact-file association even when installation
                                // later cannot reach the other platform again.
                                let dir = state.dir(&id).join("installer/manual-mods");
                                let target = dir.join(format!("{}.modrinth.json", requirement.file_id));
                                let temp = target.with_extension("json.tmp");
                                let result = (|| -> std::io::Result<()> {
                                    use std::io::Write;
                                    let mut options = std::fs::OpenOptions::new();
                                    options.create(true).truncate(true).write(true);
                                    #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; options.mode(0o600); }
                                    let mut f = options.open(&temp)?;
                                    f.write_all(&serde_json::to_vec(&file.identity)?)?;
                                    f.sync_all()?;
                                    std::fs::rename(&temp, &target)
                                })();
                                if result.is_ok() {
                                    if !r.snapshot["acquired_platforms"].is_object() { r.snapshot["acquired_platforms"] = json!({}); }
                                    r.snapshot["acquired_platforms"][requirement.file_id.to_string()] = json!(file.identity);
                                    push_log(r, "awaiting_restricted_mods", "info", &format!("{prefix}：已保存 Modrinth 项目 {} / 版本 {} 的文件哈希关联", file.identity.project_id, file.identity.version_id));
                                } else {
                                    push_log(r, "awaiting_restricted_mods", "warn", &format!("{prefix}：文件已保存，但平台关联写入失败；安装时将重试查询"));
                                }
                            });
                            if stored.is_err() { return }
                            ("已从 Modrinth 下载，SHA-1 与大小复核通过并保存".into(), true)
                        }
                        Err(error) => (format!("同步文件未接纳：{}；仍需手动上传", error.1), false),
                    }
                }
                Ok(None) => ("Modrinth 未收录该 SHA-1 的准确文件，请从官方页面手动下载".into(), false),
                Err(crate::fetcher::types::FetcherError::CacheError(reason)) => (format!("Modrinth 候选未接纳：{reason}；仍需手动上传"), false),
                Err(crate::fetcher::types::FetcherError::ChecksumMismatch { .. }) => ("Modrinth 下载文件的哈希或大小不匹配，已拒绝，仍需手动上传".into(), false),
                Err(crate::fetcher::types::FetcherError::HttpStatusError { status, .. }) => (format!("Modrinth 请求返回 HTTP {status}，可重试或手动上传"), false),
                Err(crate::fetcher::types::FetcherError::HttpError { url, message }) => (format!("Modrinth {}失败：{message}；可重试或手动上传", if url.contains("metadata") { "查询" } else { "下载" }), false),
                Err(_) => ("Modrinth 解析或下载失败（网络或响应异常），可重试或手动上传".into(), false),
            }
        } else {
            ("缺少有效 SHA-1，无法同步，请手动处理".into(), false)
        };
        let _ = state.mutate(&id, |r| {
            if r.snapshot["status"] != "blocked" { return; }
            if let Ok(mut mods) = requirements(r) {
                if let Some(slot) = mods.iter_mut().find(|m| m.file_id == requirement.file_id) {
                    // Never overwrite an intervening successful manual upload.
                    if success || !slot.uploaded { slot.modrinth_hint = Some(hint.clone()); }
                }
                r.snapshot["manual_mods"] = json!(mods);
            }
            r.snapshot["modrinth_sync"]["completed"] = json!(index + 1);
            sync_history_result(r, requirement, success, &hint, started.elapsed().as_millis().min(u64::MAX as u128) as u64);
            push_log(r, "modrinth_sync", if success { "info" } else { "warn" }, &format!("{prefix}：{hint}"));
        });
    }
}

pub(super) async fn upload(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    Path((id, file_id)): Path<(String, u64)>,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let record = state.owned(&id, &actor.sub, "installation")?;
    blocked(&record)?;
    let mods = requirements(&record)?;
    let requirement = mods.iter().find(|m| m.file_id == file_id)
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "该文件不属于本任务的待上传列表".into()))?;
    let limits = crate::installer::file_limits::FileLimits::from_store(state.config_store.as_ref()).await;
    if body.len() as u64 > limits.manual_file {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE, format!("单文件超过配置上限 {} MB", limits.manual_file / 1024 / 1024)));
    }
    requirement.verify(&body).map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    // Bound the private upload store, independently of client-declared lengths.
    let total: u64 = mods.iter().fold(0u64, |n, m| n.saturating_add(m.size));
    if mods.len() > 1024 || total > limits.manual_task {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE, format!("任务文件总量超过配置上限 {} MB", limits.manual_task / 1024 / 1024)));
    }
    let snapshot = {
        // Commit file + snapshot under the jobs gate. Resume/cancel and concurrent
        // uploads cannot race this transition. No network I/O under the gate.
        let mut jobs = state.jobs.lock().map_err(unavailable)?;
        if retained_bytes(&jobs, &state.root).saturating_add(body.len() as u64) > limits.retained {
            return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE, "导入包与人工上传文件总存储配额已满".into()));
        }
        let record = jobs.get_mut(&id).ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "任务不存在".into()))?;
        if record.owner != actor.sub { return Err(ApiError(StatusCode::NOT_FOUND, "任务不存在".into())); }
        blocked(record)?;
        let mut current = requirements(record)?;
        let slot = current.iter_mut().find(|m| m.file_id == file_id)
            .ok_or_else(|| ApiError(StatusCode::CONFLICT, "待上传列表已变化，请刷新".into()))?;
        slot.verify(&body).map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, e))?;
        let dir = state.dir(&id).join("installer/manual-mods");
        private_dir(&dir).map_err(unavailable)?;
        let temp = dir.join(format!("{file_id}-{}.tmp", random_id().map_err(unavailable)?));
        let target = dir.join(format!("{file_id}.jar"));
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
                .open(&temp).map_err(unavailable)?;
            if let Err(e) = file.write_all(&body).and_then(|_| file.sync_all()) {
                let _ = std::fs::remove_file(&temp);
                return Err(unavailable(e));
            }
        }
        std::fs::rename(&temp, &target).map_err(unavailable)?;
        slot.uploaded = true;
        slot.modrinth_hint = None;
        let name = slot.filename.clone();
        record.snapshot["manual_mods"] = json!(current);
        push_log(record, "awaiting_restricted_mods", "info", &format!("上传/同步文件已通过大小及 SHA-1 校验：{name}"));
        state.persist(&id, record).map_err(unavailable)?;
        task_snapshot(record)
    };
    state.publish(&actor.sub, json!({"type": "task", "task": snapshot}));
    Ok(Json(snapshot))
}

pub(super) async fn resume(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let record = state.owned(&id, &actor.sub, "installation")?;
    blocked(&record)?;
    let request: InstallInput = serde_json::from_value(record.snapshot["install_request"].clone()).map_err(unavailable)?;
    let import = state.owned(&request.import_id, &actor.sub, "import")?;
    if import.snapshot["status"] != "succeeded" || !state.dir(&request.import_id).join("archive.zip").is_file() {
        return Err(ApiError(StatusCode::CONFLICT, "原导入包已不可用，请重新导入".into()));
    }
    let permit = state.install_gate.clone().try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::CONFLICT, "另一个安装正在执行，请稍后继续".into()))?;
    let snapshot = {
        let mut jobs = state.jobs.lock().map_err(unavailable)?;
        let record = jobs.get_mut(&id).ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "任务不存在".into()))?;
        blocked(record)?;
        if record.snapshot["modrinth_sync"]["running"] == true {
            return Err(ApiError(StatusCode::CONFLICT, "Modrinth 同步中，请等待完成后继续安装".into()));
        }
        let mods = requirements(record)?;
        if mods.is_empty() || mods.iter().any(|m| !m.uploaded) {
            return Err(ApiError(StatusCode::CONFLICT, "请先上传并校验全部必需模组".into()));
        }
        record.worker_active = true;
        record.snapshot["status"] = json!("running");
        record.snapshot["stage"] = json!("resuming");
        if let Some(m) = record.snapshot.as_object_mut() { m.remove("error"); m.remove("blocker"); }
        push_log(record, "resuming", "info", "人工上传文件已补齐，继续安装；安装器会再次校验全部文件。");
        state.persist(&id, record).map_err(unavailable)?;
        task_snapshot(record)
    };
    state.publish(&actor.sub, json!({"type": "task", "task": snapshot}));
    let task = state.clone();
    tokio::spawn(async move {
        let result = task.run_install(&id, &request, import).await;
        task.finish_pack_install(&id, &request, result).await;
        let blocked = task.jobs.lock().ok()
            .and_then(|jobs| jobs.get(&id).map(|r| r.snapshot["status"] == "blocked"))
            .unwrap_or(false);
        let _ = task.mutate(&request.import_id, |r| r.in_use = blocked);
        if !blocked { let _ = std::fs::remove_dir_all(task.dir(&id).join("installer")); }
        drop(permit);
    });
    Ok((StatusCode::ACCEPTED, Json(snapshot)))
}

pub(super) async fn cancel(
    State(state): State<Arc<Coordinator>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let record = state.owned(&id, &actor.sub, "installation")?;
    blocked(&record)?;
    let import_id = record.snapshot["import_id"].as_str().map(str::to_owned);
    // Only idle blocked installations can be cancelled here; a running installer
    // owns its files and cannot be safely removed underneath it.
    let snapshot = {
        let mut jobs = state.jobs.lock().map_err(unavailable)?;
        let record = jobs.get_mut(&id).ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "任务不存在".into()))?;
        blocked(record)?;
        record.snapshot["status"] = json!("cancelled");
        record.snapshot["stage"] = json!("cancelled");
        state.persist(&id, record).map_err(unavailable)?;
        let _ = std::fs::remove_dir_all(state.dir(&id).join("installer"));
        task_snapshot(record)
    };
    if let Some(source) = import_id { let _ = state.mutate(&source, |r| r.in_use = false); }
    state.publish(&actor.sub, json!({"type": "task", "task": snapshot}));
    Ok(Json(snapshot))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha1::{Digest, Sha1};

    fn requirement() -> ManualModRequirement {
        ManualModRequirement {
            project_id: 100, file_id: 2001, name: "Required Mod".into(),
            filename: "required.jar".into(), download_url: "https://www.curseforge.com/projects/100/files/2001".into(),
            reason: "作者限制第三方下载".into(), sha1: Some(format!("{:x}", Sha1::digest(b"good"))),
            size: 4, uploaded: false,
            modrinth_hint: None,
        }
    }

    async fn fixture() -> (super::super::tests::BaseHarness, String, String) {
        let harness = super::super::tests::base_harness().await;
        let state = &harness.coordinator;
        let source = state.create("user:test".into(), "import", json!({})).unwrap()["id"].as_str().unwrap().to_owned();
        state.mutate(&source, |r| { r.worker_active = false; r.in_use = true; r.snapshot["status"] = json!("succeeded"); }).unwrap();
        std::fs::write(state.dir(&source).join("archive.zip"), b"archive").unwrap();
        let job = state.create("user:test".into(), "installation", json!({"import_id": source})).unwrap()["id"].as_str().unwrap().to_owned();
        state.mutate(&job, |r| {
            r.worker_active = false;
            r.snapshot["status"] = json!("blocked");
            r.snapshot["manual_mods"] = json!([requirement()]);
            r.snapshot["install_request"] = json!({"import_id": source, "name": "Manual", "instance_id": "manual", "agree_eula": true});
        }).unwrap();
        (harness, source, job)
    }

    fn actor() -> Actor { Actor { sub: "user:test".into(), username: "test".into() } }

    #[tokio::test]
    async fn uploads_require_exact_identity_and_are_durable() {
        let (harness, source, job) = fixture().await;
        let state = harness.coordinator.clone();
        let error = upload(State(state.clone()), Extension(actor()), Path((job.clone(), 2001)), axum::body::Bytes::from_static(b"evil")).await.err().unwrap();
        assert_eq!(error.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!state.dir(&job).join("installer/manual-mods/2001.jar").exists());
        let error = upload(State(state.clone()), Extension(actor()), Path((job.clone(), 9999)), axum::body::Bytes::from_static(b"good")).await.err().unwrap();
        assert_eq!(error.0, StatusCode::NOT_FOUND);
        let error = upload(State(state.clone()), Extension(Actor { sub: "another".into(), username: "another".into() }), Path((job.clone(), 2001)), axum::body::Bytes::from_static(b"good")).await.err().unwrap();
        assert_eq!(error.0, StatusCode::NOT_FOUND);
        let Json(snapshot) = upload(State(state.clone()), Extension(actor()), Path((job.clone(), 2001)), axum::body::Bytes::from_static(b"good")).await.unwrap();
        assert_eq!(snapshot["manual_mods"][0]["uploaded"], true);
        assert_eq!(snapshot["status"], "blocked");
        let loaded = load_jobs(&state.root);
        assert_eq!(loaded[&job].snapshot["status"], "blocked");
        assert_eq!(loaded[&job].snapshot["manual_mods"][0]["uploaded"], true);
        assert!(loaded[&source].in_use);
        assert!(sweep(&mut loaded.clone(), &state.root).is_empty());
        let Json(cancelled) = cancel(State(state.clone()), Extension(actor()), Path(job.clone())).await.unwrap();
        assert_eq!(cancelled["status"], "cancelled");
        assert!(!state.dir(&job).join("installer").exists());
        assert!(!state.owned(&source, "user:test", "import").unwrap().in_use);
    }

    #[tokio::test]
    async fn incomplete_uploads_cannot_resume_and_blocked_finish_is_not_failure() {
        let (harness, _, job) = fixture().await;
        let state = harness.coordinator.clone();
        state.finish(&job, Err("manual wait".into()));
        assert_eq!(state.owned(&job, "user:test", "installation").unwrap().snapshot["status"], "blocked");
        let error = resume(State(state.clone()), Extension(actor()), Path(job)).await.err().unwrap();
        assert_eq!(error.0, StatusCode::CONFLICT);
        assert_eq!(state.install_gate.available_permits(), 1);
    }
    #[tokio::test]
    async fn global_upload_matches_hash_not_filename_and_reports_unmatched_and_duplicates() {
        let (harness, _, job) = fixture().await;
        let state = harness.coordinator.clone();
        let mut second = requirement();
        second.file_id = 2002;
        second.filename = "other.jar".into();
        second.sha1 = Some(format!("{:x}", Sha1::digest(b"data")));
        state.mutate(&job, |r| r.snapshot["manual_mods"] = json!([requirement(), second])).unwrap();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("x-file-name", "%2E%2E%2Funrelated-name.jar".parse().unwrap());
        let Json(accepted) = upload_matching(State(state.clone()), Extension(actor()), Path(job.clone()), headers.clone(), axum::body::Bytes::from_static(b"good")).await.unwrap();
        assert_eq!(accepted["upload"]["status"], "accepted");
        assert_eq!(accepted["upload"]["matched_file_ids"], json!([2001]));
        assert_eq!(accepted["task"]["manual_mods"][0]["uploaded"], true);
        assert_eq!(accepted["task"]["manual_mods"][1]["uploaded"], false);
        assert_eq!(std::fs::read(state.dir(&job).join("installer/manual-mods/2001.jar")).unwrap(), b"good");
        let Json(unmatched) = upload_matching(State(state.clone()), Extension(actor()), Path(job.clone()), headers.clone(), axum::body::Bytes::from_static(b"evil")).await.unwrap();
        assert_eq!(unmatched["upload"]["status"], "unmatched");
        assert_eq!(unmatched["task"]["manual_mods"][1]["uploaded"], false);
        let Json(duplicate) = upload_matching(State(state.clone()), Extension(actor()), Path(job.clone()), headers.clone(), axum::body::Bytes::from_static(b"good")).await.unwrap();
        assert_eq!(duplicate["upload"]["status"], "already_uploaded");
        let Json(second) = upload_matching(State(state.clone()), Extension(actor()), Path(job.clone()), headers, axum::body::Bytes::from_static(b"data")).await.unwrap();
        assert_eq!(second["upload"]["matched_file_ids"], json!([2002]));
        assert_eq!(second["task"]["manual_mods"][1]["uploaded"], true);
        assert_eq!(second["task"]["status"], "blocked");
    }

    #[test]
    fn project_refresh_changes_display_fields_not_file_identity_or_upload_state() {
        let mut r = requirement(); r.uploaded = true;
        let original_hash = r.sha1.clone();
        r.apply_project(&crate::fetcher::types::CurseForgeProjectMeta { id: 100, slug: "entityculling".into(), name: "Entity Culling".into() });
        assert_eq!(r.name, "Entity Culling");
        assert_eq!(r.download_url, "https://www.curseforge.com/minecraft/mc-mods/entityculling/download/2001");
        assert_eq!(r.file_id, 2001);
        assert_eq!(r.sha1, original_hash);
        assert!(r.uploaded);
    }
    #[tokio::test]
    async fn sync_modrinth_resolves_and_verifies_exact_bytes_or_records_hint() {
        let (harness, _, job) = fixture().await;
        let state = harness.coordinator.clone();
        let mut second = requirement(); second.file_id = 2002; second.sha1 = Some("1111111111111111111111111111111111111111".into());
        state.mutate(&job, |r| r.snapshot["manual_mods"] = json!([requirement(), second])).unwrap();
        let (status, Json(queued)) = sync_modrinth(State(state.clone()), Extension(actor()), Path(job.clone())).await.unwrap();
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(queued["modrinth_sync"]["running"], true);
        let duplicate = sync_modrinth(State(state.clone()), Extension(actor()), Path(job.clone())).await.err().unwrap();
        assert_eq!(duplicate.0, StatusCode::CONFLICT);
        for _ in 0..100 {
            let record = state.owned(&job, "user:test", "installation").unwrap();
            if record.snapshot["modrinth_sync"]["running"] == false {
                let snapshot = record.snapshot;
                assert_eq!(snapshot["manual_mods"][0]["uploaded"], false);
                assert!(snapshot["manual_mods"][0]["modrinth_hint"].as_str().unwrap().contains("未收录"));
                assert!(snapshot["manual_mods"][1]["modrinth_hint"].as_str().unwrap().contains("未收录"));
                assert_eq!(snapshot["modrinth_sync"]["completed"], 2);
                let logs = snapshot["logs"].as_array().unwrap();
                assert!(logs.iter().any(|l| l["message"].as_str().unwrap_or("").contains("[1/2]")));
                assert!(logs.iter().any(|l| l["message"].as_str().unwrap_or("").contains("[2/2]")));
                assert_eq!(snapshot["modrinth_sync_history"][0]["status"], "incomplete");
                assert_eq!(snapshot["modrinth_sync_history"][0]["failed"], 2);
                state.mutate(&job, |r| { for _ in 0..600 { push_log(r, "download_mods", "info", "resumed download"); } }).unwrap();
                let restored = load_jobs(&state.root);
                assert_eq!(restored[&job].snapshot["modrinth_sync_history"][0]["results"][0]["file_id"], 2001);
                assert!(restored[&job].snapshot["modrinth_sync_history"][0]["results"][0]["message"].as_str().unwrap().contains("未收录"));
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("background sync did not finish");
    }


    #[tokio::test]
    async fn raw_upload_route_enforces_body_limit_and_returns_updated_snapshot() {
        use tower::ServiceExt;
        let (harness, _, job) = fixture().await;
        let app = Router::new()
            .route("/manual/:id", post(upload_matching).layer(DefaultBodyLimit::max(4)))
            .layer(Extension(actor()))
            .with_state(harness.coordinator.clone());
        let too_large = axum::http::Request::builder().method("POST")
            .uri(format!("/manual/{job}"))
            .header("Content-Type", "application/octet-stream")
            .body(axum::body::Body::from("oversized")).unwrap();
        assert_eq!(app.clone().oneshot(too_large).await.unwrap().status(), StatusCode::PAYLOAD_TOO_LARGE);
        let correct = axum::http::Request::builder().method("POST")
            .uri(format!("/manual/{job}"))
            .header("Content-Type", "application/octet-stream")
            .body(axum::body::Body::from("good")).unwrap();
        let response = app.oneshot(correct).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let data = axum::body::to_bytes(response.into_body(), 65536).await.unwrap();
        let snapshot: Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(snapshot["task"]["manual_mods"][0]["uploaded"], true);
        assert_eq!(snapshot["task"]["status"], "blocked");
    }

    #[tokio::test]
    async fn multiple_slots_update_independently_and_resume_only_after_all_uploads() {
        let (harness, source, job) = fixture().await;
        let state = harness.coordinator.clone();
        let first = requirement();
        let mut second = requirement(); second.file_id = 2002; second.filename = "second.jar".into();
        state.mutate(&job, |r| r.snapshot["manual_mods"] = json!([first, second])).unwrap();
        let Json(one) = upload(State(state.clone()), Extension(actor()), Path((job.clone(), 2001)), axum::body::Bytes::from_static(b"good")).await.unwrap();
        assert_eq!(one["manual_mods"][0]["uploaded"], true);
        assert_eq!(one["manual_mods"][1]["uploaded"], false);
        assert_eq!(resume(State(state.clone()), Extension(actor()), Path(job.clone())).await.err().unwrap().0, StatusCode::CONFLICT);
        let _ = upload(State(state.clone()), Extension(actor()), Path((job.clone(), 2002)), axum::body::Bytes::from_static(b"good")).await.unwrap();
        let (status, Json(resumed)) = resume(State(state.clone()), Extension(actor()), Path(job.clone())).await.unwrap();
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(resumed["status"], "running");
        // This fixture intentionally has an invalid source archive. Resuming must
        // not bypass real installer errors or fabricate a successful instance.
        for _ in 0..200 {
            let record = state.owned(&job, "user:test", "installation").unwrap();
            if record.snapshot["status"] == "failed" && state.install_gate.available_permits() == 1 {
                assert!(!state.owned(&source, "user:test", "import").unwrap().in_use);
                assert!(state.app.get("manual").await.is_err());
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("resume worker did not finish");
    }

    #[tokio::test]
    async fn background_sync_commits_each_verified_file_and_persists_exact_identity() {
        use crate::fetcher::types::{FetchedModrinthFile, ModrinthFileIdentity};
        let (harness, _, job) = fixture().await;
        let state = harness.coordinator.clone();
        let mut second = requirement();
        second.file_id = 2002; second.filename = "other.jar".into(); second.size = 5;
        second.sha1 = Some(format!("{:x}", Sha1::digest(b"other")));
        state.mutate(&job, |r| r.snapshot["manual_mods"] = json!([requirement(), second.clone()])).unwrap();
        for (req, bytes) in [(requirement(), b"good".to_vec()), (second, b"wrong".to_vec())] {
            harness.fetcher.register_exact_modrinth_file(FetchedModrinthFile {
                bytes, identity: ModrinthFileIdentity { project_id: "project".into(), version_id: "version".into(), sha1: req.sha1.unwrap(), size: req.size, environment: Some("client_only".into()) },
            }).await;
        }
        let (status, _) = sync_modrinth(State(state.clone()), Extension(actor()), Path(job.clone())).await.unwrap();
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(resume(State(state.clone()), Extension(actor()), Path(job.clone())).await.err().unwrap().0, StatusCode::CONFLICT);
        for _ in 0..200 {
            let record = state.owned(&job, "user:test", "installation").unwrap();
            if record.snapshot["modrinth_sync"]["running"] == false {
                assert_eq!(record.snapshot["status"], "blocked");
                assert_eq!(record.snapshot["manual_mods"][0]["uploaded"], true);
                assert_eq!(record.snapshot["manual_mods"][1]["uploaded"], false);
                assert_eq!(record.snapshot["acquired_platforms"]["2001"]["project_id"], "project");
                let dir = state.dir(&job).join("installer/manual-mods");
                assert_eq!(std::fs::read(dir.join("2001.jar")).unwrap(), b"good");
                assert!(!dir.join("2002.jar").exists());
                let identity: ModrinthFileIdentity = serde_json::from_slice(&std::fs::read(dir.join("2001.modrinth.json")).unwrap()).unwrap();
                assert_eq!(identity.version_id, "version");
                assert_eq!(identity.environment.as_deref(), Some("client_only"));
                let restored = load_jobs(&state.root);
                assert_eq!(restored[&job].snapshot["acquired_platforms"]["2001"]["project_id"], "project");
                assert_eq!(restored[&job].snapshot["modrinth_sync_history"][0]["status"], "incomplete");
                assert_eq!(restored[&job].snapshot["modrinth_sync_history"][0]["succeeded"], 1);
                assert_eq!(restored[&job].snapshot["modrinth_sync_history"][0]["failed"], 1);
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("background sync timed out");
    }

    #[tokio::test]
    async fn live_mb_limit_bounds_upload_body_before_identity_validation() {
        use crate::config::traits::ConfigurableComponent;
        use crate::config::types::ConfigValue;
        use tower::ServiceExt;
        let (harness, _, job) = fixture().await;
        let state = harness.coordinator.clone();
        state.config_store.register_schema("installer", crate::installer::schema::InstallerConfigDef.config_schema()).await.unwrap();
        state.config_store.set("installer", "manual_mod_file_limit_mb", ConfigValue::Integer(1)).await.unwrap();
        let app = Router::new().route("/manual/:id", post(upload_matching_limited))
            .layer(Extension(actor())).with_state(state.clone());
        let request = axum::http::Request::builder().method("POST").uri(format!("/manual/{job}"))
            .body(axum::body::Body::from(vec![0u8; 1024 * 1024 + 1])).unwrap();
        assert_eq!(app.oneshot(request).await.unwrap().status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(state.owned(&job, "user:test", "installation").unwrap().snapshot["manual_mods"][0]["uploaded"], false);
    }
}
