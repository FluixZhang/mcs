//! Stage workers. Metadata resolution never invokes this module's acquisition
//! entry point implicitly. Download completion never invokes publication.
use super::{coordinator::Work, runtime::*, types::*};
use crate::{api_mods::additions as additions, application::{Application, StoredInstance, AppError}, catalog::Catalog,
    mod_scanner::CachedFile, fetcher::{client::UnifiedArtifactFetcher, traits::ArtifactFetcher, types::{ArtifactDownloadOptions, FetcherError, OfficialArtifactOrigin}}};
use additions::{community, staging::StagingDir, storage::StorageDir, types::{InternalArtifact, InternalPlan, Plan, TargetModView, DependencyView, Task, secure_random_token}};
use std::{collections::HashMap, sync::Arc};

// This text is persisted and returned to the browser. Do not include raw URLs,
// response bodies, filesystem paths, or the fetcher's free-form error strings.
const INTEGRITY_REASON: &str = "文件内容与平台提供的校验值不一致";
const CONTENT_MISMATCH: &str = "文件大小或内容与平台记录不符";
const METADATA_TIMEOUT: &str = "检查模组和依赖已超过 30 秒，请稍后重试";
const SELECTION_CHANGED: &str = "实例设置或已安装的模组有变化，请重新选择要添加的模组";

fn acquisition_error(error: FetcherError) -> String {
    let reason = match error {
        FetcherError::HttpStatusError { status, .. } => format!("下载服务返回 HTTP {status}"),
        FetcherError::ChecksumMismatch { .. } => INTEGRITY_REASON.into(),
        FetcherError::HttpError { .. } | FetcherError::NetworkError(_) => "无法从该地址安全地下载文件".into(),
        FetcherError::Io(_) => "无法读写本地暂存文件".into(),
        FetcherError::CacheError(_) => "文件大小检查失败，或无法使用下载缓存".into(),
        _ => "未能下载这个文件".into(),
    };
    format!("下载失败：{reason}。可以重试，也可以上传对应版本的文件。")
}

/// False means the worker must drain without recording a file failure or success.
fn apply_file_result(target: &mut super::candidate::Candidate, acquired: Result<(String, String, Option<PlatformIdentity>), String>,
    mr: bool, cancelled: bool) -> bool {
    if cancelled { return false; }
    match acquired {
        Ok((sha1, sha512, alternative)) => {
            target.file.state = FileState::Verified; target.file.observed_hashes = Some(Hashes { sha1: Some(sha1), sha512: Some(sha512) });
            target.file.acquired_via = Some(if mr { AcquiredVia::ModrinthExact } else { AcquiredVia::OfficialDownload });
            target.file.acquired_identity = alternative; target.file.reason_code = None; target.file.message = None;
        }
        Err(message) => {
            target.file.state = FileState::AwaitingFile;
            target.file.reason_code = Some(if target.restricted { "distribution_restricted" } else { "download_unavailable" }.into());
            target.file.message = Some(message);
        }
    }
    true
}

type Updater = Arc<dyn Fn(Box<dyn FnOnce(&mut Task) + Send>) + Send + Sync>;
fn updater(work: &Work) -> Updater {
    let job = work.admission.job.clone();
    Arc::new(move |f| { job.update(f); })
}
pub(super) async fn metadata(mut work: Work, app: Arc<Application>, instance: StoredInstance, optional: Vec<String>, catalog: Catalog) {
    let mut graph = work.batch.record.lock().unwrap().graph.clone();
    let mut cancel = work.admission.job.cancel_rx();
    let catalog = catalog.with_acquisition_budget(&work.batch.budget);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut audit_started = false;
    let mut label_records = None;
    let mut checked_mc = String::new();
    let operation = async {
        let id = &instance.metadata.id;
        community::begin_task_audit(&app, id, &work.admission.root, &work.receipt.view.task_id,
            "mod_add_metadata", "正在检查所选模组和依赖，此步骤不会下载文件".into(), serde_json::json!({"batch_id": work.receipt.view.batch_id})).await?;
        audit_started = true;
        let work_ref = &work;
        let app_ref = &app;
        let (records, known, mc_version) = app.mod_task_admission(id, &work.admission.root, |current| async move {
            if spec(&current).map_err(AppError::Invalid)? != work_ref.batch.record.lock().unwrap().environment_spec {
                return Err(AppError::Conflict("context_stale".into()));
            }
            let ctx = metadata_context(&current);
            let native = &app_ref.mod_operations().native;
            let records = native.records(&ctx).await.map_err(AppError::Invalid)?;
            let known = native.has_sync_revision(&ctx).await.map_err(AppError::Invalid)?
                && records.iter().all(|r| r.hashes.is_valid() && r.missing_ms.is_none() && r.enabled == r.file.ends_with(".jar"));
            Ok((records, known, ctx.mc_version))
        }).await.map_err(|e| e.to_string())?;
        let physical: HashMap<_, _> = records.iter().map(|r| (r.file.clone(), r.hashes.sha512.clone())).collect();
        let known = known && physical.len() == records.len();
        let binding = known.then(|| physical_key(&physical));
        {
            let mut record = work.batch.record.lock().unwrap();
            if record.preview_physical.as_ref().is_some_and(|old| binding.as_ref() != Some(old)) { return Err("context_stale".into()); }
            record.preview_physical = binding;
        }
        checked_mc = mc_version;
        let result = graph.rebuild(&catalog, &optional, &checked_mc, instance.metadata.loader, &records, known,
            &work.admission.job.cancel_rx()).await;
        label_records = Some(records);
        result
    };
    let mut result: Result<(), String> = tokio::select! {
        _ = cancel.wait_for(|v| *v) => Err("操作已取消".into()),
        result = tokio::time::timeout_at(deadline, operation) => result.unwrap_or_else(|_| Err(METADATA_TIMEOUT.into())),
    };
    graph.fill_publisher_names();
    if let Some(records) = &label_records {
        let names_deadline = deadline.min(tokio::time::Instant::now() + std::time::Duration::from_secs(1));
        tokio::select! {
            _ = cancel.wait_for(|v| *v) => (),
            _ = tokio::time::timeout_at(names_deadline, graph.supplement_names(&catalog, records)) => (),
        }
    }
    // Share a bounded diagnostic between the failed request and its audit log.
    // Project IDs are validated catalog identifiers; never log upstream error text or titles.
    let compatibility = result.as_ref().err().filter(|e| e.as_str() == super::planner::NO_COMPATIBLE_DEPENDENCY)
        .and_then(|_| graph.nodes.iter().find(|n| n.item.metadata_state == MetadataState::Failed))
        .and_then(|n| {
            let project = n.item.project_id.as_deref()?;
            let mc = &checked_mc;
            let mc = if mc.len() <= 64 && mc.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)) { mc.as_str() } else { "当前版本" };
            let loader = instance.metadata.loader.map(crate::mod_platform::loader_name).unwrap_or("未指定加载器");
            let (role, action) = if n.item.role == Role::Optional { ("可选依赖", "请取消勾选此项，或点「取消添加」后重新选择主模组版本。") }
                else { ("必需前置", "此项不能跳过，请点「取消添加」，再选择其他主模组版本。") };
            Some(format!("{} {role}（项目 {project}）没有可确认兼容 Minecraft {mc} / {loader} 的版本。{action}", graph.platform.name()))
        });
    if let Some(reason) = &compatibility { result = Err(reason.clone()); }
    if audit_started {
        let summary = if *cancel.borrow() { "检查已取消，未下载文件".into() } else { match &result {
            Ok(_) => {
                let selected = graph.nodes.iter().filter(|node| node.item.selected).count();
                let needed = graph.files().len();
                format!("已检查 {selected} 个所选模组，预计需要获取 {needed} 个文件；尚未下载")
            }
            Err(error) if error.contains("context_stale") => SELECTION_CHANGED.into(),
            Err(error) if error == METADATA_TIMEOUT => METADATA_TIMEOUT.into(),
            Err(_) if compatibility.is_some() => format!("{} 未下载文件。", compatibility.as_deref().unwrap_or_default()),
            Err(_) => "未能完成模组和依赖检查，未下载文件；请查看选择列表中的提示".into(),
        }};
        work.write_log(&app, &[summary], true).await;
    }
    {
        let mut record = work.batch.record.lock().unwrap();
        if result.is_ok() { record.selection_token = Some(secure_random_token()); }
        record.graph = graph;
    }
    match result {
        Ok(_) => work.finish(BatchPhase::SelectionReady, None),
        Err(error) if error.contains("context_stale") => work.finish(BatchPhase::Stale, Some(("context_stale", SELECTION_CHANGED.into()))),
        Err(error) => work.finish(BatchPhase::SelectionReady, Some(("metadata_unavailable", error))),
    }
}

pub(super) async fn snapshot(work: &Work, app: &Arc<Application>, first: bool) -> Result<(StoredInstance, Vec<CachedFile>, HashMap<String, String>), String> {
    let id = work.receipt.view.batch_id.clone();
    let instance_id = work.admission.job.view().instance_id;
    if *work.admission.job.cancel_rx().borrow() { return Err("操作已取消".into()); }
    let (instance, records, physical) = if first {
        // The selection token was durably consumed before entering this worker.
        work.admission.svc.initialize(app, &instance_id).await?;
        community::preparation_snapshot(app, &instance_id, &work.admission.root, &work.receipt.view.task_id,
            work.admission.job.cancel_rx(), &updater(work)).await?
    } else { community::verified_snapshot(app, &instance_id, &work.admission.root).await? };
    let mut graph = work.batch.record.lock().unwrap().graph.clone();
    let before: Vec<_> = graph.nodes.iter().map(|n| (n.item.item_id.clone(), n.item.needs_acquisition)).collect();
    graph.check_installed(&records, true)?;
    graph.check_conflicts(&records, true)?;
    if graph.nodes.iter().map(|n| (n.item.item_id.clone(), n.item.needs_acquisition)).collect::<Vec<_>>() != before {
        return Err("重新检查后，需要获取的文件与之前的选择不同。请重新选择并确认。".into());
    }
    let fingerprint = {
        let instance = instance.clone();
        let root = work.admission.root.try_clone().map_err(|e| e.to_string())?;
        // Never abandon this blocking read on cancellation: work owns admission
        // and root until the exact reader joins.
        tokio::task::spawn_blocking(move || community::environment_fingerprint(&instance, &root)).await.map_err(|e| e.to_string())??
    };
    let mut record = work.batch.record.lock().unwrap();
    if !record.matches(&instance, &work.admission.root, &record.actor_sub) || record.batch_id != id
        || spec(&instance)? != record.environment_spec { return Err("实例或启动设置已更改，请重新选择模组".into()); }
    let actual = physical_key(&physical);
    if record.preview_physical.as_ref().is_some_and(|old| old != &actual)
        || record.acquisition_physical.as_ref().is_some_and(|old| old != &actual)
        || record.acquisition_environment.as_ref().is_some_and(|old| old != &fingerprint) { return Err("模组文件或运行环境已更改，请重新选择模组".into()); }
    if first {
        record.acquisition_physical = Some(actual); record.acquisition_environment = Some(fingerprint);
        record.save(&work.admission.root)?;
    } else if record.acquisition_physical.is_none() || record.acquisition_environment.is_none() { return Err("缺少上次的文件检查记录，请重新选择模组".into()); }
    Ok((instance, records, physical))
}

pub(super) async fn acquire(mut work: Work, app: Arc<Application>, first: bool, file_ids: Vec<String>, mr: bool, catalog: Catalog) {
    let mut audit_started = false;
    let result = async {
        let instance_id = work.admission.job.view().instance_id;
        community::begin_task_audit(&app, &instance_id, &work.admission.root, &work.receipt.view.task_id,
            "mod_add_acquire", "正在获取你确认的文件，这一步不会安装模组".into(), serde_json::json!({"batch_id":work.receipt.view.batch_id,"modrinth_exact":mr})).await?;
        audit_started = true;
        snapshot(&work, &app, first).await?;
        let files = work.batch.record.lock().unwrap().graph.files();
        if files.is_empty() { return finalize(&mut work, &app).await; }
        if work.admission.staging.is_none() {
            if !first { return Err("之前暂存的文件已不可用，请重新选择模组".into()); }
            let size = files.iter().map(|f| f.expected_size.unwrap_or(0)).sum();
            work.admission.staging = Some(StagingDir::create_with_root(&work.admission.root, &work.receipt.view.task_id, size)?);
        }
        let catalog = catalog.with_acquisition_budget(&work.batch.budget);
        work.admission.job.update(|t| {
            t.phase = "acquiring".into(); t.current_file = None; t.total = files.len();
            t.completed = files.iter().filter(|f| f.state == FileState::Verified).count();
        });
        for (index, file) in files.iter().enumerate() {
            if *work.admission.job.cancel_rx().borrow() { return Err("操作已取消".into()); }
            if file.state == FileState::Verified || (!first && !file_ids.contains(&file.file_id)) { continue; }
            let method = if mr { AcquisitionMethod::ModrinthExact } else { AcquisitionMethod::OfficialDownload };
            if !file.allowed_methods.contains(&method) { continue; }
            work.admission.job.update(|t| { t.current_file = Some(file.filename.clone()); });
            work.write_log(&app, &[format!("开始获取：{}", file.filename)], false).await;
            let candidate = work.batch.record.lock().unwrap().graph.nodes.iter().filter_map(|n| n.candidate.as_ref())
                .find(|c| c.file.file_id == file.file_id).cloned().ok_or("找不到所选版本的文件")?;
            let acquired = async {
                let (url, origin, alternative) = if mr {
                    let hash = file.expected_hashes.sha1.as_deref().ok_or("平台没有提供匹配文件所需的校验值")?;
                    let expected_size = file.expected_size.ok_or("缺少文件大小")?;
                    let mut cancel = work.admission.job.cancel_rx();
                    let exact = tokio::select! {
                        _ = cancel.wait_for(|v| *v) => return Err("操作已取消".into()),
                        result = tokio::time::timeout(std::time::Duration::from_secs(30), catalog.raw_modrinth_exact_file(hash, expected_size)) =>
                            result.map_err(|_| "查找相同的 Modrinth 文件超时，请重试")?.map_err(|e| e.message.to_owned())?,
                    };
                    (exact.2, OfficialArtifactOrigin::Modrinth, Some(PlatformIdentity { provider: Platform::Modrinth, project_id: exact.0, version_id: exact.1 }))
                } else {
                    (candidate.url.clone().ok_or("缺少下载地址")?, match file.identity.provider {
                        Platform::Modrinth => OfficialArtifactOrigin::Modrinth, Platform::Curseforge => OfficialArtifactOrigin::CurseForge }, None)
                };
                let temporary = StagingDir::create_with_root(&work.admission.root, &format!("{}-{index}", work.receipt.view.task_id), file.expected_size.ok_or("缺少文件大小")?)?;
                let expected = file.expected_hashes.sha1.as_deref().map(|h| ("sha1", h))
                    .or_else(|| file.expected_hashes.sha512.as_deref().map(|h| ("sha512", h))).ok_or("平台没有提供文件校验值")?;
                let fetcher = UnifiedArtifactFetcher::new(app.config_store(), None);
                {
                    let bytes = work.batch.transfer.begin(&file.filename);
                    let callback = bytes.clone();
                    let destination = temporary.file_path(&file.filename);
                    let cancel = work.admission.job.cancel_rx();
                    // Numeric callbacks only: the fetcher's free-form logs may contain URLs.
                    let fetch = fetcher.fetch_artifact_with_options(&url, Some(expected), &file.filename, &destination,
                        Some(Box::new(move |offset, total| callback.update(offset, total))),
                        ArtifactDownloadOptions { max_bytes: file.expected_size.unwrap(), reject_redirects: false, official_origin: Some(origin),
                            cancelled: Some(Arc::new({ let rx = cancel.clone(); move || *rx.borrow() })), log: None });
                    let job_work = &work;
                    let app = &app;
                    super::transfer::monitor(fetch, &bytes, cancel, |sample| async move {
                        job_work.write_log(app, &[sample.message(&file.filename)], false).await;
                    }).await?.map_err(acquisition_error)?;
                }
                temporary.ensure_single_link_regular(&file.filename)?;
                let opened = temporary.open_read(&file.filename).map_err(|e| e.to_string())?;
                let (size, sha1, sha512) = tokio::task::spawn_blocking(move || community::staged_hashes(opened)).await.map_err(|e| e.to_string())??;
                if !candidate.matches(size, &sha1, &sha512) { return Err(CONTENT_MISMATCH.into()); }
                if *work.admission.job.cancel_rx().borrow() { return Err("操作已取消".into()); }
                move_file(&temporary, &file.filename, work.admission.staging.as_ref().ok_or("找不到暂存文件，请重新选择模组")?, &file.filename)?;
                Ok::<_, String>((sha1, sha512, alternative))
            }.await;
            let verified = acquired.is_ok();
            // Never interpolate acquisition errors here: some pre-transfer failures
            // include platform details, private staging paths or metadata.
            let outcome = match acquired.as_ref().err().map(String::as_str) {
                None => "已校验并暂存",
                Some(CONTENT_MISMATCH) => "文件大小或内容与平台记录不符，未安装",
                Some(message) if message.contains(INTEGRITY_REASON) => "文件内容与平台记录不符，未安装",
                Some(_) => "获取或校验失败，未安装；请查看文件状态",
            };
            {
                let mut record = work.batch.record.lock().unwrap();
                // A cancelled transfer is not an upstream failure requiring a manual
                // file. Leave the file alone; Work::drop records cancellation and drains staging.
                let cancelled = record.cancel_requested || *work.admission.job.cancel_rx().borrow();
                let target = record.graph.nodes.iter_mut().filter_map(|n| n.candidate.as_mut()).find(|c| c.file.file_id == file.file_id).unwrap();
                if !apply_file_result(target, acquired, mr, cancelled) { return Ok(BatchPhase::Cancelled); }
                record.save(&work.admission.root)?;
            }
            work.admission.job.update(|t| { t.current_file = None; if verified { t.completed += 1; } });
            work.write_log(&app, &[format!("{outcome}：{}", file.filename)], false).await;
        }
        {
            let mut record = work.batch.record.lock().unwrap();
            for candidate in record.graph.nodes.iter_mut().filter(|n| n.item.selected && n.item.needs_acquisition == Some(true)).filter_map(|n| n.candidate.as_mut()) {
                if candidate.file.state == FileState::Pending { candidate.file.state = FileState::AwaitingFile; }
            }
        }
        finalize(&mut work, &app).await
    }.await;
    if audit_started {
        let cancelled = *work.admission.job.cancel_rx().borrow();
        let summary = if cancelled { "获取已取消，未安装文件" } else { match &result {
            Ok(BatchPhase::AwaitingFiles) => "部分文件仍需补齐，未安装文件",
            Ok(BatchPhase::FinalReview) => "文件检查完成，请查看安装计划；尚未安装",
            Ok(BatchPhase::Completed) => "所需文件均已存在，无需安装",
            Ok(BatchPhase::Cancelled) => "获取已取消，未安装文件",
            _ => "文件获取或检查未完成，未安装文件；请查看任务详情",
        }};
        work.write_log(&app, &[summary.into()], true).await;
    }
    match result {
        Ok(BatchPhase::Cancelled) => (), // Work::drop finalizes cancellation, not success.
        Ok(phase) => work.finish(phase, None),
        Err(error) => work.finish(BatchPhase::Stale, Some(("context_stale", error))),
    }
}

pub(super) async fn finalize(work: &mut Work, app: &Arc<Application>) -> Result<BatchPhase, String> {
    let record = work.batch.record.lock().unwrap().clone();
    let files = record.graph.files();
    if files.iter().any(|f| f.state != FileState::Verified) { return Ok(BatchPhase::AwaitingFiles); }
    if files.is_empty() {
        work.batch.record.lock().unwrap().issues.push(IssueView { code: "already_satisfied".into(),
            message: "所需文件均已存在，无需安装".into(), severity: Severity::Info,
            scope: Scope::Commit, item_ids: vec![], requires_acknowledgement: false });
        return Ok(BatchPhase::Completed);
    }
    work.admission.job.update(|t| t.phase = "inspecting".into());
    work.batch.record.lock().unwrap().phase = BatchPhase::Inspecting;
    let (instance, records, physical) = snapshot(work, app, false).await?;
    let staging = work.admission.staging.as_ref().ok_or("找不到暂存文件，请重新选择模组")?;
    let artifacts: Vec<InternalArtifact> = record.graph.nodes.iter().filter(|n| n.item.selected && n.item.needs_acquisition == Some(true)).map(|n| {
        let candidate = n.candidate.as_ref().ok_or("找不到所选模组的文件信息")?;
        let mut artifact = candidate.artifact(n.item.role != Role::Root)?;
        let hashes = candidate.file.observed_hashes.as_ref().ok_or("实际文件尚未验证")?;
        artifact.sha1 = hashes.sha1.clone(); artifact.sha512 = hashes.sha512.clone();
        artifact.relation = if n.item.role == Role::Root { None } else { Some(if n.item.locked { "required" } else { "optional" }.into()) };
        artifact.staged_path = Some(staging.file_path(&artifact.file_name));
        Ok(artifact)
    }).collect::<Result<_, String>>()?;
    let environment = record.acquisition_environment.clone().ok_or("缺少服务器运行环境的检查结果，请重新选择模组")?;
    let results = community::validate_staged(work.admission.root.try_clone().map_err(|e| e.to_string())?, staging.descriptor().map_err(|e| e.to_string())?,
        artifacts.clone(), instance.clone(), records, environment.clone(), ()).await?;
    let root = record.graph.nodes[0].candidate.as_ref().ok_or("找不到所选模组的版本信息")?;
    let plan_id = format!("plan-{}", secure_random_token());
    let dependencies = record.graph.nodes.iter().skip(1).filter(|n| n.item.selected || n.optional_offered || n.item.user_selected).map(|n| DependencyView {
        id: n.item.project_id.clone().unwrap_or_else(|| n.item.item_id.clone()), name: n.item.name.clone(),
        icon_url: None, version_range: n.item.identity.as_ref().map(|i| i.version_id.clone()),
        relation: if n.item.locked { "required" } else { "optional" }.into(), required: n.item.locked,
        state: if n.item.needs_acquisition == Some(false) { "satisfied" } else if n.item.selected { "missing" } else { "unknown" }.into(),
        satisfied_by: n.item.satisfied_by.clone(), file: n.candidate.as_ref().map(|c| c.file.filename.clone()), reason: None,
        will_install: n.item.selected && n.item.needs_acquisition == Some(true),
    }).collect();
    let mut plan = InternalPlan {
        squaremap_config_revision: None, source_batch_id: Some(record.batch_id.clone()), source_task_id:None,
        plan: Plan { squaremap_config: None, plan_id: plan_id.clone(), confirmation_token: secure_random_token(), expires_at_ms: record.expires_at_ms.min(super::super::now_ms() + 600_000),
            include_dependencies: true, target_mod: TargetModView { provider: Some(root.file.identity.provider.name().into()), project_id: Some(root.file.identity.project_id.clone()),
                version_id: Some(root.file.identity.version_id.clone()), name: record.graph.nodes[0].item.name.clone().unwrap_or_else(|| root.file.identity.project_id.clone()),
                file_name: root.file.filename.clone(), size_bytes: root.file.expected_size.unwrap_or(0), sha512: root.file.observed_hashes.as_ref().and_then(|h| h.sha512.clone()),
                loader: instance.metadata.loader.map(|l| format!("{l:?}").to_lowercase()), game_versions: vec![instance.metadata.mc_version.clone()] },
            install_items: vec![], dependencies, risks: vec![], warnings: vec![], blockers: vec![] },
        artifacts, instance_id: record.instance_id.clone(), instance_dev: record.instance_dev, instance_ino: record.instance_ino,
        instance_created_at: record.instance_created_at, actor_sub: Some(record.actor_sub), preparation_blockers: vec![], preparation_risks: vec![],
        environment_fingerprint: environment, physical_hashes: physical, created_at_ms: super::super::now_ms(), committed: false, execution_task_id: None,
    };
    for issue in record.graph.issues.iter().filter(|i| i.requires_acknowledgement) {
        community::merge_risk(&mut plan.preparation_risks, &issue.code, issue.message.clone());
    }
    if record.install_intent == Some(InstallIntent::WorldSquaremap) && record.graph.nodes[0].item.selected
        && record.graph.nodes[0].item.needs_acquisition == Some(true) {
        let preview = if additions::terrain::authorized(&plan, &results) {
            additions::terrain::preview(&work.admission.root)
        } else { Err("未验证到所选 squaremap 制品".into()) };
        match preview {
            Ok(p) => { plan.plan.squaremap_config = Some(p.view); plan.squaremap_config_revision = Some(p.revision); }
            Err(e) => {
                plan.preparation_blockers.push(format!("squaremap/config.yml：{}", e));
                plan.plan.squaremap_config = Some(additions::terrain::blocked_view(&e));
            }
        }
    }
    community::apply_validation(&mut plan, &results);
    if *work.admission.job.cancel_rx().borrow() { return Err("操作已取消".into()); }
    snapshot(work, app, false).await?;
    {
        // Persist the bounded plan leaf before creating it: an interrupted write
        // remains reachable by authorized cleanup without a directory scan.
        let mut state = work.batch.record.lock().unwrap();
        state.plan_id = Some(plan_id.clone()); state.expires_at_ms = plan.plan.expires_at_ms;
        state.save(&work.admission.root)?;
    }
    work.admission.job.update(|task| task.plan_id = Some(plan_id.clone()));
    StorageDir::open_with_root(&work.admission.root, true).map_err(|e| e.to_string())?.ok_or("计划目录不存在")?
        .write_json(&format!("plan-{plan_id}.json"), &plan, RECORD_CAP).map_err(|e| e.to_string())?;
    let staging = work.admission.staging.take().ok_or("找不到暂存文件，请重新选择模组")?;
    work.admission.svc.retain_plan(&work.admission.job, &plan.plan, staging)?;
    let mut state = work.batch.record.lock().unwrap();
    state.plan_id = Some(plan_id); state.expires_at_ms = plan.plan.expires_at_ms;
    Ok(BatchPhase::FinalReview)
}

#[cfg(test)]
mod tests;

pub(super) fn move_file(from: &StagingDir, source: &str, to: &StagingDir, destination: &str) -> Result<(), String> {
    use std::{ffi::CString, os::fd::AsRawFd};
    additions::validation::validate_mod_file_name(source)?; additions::validation::validate_mod_file_name(destination)?;
    let src = from.descriptor().map_err(|e| e.to_string())?;
    let dst = to.descriptor().map_err(|e| e.to_string())?;
    let source = CString::new(source).map_err(|e| e.to_string())?;
    let destination = CString::new(destination).map_err(|e| e.to_string())?;
    if unsafe { libc::renameat2(src.as_raw_fd(), source.as_ptr(), dst.as_raw_fd(), destination.as_ptr(), libc::RENAME_NOREPLACE) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}
