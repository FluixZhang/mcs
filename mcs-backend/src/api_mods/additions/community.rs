//! Community mod prepare and install execution workers.
//!
//! Enforces:
//! 1. Downloads strictly OUTSIDE the `mod_files_write` lifecycle gate.
//! 2. CAS single-link regular file isolation before moving into `mods/`.
//! 3. Bounded recursive required dependency resolution (optional display-only).
//! 4. Strict physical inventory verification before commit (aborts on external mutations).
//! 5. Cancellation checkpoints at gate entry and between file transfers.
//! 6. Persistent CommitJournal to detect interrupted commits across restarts.
//! 7. Honest partial failure recording (cancel/drop NEVER deletes already published files in `mods/`).
//! 8. Deep modmeta validation of every downloaded JAR against instance MC/loader/environment.
//! 9. Atomic publish using `renameat2(..., RENAME_NOREPLACE)`; no silent fs overwriting.

#[cfg(test)]
use super::resolver::{InstalledModRecord, InstalledPlatformIdentity, Resolver};
use super::staging::StagingDir;
use super::storage;
use super::types::{CommitJournal, InstallItemView, InternalArtifact, InternalPlan, RiskView, Task, TaskStatus, MAX_SINGLE_FILE_BYTES};
#[cfg(test)]
use super::types::{Plan, PrepareRequest, MAX_PLAN_ITEMS, MAX_PLAN_TOTAL_BYTES};
use super::validation::{validate_jar_batch, validate_mod_file_name, ArtifactValidation, JarArtifact, ValidationEnvironment};
use crate::application::{AppError, Application, StoredInstance};
#[cfg(test)]
use crate::fetcher::client::UnifiedArtifactFetcher;
#[cfg(test)]
use crate::fetcher::traits::ArtifactFetcher;
#[cfg(test)]
use crate::fetcher::types::{ArtifactDownloadOptions, OfficialArtifactOrigin};
use crate::mod_scanner::CachedFile;
use serde_json::json;
use std::collections::HashMap;
use std::ffi::CString;
use std::os::fd::AsRawFd;
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

type Updater = Arc<dyn Fn(Box<dyn FnOnce(&mut Task) + Send>) + Send + Sync>;

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[cfg(test)]
pub fn scan_physical_inventory(mods_dir: &Path) -> Result<HashMap<String, String>, String> {
    super::inventory::at_path(mods_dir)
}

pub fn check_cached_inventory(records: &[CachedFile], physical: &HashMap<String, String>) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for record in records {
        if !seen.insert(&record.file) || record.missing_ms.is_some() || !record.hashes.is_valid()
            || physical.get(&record.file).is_none_or(|hash| !hash.eq_ignore_ascii_case(&record.hashes.sha512))
            || record.parser_version != crate::mod_scanner::PARSER_VERSION
            || record.enabled != record.file.ends_with(".jar") {
            return Err("模组缓存与真实文件清单不一致，请先完成扫描后重新准备".into());
        }
    }
    if seen.len() != physical.len() { return Err("模组缓存未覆盖全部物理文件，请先完成扫描".into()); }
    Ok(())
}

/// The application gate binds cache lookup and physical snapshot to the admitted incarnation.
/// A failed/absent/stale scanner result is never replaced with an empty inventory.
pub async fn begin_task_audit(app: &Arc<Application>, id: &str, root: &std::fs::File, task: &str, kind: &str, message: String, mut details: serde_json::Value) -> Result<(), String> {
    if let Some(operation)=app.mod_operations().additions.operation_for_task(id,task) {
        details["unified_operation_id"]=json!(operation);
        details["operation_log_owned"]=json!(true); details["log_kind"]=json!("scan");
    }
    app.mod_task_admission(id, root, |_| async {
        app.begin_scan_log(id, task, &format!("{message}\n")).await?;
        app.mod_operations().additions.note_local_log_created(task,task).map_err(AppError::Invalid)?;
        app.record_mod_event(id, kind, message, Some(task.into()), details).await
    }).await.map_err(|e| e.to_string())
}

async fn schedule_diagnosis(app: &Arc<Application>, id: &str, root: &std::fs::File, source_task:&str) -> Result<(), String> {
    // Schedule follow-up sync + diagnosis in the background without blocking
    // install completion on the full scan. Bind the parent unified operation ID
    // before the install admission drains so the follow-up tasks stay linked.
    let ops = app.mod_operations();
    let parent = ops.additions.operation_for_task(id, source_task);
    let scan = app.mod_metadata_write(id, root, |_| async {
        ops.tasks.prepare_scan(id, source_task, true).map_err(AppError::Conflict)
    }).await.map_err(|e| format!("后续依赖分析调度失败: {e}"))?;
    ops.bind_native_parent(&scan.view(), parent);
    Ok(())
}

fn append_refresh_error(target: &mut Option<String>, error: String) {
    match target { Some(existing) => { existing.push_str("; "); existing.push_str(&error); }, None => *target = Some(error) }
}

type Snapshot = (StoredInstance, Vec<CachedFile>, HashMap<String, String>);
struct ScanNeeded { reason: String, synchronize: bool }

/// Outer errors are admission, cache I/O or physical-inventory failures and are
/// never repaired speculatively. Inner errors require one explicit native scan.
async fn snapshot_readiness(app: &Arc<Application>, id: &str, root: &std::fs::File)
    -> Result<Result<Snapshot, ScanNeeded>, String> {
    app.mod_task_admission(id, root, |instance| async move {
        if storage::pending_commit_with_root(root).map_err(AppError::Invalid)? {
            return Err(AppError::Conflict("实例存在未决提交".into()));
        }
        if app.mod_operations().tasks.busy(id) {
            return Ok(Err(ScanNeeded { reason: "等待正在进行的模组扫描".into(), synchronize: true }));
        }
        let ctx = crate::api_mods::context_from_instance(instance.clone());
        let records = app.mod_operations().native.records(&ctx).await.map_err(AppError::Invalid)?;
        let pinned = root.try_clone().map_err(|e| AppError::Invalid(e.to_string()))?;
        static READERS: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
        let permit = READERS.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(2))).clone()
            .try_acquire_owned().map_err(|_| AppError::Conflict("物理清单核对繁忙".into()))?;
        let physical = tokio::task::spawn_blocking(move || { let _permit = permit; super::inventory::at_root(&pinned) })
            .await.map_err(|e| AppError::Invalid(e.to_string()))?.map_err(AppError::Invalid)?;
        if let Err(error) = check_cached_inventory(&records, &physical) { return Ok(Err(ScanNeeded { reason: error, synchronize: true })); }
        match app.mod_operations().native.installed_facts(&ctx, root, records, &physical).await {
            Ok(records) => Ok(Ok((instance, records, physical))),
            Err(error) => {
                let synchronize = !app.mod_operations().native.has_sync_revision(&ctx).await.map_err(AppError::Invalid)?;
                Ok(Err(ScanNeeded { reason: error, synchronize }))
            }
        }
    }).await.map_err(|e| e.to_string())
}

pub async fn verified_snapshot(app: &Arc<Application>, id: &str, root: &std::fs::File) -> Result<Snapshot, String> {
    snapshot_readiness(app, id, root).await?.map_err(|needed| needed.reason)
}

/// Only NEW prepare/upload may refresh. Select/commit continue to call the
/// strict read-only verifier and can never resurrect an old confirmation.
pub(super) async fn preparation_snapshot(
    app: &Arc<Application>, id: &str, root: &std::fs::File, task: &str,
    mut cancel: watch::Receiver<bool>, updater: &Updater,
) -> Result<Snapshot, String> {
    if *cancel.borrow() { return Err("操作已取消".into()); }
    let needed = match snapshot_readiness(app, id, root).await? {
        Ok(snapshot) => return Ok(snapshot),
        Err(reason) => reason,
    };
    let reason = needed.reason;
    let synchronize = needed.synchronize;
    let scan = app.mod_task_admission(id, root, |_| async {
        if *cancel.borrow() { return Err(AppError::Conflict("操作已取消".into())); }
        if storage::pending_commit_with_root(root).map_err(AppError::Invalid)? {
            return Err(AppError::Conflict("实例存在未决提交".into()));
        }
        // Audit failure is fatal, before any new scan is scheduled. The native
        // source links its own durable Sync/Diagnose events to this actor-bound task.
        app.append_scan_log(id, task, &["需要先扫描已安装的模组，扫描后会重新核对".into()]).await?;
        app.record_mod_event(id, "mod_add_required_scan", "准备所需的模组扫描", Some(task.into()),
            json!({"reason":reason,"source_task":task,"synchronize":synchronize})).await?;
        app.mod_operations().tasks.prepare_scan(id, task, synchronize).map_err(AppError::Conflict)
    }).await.map_err(|e| e.to_string())?;
    let linked = scan.view();
    let link_audit = app.mod_task_admission(id, root, |_| async {
        app.record_mod_event(id, "mod_add_scan_link", "等待确切模组扫描任务", Some(task.into()),
            json!({"diagnose_task":linked.id,"sync_task":linked.depends_on,
                "owned_sync":scan.owned_sync,"owned_diagnostic":scan.owned_diagnostic})).await
    }).await.map_err(|e| e.to_string());
    // Even a failed linking audit must drain jobs already admitted above.
    updater(Box::new(|t| { t.status = TaskStatus::Running; t.phase = "waiting_mod_scan".into(); t.current_file = None; }));
    let wait = scan.wait();
    tokio::pin!(wait);
    let result = tokio::select! {
        result = &mut wait => result,
        _ = async { let _ = cancel.wait_for(|cancelled| *cancelled).await; } => {
            // Borrowing a shared native job does not confer cancellation rights.
            // Keep the additions admission alive until BOTH exact jobs drain.
            updater(Box::new(|t| t.phase = "draining_mod_scan".into()));
            wait.await
        }
    };
    let result = match (result, link_audit) {
        (Err(scan), Err(audit)) => Err(format!("{scan}；扫描关联审计失败：{audit}")),
        (Err(error), _) => Err(error),
        (Ok(()), Err(audit)) => Err(format!("扫描关联审计失败：{audit}")),
        (Ok(()), Ok(())) => Ok(()),
    };
    if *cancel.borrow() {
        return Err(match result { Ok(()) => "操作已取消（必要扫描已结束）".into(),
            Err(error) => format!("操作已取消；{error}") });
    }
    result?;
    updater(Box::new(|t| { t.phase = "verifying_inventory".into(); t.current_file = None; }));
    // No retry loop: races, bad archives, incomplete facts and changed roots fail closed.
    verified_snapshot(app, id, root).await
}

#[cfg(test)]
fn resolver_records(records: &[CachedFile]) -> Vec<InstalledModRecord> {
    records.iter().map(|rec| InstalledModRecord {
        file_name: rec.file.clone(), mod_id: rec.metadata.mod_id.clone(), name: rec.metadata.name.clone(),
        version: rec.metadata.version.clone(), sha1: Some(rec.hashes.sha1.clone()), sha512: Some(rec.hashes.sha512.clone()),
        enabled: rec.enabled, provided_ids: rec.provided.iter().map(|p| p.id.clone()).collect(),
        platforms: rec.enrichment.file_metadata.iter().filter(|matched|
            crate::mod_platform::verified_file_facts(matched, &rec.hashes.sha1, &rec.hashes.sha512, rec.size).is_some())
            .map(|matched| InstalledPlatformIdentity {
                provider: matched.provider.as_str().to_string(), project_id: matched.project_id.clone(),
                file_id: matched.file_id.clone(), version_id: matched.version_id.clone(),
            }).collect(),
    }).collect()
}

pub fn selected_artifacts(plan: &InternalPlan) -> Vec<InternalArtifact> {
    plan.artifacts.iter().filter(|a| !a.is_dependency || plan.plan.include_dependencies).cloned().collect()
}

// Bind confirmation to the pinned instance and launch settings, not to JARs,
// classpaths, argument-file contents or inferred language providers.
fn environment_key(ctx: &crate::api_mods::ModsContext, instance: &StoredInstance, root: &std::fs::File) -> Result<String, String> {
    use std::os::unix::fs::MetadataExt;
    use sha2::{Digest, Sha256};
    let current = crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir)
        .and_then(|directory| directory.metadata()).map_err(|e| e.to_string())?;
    let pinned = root.metadata().map_err(|e| e.to_string())?;
    if (current.dev(), current.ino()) != (pinned.dev(), pinned.ino()) { return Err("运行环境原目录已变化".into()); }
    let spec = &instance.metadata.launch_spec;
    let env: std::collections::BTreeMap<_, _> = spec.env.iter().collect();
    let settings = serde_json::to_vec(&(pinned.dev(), pinned.ino(), &spec.java_path, &spec.working_dir, &spec.jvm_args, env)).map_err(|e| e.to_string())?;
    // Deliberately a different tuple from old plans. Never carry acknowledgements across schemas.
    serde_json::to_string(&(&ctx.mc_version, ctx.loader, &ctx.loader_version, &ctx.java_version, format!("{:x}", Sha256::digest(settings)))).map_err(|e| e.to_string())
}

pub fn environment_fingerprint(instance: &StoredInstance, root: &std::fs::File) -> Result<String, String> {
    environment_key(&crate::api_mods::context_from_instance(instance.clone()), instance, root)
}

pub(super) fn validator_capacity() -> Arc<tokio::sync::Semaphore> {
    static VALIDATORS: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    VALIDATORS.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(2))).clone()
}

// Independent success-path fixtures share this process-wide production quota.
// Isolate only those fixtures, not their real concurrent requests or workers.
#[cfg(test)]
pub(super) async fn lock_validation_fixture() -> tokio::sync::MutexGuard<'static, ()> {
    static FIXTURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    tokio::time::timeout(std::time::Duration::from_secs(30), FIXTURE.lock())
        .await.expect("validation fixture must release its capacity isolation lock")
}

pub async fn validate_staged<T: Send + 'static>(
    root: std::fs::File, staging: std::fs::File, artifacts: Vec<InternalArtifact>, instance: StoredInstance, records: Vec<CachedFile>,
    expected_environment: String,
    keep_alive: T,
) -> Result<Vec<ArtifactValidation>, String> {
    let permit = validator_capacity()
        .try_acquire_owned().map_err(|_| "JAR 校验繁忙，请稍后重试".to_string())?;
    tokio::task::spawn_blocking(move || {
        let _keep_alive = keep_alive;
        let _permit = permit;
        let ctx = crate::api_mods::context_from_instance(instance.clone());
        if environment_key(&ctx, &instance, &root)? != expected_environment { return Err("确认环境已变化，请重新准备".into()); }
        let paths: Vec<_> = artifacts.iter().map(|a| PathBuf::from(format!("/proc/self/fd/{}", staging.as_raw_fd())).join(&a.file_name)).collect();
        let inputs: Vec<_> = artifacts.iter().zip(&paths).map(|(a, path)| JarArtifact { path, file_name: &a.file_name }).collect();
        let results = validate_jar_batch(&inputs, ValidationEnvironment {
            mc_version: &ctx.mc_version, loader: ctx.loader,
        }, &records)?;
        for (artifact, result) in artifacts.iter().zip(&results) {
            // Even a malformed archive must not permit a changed staged payload to be confirmed.
            if !result.sha512.is_empty() && artifact.sha512.as_deref().is_some_and(|hash| !hash.eq_ignore_ascii_case(&result.sha512)) {
                return Err(format!("暂存文件哈希已变化: {}", artifact.file_name));
            }
        }
        if environment_fingerprint(&instance, &root)? != expected_environment { return Err("校验期间运行环境变化".into()); }
        Ok(results)
    }).await.map_err(|e| e.to_string())?
}

pub fn merge_risk(risks: &mut Vec<RiskView>, code: &str, message: String) {
    if let Some(existing) = risks.iter_mut().find(|r| r.code == code) {
        if !existing.message.lines().any(|line| line == message) {
            existing.message.push('\n'); existing.message.push_str(&message);
        }
    } else { risks.push(RiskView { code: code.into(), message }); }
}

pub fn apply_validation(plan: &mut InternalPlan, results: &[ArtifactValidation]) {
    plan.plan.blockers = plan.preparation_blockers.clone();
    plan.plan.risks.clear();
    for risk in &plan.preparation_risks { merge_risk(&mut plan.plan.risks, &risk.code, risk.message.clone()); }
    for result in results {
        for blocker in &result.blockers { plan.plan.blockers.push(format!("{}: {blocker}", result.file_name)); }
        for risk in &result.risks { merge_risk(&mut plan.plan.risks, &risk.code, format!("{}: {}", result.file_name, risk.message)); }
    }
    plan.plan.install_items = selected_artifacts(plan).iter().map(|a| InstallItemView {
        file_name: a.file_name.clone(), size_bytes: a.size_bytes, sha1: a.sha1.clone(), sha512: a.sha512.clone(),
        is_dependency: a.is_dependency, dependency_relation: a.relation.clone(),
    }).collect();
    for dep in &mut plan.plan.dependencies {
        if dep.required && dep.state == "missing" {
            dep.will_install = plan.plan.include_dependencies && dep.file.as_ref().is_some_and(|file| plan.artifacts.iter().any(|a| &a.file_name == file));
            let staged = dep.file.as_ref().is_some_and(|file| plan.artifacts.iter().any(|a| &a.file_name == file));
            dep.reason = Some(if !staged { "没有可信下载制品，需人工补齐；不会按模组 ID 猜测下载来源" }
                else if dep.will_install { "已暂存并校验，将随本次确认安装" }
                else { "已暂存候选但未选择安装，当前选择将保留缺失的必需依赖" }.into());
            if !dep.will_install && plan.plan.target_mod.provider.is_some() {
                merge_risk(&mut plan.plan.risks, "required_dependency_not_installed",
                    format!("平台声明的必需依赖 {} 未安装：{}", dep.id, dep.reason.as_deref().unwrap_or("未选择安装")));
            }
        }
    }
}

pub(super) fn staged_hashes(file: std::fs::File) -> Result<(u64, String, String), String> {
    use sha2::Digest;
    use std::io::Read;
    let mut reader = file.take(MAX_SINGLE_FILE_BYTES + 1);
    let mut sha1 = sha1::Sha1::new();
    let mut sha512 = sha2::Sha512::new();
    let mut size = 0u64;
    let mut buf = [0u8; 65536];
    loop {
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 { break; }
        size += n as u64;
        if size > MAX_SINGLE_FILE_BYTES { return Err("暂存文件超过 256 MiB".into()); }
        sha1.update(&buf[..n]); sha512.update(&buf[..n]);
    }
    Ok((size, format!("{:x}", sha1.finalize()), format!("{:x}", sha512.finalize())))
}

/// Download root + all required candidates before confirmation. Optional artifacts are not fetched.
/// Staging a dependency does NOT select it for publication.
// The replaced prepare endpoint has no production caller; preserve offline regression coverage.
#[cfg(test)]
pub async fn run_community_prepare(
    app: Arc<Application>, instance_id: String, task_id: String, req: PrepareRequest,
    actor_sub: Option<String>, cancel_rx: watch::Receiver<bool>, task_updater: Updater,
    pinned_root: &std::fs::File,
) -> Result<(Plan, StagingDir), String> {
    if *cancel_rx.borrow() { return Err("操作已取消".into()); }
    begin_task_audit(&app, &instance_id, pinned_root, &task_id, "mod_add_prepare",
        format!("准备社区模组 {}：下载暂存候选不等于安装", req.project_id),
        json!({"provider": req.provider, "project_id": req.project_id, "version_id": req.version_id, "include_dependencies": req.include_dependencies, "actor": actor_sub})).await?;
    let (instance, records, physical_hashes) = preparation_snapshot(&app, &instance_id, pinned_root, &task_id, cancel_rx.clone(), &task_updater).await?;
    let installed = resolver_records(&records);
    task_updater(Box::new(|t| { t.status = TaskStatus::Running; t.phase = "resolving_dependencies".into(); }));
    let resolver = Resolver::new(app.config_store(), &installed, &instance.metadata.mc_version, instance.metadata.loader, cancel_rx.clone());
    let resolved = match resolver.resolve_with_failure(&req.provider, &req.project_id, &req.version_id, true).await {
        Ok(resolved) => resolved,
        Err(failure) => {
            if let Some(details) = failure.community_failure {
                task_updater(Box::new(move |task| { task.community_failure = Some(details); }));
            }
            return Err(failure.message);
        }
    };
    let mut artifacts = vec![resolved.target_artifact];
    artifacts.extend(resolved.dependency_artifacts);
    let total = artifacts.iter().try_fold(0u64, |sum, a| sum.checked_add(a.size_bytes)).ok_or("计划大小溢出")?;
    if artifacts.len() > MAX_PLAN_ITEMS || total > MAX_PLAN_TOTAL_BYTES || artifacts.iter().any(|a| a.size_bytes == 0 || a.size_bytes > MAX_SINGLE_FILE_BYTES) {
        return Err("准备期暂存候选超过 32 项/512 MiB 或单文件 256 MiB 限制".into());
    }
    let mut names = std::collections::HashSet::new();
    for a in &artifacts {
        validate_mod_file_name(&a.file_name)?;
        if !names.insert(a.file_name.clone()) { return Err("候选文件名重复".into()); }
    }
    let staging = StagingDir::create_with_root(pinned_root, &task_id, total)?;
    let fetcher = UnifiedArtifactFetcher::new(app.config_store(), None);
    let total_files = artifacts.len();
    for (index, artifact) in artifacts.iter_mut().enumerate() {
        if *cancel_rx.borrow() { return Err("操作已取消".into()); }
        let name = artifact.file_name.clone();
        task_updater(Box::new(move |t| { t.phase = "staging_candidates".into(); t.current_file = Some(name); t.completed = index; t.total = total_files; }));
        let url = artifact.download_url.as_deref().ok_or("候选缺少下载地址")?;
        let sha1 = artifact.sha1.as_deref().ok_or("候选缺少可信 SHA-1")?;
        let dest = staging.file_path(&artifact.file_name);
        fetcher.fetch_artifact_with_options(url, Some(("sha1", sha1)), &artifact.file_name, &dest, None, ArtifactDownloadOptions {
            max_bytes: artifact.size_bytes, reject_redirects: false,
            official_origin: Some(match req.provider.as_str() {
                "modrinth" => OfficialArtifactOrigin::Modrinth,
                "curseforge" => OfficialArtifactOrigin::CurseForge,
                _ => return Err("不支持的下载供方".into()),
            }),
            cancelled: Some(Arc::new({ let rx = cancel_rx.clone(); move || *rx.borrow() })), log: None,
        }).await.map_err(|e| format!("下载 {} 失败: {e}", artifact.file_name))?;
        staging.ensure_single_link_regular(&artifact.file_name)?;
        let file = staging.open_read(&artifact.file_name).map_err(|e| e.to_string())?;
        // The admitted worker and staging lease remain alive until this bounded read drains.
        let (size, actual_sha1, actual_sha512) = tokio::task::spawn_blocking(move || staged_hashes(file))
            .await.map_err(|e| format!("暂存哈希工作线程退出: {e}"))??;
        if size != artifact.size_bytes || !actual_sha1.eq_ignore_ascii_case(sha1)
            || artifact.sha512.as_ref().is_some_and(|h| !actual_sha512.eq_ignore_ascii_case(h)) {
            return Err(format!("制品大小或哈希不匹配: {}", artifact.file_name));
        }
        artifact.sha1 = Some(actual_sha1); artifact.sha512 = Some(actual_sha512); artifact.staged_path = Some(dest);
    }
    let plan_id = format!("plan-{}", super::types::secure_random_token());
    let mut target = resolved.target_mod;
    target.sha512 = artifacts[0].sha512.clone();
    target.size_bytes = artifacts[0].size_bytes;
    let warnings = resolved.warnings;
    let environment_fingerprint = environment_fingerprint(&instance, pinned_root)?;
    let mut plan = InternalPlan {
        squaremap_config_revision: None, source_batch_id: None, source_task_id:None,
        plan: Plan { squaremap_config: None, plan_id: plan_id.clone(), confirmation_token: super::types::secure_random_token(), expires_at_ms: now_ms() + 600_000,
            include_dependencies: req.include_dependencies, target_mod: target, install_items: Vec::new(), dependencies: resolved.dependencies,
            risks: Vec::new(), warnings, blockers: Vec::new() },
        artifacts, instance_id: instance_id.clone(), instance_dev: 0, instance_ino: 0,
        instance_created_at: instance.metadata.created_at.clone(), actor_sub, preparation_blockers: resolved.blockers,
        preparation_risks: resolved.risks, physical_hashes, created_at_ms: now_ms(), committed: false, execution_task_id: None,
        environment_fingerprint,
    };
    use std::os::unix::fs::MetadataExt;
    let metadata = pinned_root.metadata().map_err(|e| e.to_string())?;
    plan.instance_dev = metadata.dev(); plan.instance_ino = metadata.ino();
    // Parse every candidate now; selected-batch resolution below must not inherit unselected providers.
    validate_staged(pinned_root.try_clone().map_err(|e| e.to_string())?, staging.descriptor().map_err(|e| e.to_string())?, plan.artifacts.clone(), instance.clone(), records.clone(), plan.environment_fingerprint.clone(), ()).await?;
    let results = validate_staged(pinned_root.try_clone().map_err(|e| e.to_string())?, staging.descriptor().map_err(|e| e.to_string())?, selected_artifacts(&plan), instance, records, plan.environment_fingerprint.clone(), ()).await?;
    apply_validation(&mut plan, &results);
    if *cancel_rx.borrow() { return Err("操作已取消".into()); }
    let dir = storage::StorageDir::open_with_root(pinned_root, true).map_err(|e| e.to_string())?.ok_or("无法打开计划目录")?;
    dir.write_json(&format!("plan-{plan_id}.json"), &plan, 512 * 1024).map_err(|e| e.to_string())?;
    let public = plan.plan;
    app.mod_metadata_write(&instance_id, pinned_root, |_| async {
        app.finish_scan_log(&instance_id, &task_id, &[format!("准备完成：已暂存 {} 项，当前选择 {} 项，风险 {} 项，阻断 {} 项；尚未安装", plan.artifacts.len(), public.install_items.len(), public.risks.len(), public.blockers.len())]).await
    }).await.map_err(|e| e.to_string())?;
    let view = public.clone();
    task_updater(Box::new(move |t| { t.status = TaskStatus::Succeeded; t.phase = "plan_ready".into(); t.plan_id = Some(view.plan_id.clone());
        t.finished_ms = Some(now_ms()); t.total = view.install_items.len(); t.completed = t.total; t.plan = Some(view); }));
    Ok((public, staging))
}

/// Commit consumes the exact preparation lease; no download/network work occurs here.
pub async fn run_community_install(
    app: Arc<Application>, instance_id: String, task_id: String, plan: InternalPlan,
    upload_staging: Option<StagingDir>, cancel_rx: watch::Receiver<bool>, task_updater: Updater,
    pinned_root: &std::fs::File, acknowledged_risks: Vec<String>,
) -> Result<Vec<String>, String> {
    let log_id = task_id.clone();
    begin_task_audit(&app, &instance_id, pinned_root, &task_id, "mod_install",
        format!("已确认安装 {} 个文件，正在复核", plan.plan.install_items.len()),
        json!({"plan_id": plan.plan.plan_id, "selected_files": plan.plan.install_items, "actor": plan.actor_sub})).await?;
    let preflight = async {
        if *cancel_rx.borrow() { return Err("操作已取消".into()); }
        let (instance, records, physical) = verified_snapshot(&app, &instance_id, pinned_root).await?;
        use std::os::unix::fs::MetadataExt;
        let identity = pinned_root.metadata().map_err(|e| e.to_string())?;
        if plan.instance_id != instance_id || plan.instance_created_at != instance.metadata.created_at
            || plan.instance_dev != identity.dev() || plan.instance_ino != identity.ino() || physical != plan.physical_hashes {
            return Err("实例身份或物理清单已变化，请重新准备".into());
        }
        if environment_fingerprint(&instance, pinned_root)? != plan.environment_fingerprint { return Err("确认环境已变化，请重新准备".into()); }
        let staging_dir = upload_staging.ok_or("准备期暂存租约已失效，请重新准备")?;
        let selected = selected_artifacts(&plan);
        let results = validate_staged(pinned_root.try_clone().map_err(|e| e.to_string())?, staging_dir.descriptor().map_err(|e| e.to_string())?, selected.clone(), instance.clone(), records, plan.environment_fingerprint.clone(), ()).await?;
        if plan.plan.squaremap_config.is_some() != plan.squaremap_config_revision.is_some()
            || (plan.squaremap_config_revision.is_some() && !super::terrain::authorized(&plan, &results)) {
            return Err("地形底图安装与所选制品不匹配，请重新准备".into());
        }
        let mut rechecked = plan.clone();
        apply_validation(&mut rechecked, &results);
        let risk_map = |risks: &[RiskView]| -> std::collections::BTreeMap<String, String> { risks.iter().map(|r| (r.code.clone(), r.message.clone())).collect() };
        if risk_map(&rechecked.plan.risks) != risk_map(&plan.plan.risks) {
            return Err("校验风险已变化，请重新选择/准备并确认新令牌".into());
        }
        if !rechecked.plan.blockers.is_empty() { return Err(rechecked.plan.blockers.join("; ")); }
        for result in &results { result.ensure_publishable(&acknowledged_risks)?; }
        let staged_files: Vec<_> = selected.iter().map(|a| (a.file_name.clone(), staging_dir.file_path(&a.file_name))).collect();
        let root_for_commit = pinned_root.try_clone().map_err(|e| e.to_string())?;
        let staging_fd = staging_dir.descriptor().map_err(|e| e.to_string())?;
        let expected_staged: HashMap<String, String> = plan.artifacts.iter().map(|a| {
            a.sha512.clone().map(|hash| (a.file_name.clone(), hash)).ok_or_else(|| "暂存制品缺少 SHA-512".to_string())
        }).collect::<Result<_, _>>()?;
        if *cancel_rx.borrow() { return Err("操作已取消".into()); }
        Ok((staging_dir, staged_files, root_for_commit, staging_fd, expected_staged))
    }.await;
    let (mut staging_dir, staged_files, root_for_commit, staging_fd, expected_staged) = match preflight {
        Ok(verified) => verified,
        Err(error) => {
            let line = if *cancel_rx.borrow() { "安装已取消，未写入文件" } else { "安装前检查未通过，未写入文件；请查看任务详情" };
            let _ = app.mod_task_admission(&instance_id, pinned_root, |_| async {
                app.finish_scan_log(&instance_id, &log_id, &[line.into()]).await
            }).await;
            return Err(error);
        }
    };
    let append_log = |msg: String| {
        let app = Arc::clone(&app); let inst = instance_id.clone(); let log = log_id.clone();
        async move { let _ = app.mod_task_admission(&inst, pinned_root, |_| async { app.append_scan_log(&inst, &log, &[msg]).await }).await; }
    };
    // Step 2: Acquire lifecycle gate & commit
    task_updater(Box::new(|t| {
        t.phase = "installing".into();
    }));
    let mut lines = vec!["复核通过，准备写入模组目录".into()];
    for artifact in &plan.artifacts {
        if !staged_files.iter().any(|(name, _)| name == &artifact.file_name) {
            lines.push(format!("未选择，跳过：{}", artifact.file_name));
        }
    }
    let _ = app.mod_task_admission(&instance_id, pinned_root, |_| async {
        app.append_scan_log(&instance_id, &log_id, &lines).await
    }).await;

    let config_revision = plan.squaremap_config_revision.clone();
    let mut journal = CommitJournal {
        includes_squaremap_config: config_revision.is_some(),
        task_id: task_id.clone(), plan_id: plan.plan.plan_id.clone(),
        started_ms: now_ms(), finished_ms: None, in_progress: true,
        planned_files: staged_files.iter().map(|(name, _)| name.clone()).collect(),
        changed_files: Vec::new(), failed_files: Vec::new(), refresh_error: None,
    };
    let expected_hashes = plan.physical_hashes.clone();
    let cancel_rx_gate = cancel_rx.clone();
    // Full staging inventory is checked in the blocking publication section below, under the gate.
    let installed_tracker = Arc::new(std::sync::Mutex::new(Vec::new()));
    let installed_for_closure = Arc::clone(&installed_tracker);
    let mut commit_journal = journal.clone();

    let expected_environment = plan.environment_fingerprint.clone();
    let expires_at_ms = plan.plan.expires_at_ms;
    let attempted = Arc::new(std::sync::Mutex::new(None));
    let attempted_in_worker = attempted.clone();
    let commit_result: Result<Vec<String>, (Vec<String>, String)> = app
        .mod_files_write(&instance_id, &pinned_root, move |stored| async move {
            if environment_fingerprint(&stored, &root_for_commit).map_err(AppError::Invalid)? != expected_environment {
                return Err(AppError::Conflict("运行环境在确认后变化，请重新准备".into()));
            }
            tokio::task::spawn_blocking(move || -> Result<Vec<String>, AppError> {
                use crate::instance::manager::{open_relative, require_single_link_regular};
                use std::os::unix::fs::MetadataExt;
                if *cancel_rx_gate.borrow() { return Err(AppError::Conflict("任务已取消".into())); }
                if expires_at_ms <= now_ms() { return Err(AppError::Conflict("确认计划已过期".into())); }
                if storage::pending_commit_with_root(&root_for_commit).map_err(AppError::Invalid)? {
                    return Err(AppError::Conflict("存在未完成的发布记录，请先恢复".into()));
                }
                let current = super::inventory::at_root(&root_for_commit).map_err(AppError::Invalid)?;
                if current != expected_hashes {
                    return Err(AppError::Conflict("模组目录在计划生成后发生变化，请重新确认".into()));
                }
                if super::inventory::from_directory(&staging_fd).map_err(AppError::Invalid)? != expected_staged {
                    return Err(AppError::Conflict("暂存文件在检验后发生变化，拒绝发布".into()));
                }
                if let Some(expected) = &config_revision {
                    if super::terrain::preview(&root_for_commit).map_err(AppError::Invalid)?.revision != *expected {
                        return Err(AppError::Conflict("地图配置已变化，请重新准备".into()));
                    }
                }
                let mods_name = CString::new("mods").unwrap();
                if unsafe { libc::mkdirat(root_for_commit.as_raw_fd(), mods_name.as_ptr(), 0o755) } != 0 {
                    let error = std::io::Error::last_os_error();
                    if error.kind() != std::io::ErrorKind::AlreadyExists { return Err(AppError::Invalid(error.to_string())); }
                }
                let flags = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC;
                let mods_fd = open_relative(&root_for_commit, "mods".as_ref(), flags | libc::O_DIRECTORY)
                    .map_err(|e| AppError::Invalid(e.to_string()))?;
                // Durable intent precedes the first publication. Failure is not ignorable.
                storage::save_commit_journal_with_root(&root_for_commit, &commit_journal).map_err(AppError::Invalid)?;
                super::terrain::publish(&root_for_commit, config_revision.as_deref(), || {
                    for (name, _) in staged_files {
                        if *cancel_rx_gate.borrow() { return Err(AppError::Conflict("发布期间任务被取消，请核对未完成记录".into())); }
                        *attempted_in_worker.lock().unwrap() = Some(name.clone());
                        validate_mod_file_name(&name).map_err(AppError::Invalid)?;
                        for candidate in [name.clone(), format!("{name}.disabled"), format!("{name}.client-only-disabled")] {
                            match open_relative(&mods_fd, candidate.as_ref(), flags) {
                                Ok(_) => return Err(AppError::Conflict(format!("目标或停用变体已存在：{candidate}"))),
                                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                                Err(e) => return Err(AppError::Invalid(e.to_string())),
                            }
                        }
                        let source = open_relative(&staging_fd, name.as_ref(), flags).map_err(|e| AppError::Invalid(e.to_string()))?;
                        require_single_link_regular(&source).map_err(|e| AppError::Invalid(e.to_string()))?;
                        let source_meta = source.metadata().map_err(|e| AppError::Invalid(e.to_string()))?;
                        let leaf = CString::new(name.as_str()).map_err(|e| AppError::Invalid(e.to_string()))?;
                        let result = unsafe { libc::renameat2(staging_fd.as_raw_fd(), leaf.as_ptr(), mods_fd.as_raw_fd(), leaf.as_ptr(), libc::RENAME_NOREPLACE) };
                        if result != 0 {
                            let error = std::io::Error::last_os_error();
                            return Err(AppError::Invalid(if error.raw_os_error() == Some(libc::EXDEV) {
                                "不支持跨文件系统发布；未复制半成品到 mods".into()
                            } else { format!("发布 {name:?} 失败：{error}") }));
                        }
                        // Record the actual rename immediately, including later fsync/audit failures.
                        installed_for_closure.lock().unwrap().push(name.clone());
                        commit_journal.changed_files.push(name.clone());
                        mods_fd.sync_all().map_err(|e| AppError::Invalid(e.to_string()))?;
                        staging_fd.sync_all().map_err(|e| AppError::Invalid(e.to_string()))?;
                        storage::save_commit_journal_with_root(&root_for_commit, &commit_journal).map_err(AppError::Invalid)?;
                        let published = open_relative(&mods_fd, name.as_ref(), flags).map_err(|e| AppError::Invalid(e.to_string()))?;
                        require_single_link_regular(&published).map_err(|e| AppError::Invalid(e.to_string()))?;
                        let after = published.metadata().map_err(|e| AppError::Invalid(e.to_string()))?;
                        if (after.dev(), after.ino(), after.len(), after.mtime(), after.mtime_nsec())
                            != (source_meta.dev(), source_meta.ino(), source_meta.len(), source_meta.mtime(), source_meta.mtime_nsec()) {
                            return Err(AppError::Conflict("发布期间源文件被替换，保留未完成记录等待核对".into()));
                        }
                        *attempted_in_worker.lock().unwrap() = None;
                    }
                    let mut expected_final = expected_hashes.clone();
                    for name in &commit_journal.changed_files {
                        let hash = expected_staged.get(name).ok_or_else(|| AppError::Invalid("已发布文件缺少已确认哈希".into()))?;
                        expected_final.insert(name.clone(), hash.clone());
                    }
                    let final_inventory = super::inventory::at_root(&root_for_commit).map_err(AppError::Invalid)?;
                    if final_inventory != expected_final {
                        return Err(AppError::Conflict("发布后真实文件清单或 SHA-512 不匹配，保留未完成记录等待核对".into()));
                    }
                    commit_journal.in_progress = false;
                    commit_journal.finished_ms = Some(now_ms());
                    storage::save_commit_journal_with_root(&root_for_commit, &commit_journal).map_err(AppError::Invalid)?;
                    Ok(commit_journal.changed_files)
                })
            }).await.map_err(|e| AppError::Invalid(format!("发布工作线程退出：{e}")))?
        }).await.map_err(|e| (installed_tracker.lock().unwrap().clone(), e.to_string()));

    if commit_result.is_ok() {
        staging_dir.commit();
        // The durable completed journal already records the outcome. Leaving it
        // present on cleanup failure is preferable to masking that failure.
        if storage::clear_commit_journal_with_root(&pinned_root).is_err() {
            append_log("文件已写入，但安装记录未能清理".into()).await;
        }
    }

    let mut refresh_error = app.mod_metadata_write(&instance_id, pinned_root, |stored| async move {
        let dir = stored.metadata.instance_dir.clone();
        tokio::task::spawn_blocking(move || crate::mod_operations::storage::Directory::clear_diagnostic_report(&dir))
            .await
            .map_err(|e| AppError::Invalid(e.to_string()))?
            .map_err(|e| AppError::Invalid(e.to_string()))
    }).await.err().map(|e| format!("依赖缓存清理失败: {e}"));

    match commit_result {
        Ok(installed) => {
            let mut lines: Vec<_> = installed.iter().map(|name| format!("已写入：{name}")).collect();
            if journal.includes_squaremap_config { lines.push("已确认地形底图配置：squaremap/config.yml".into()); }
            if refresh_error.is_some() { lines.push("依赖缓存未能刷新".into()); }
            lines.push(format!("模组安装完成，共写入 {} 个文件", installed.len()));
            let _ = app.mod_task_admission(&instance_id, pinned_root, |_| async {
                app.finish_scan_log(&instance_id, &log_id, &lines).await?;
                app
                .record_mod_event(
                    &instance_id,
                    "mod_install_success",
                    format!("成功安装 {} 个模组文件", installed.len()),
                    Some(log_id.clone()),
                    json!({
                        "installed_files": installed,
                        "squaremap_config": plan.plan.squaremap_config,
                        "refresh_error": refresh_error,
                    }),
                )
                .await
            }).await;

            if let Err(error) = schedule_diagnosis(&app, &instance_id, pinned_root, &log_id).await {
                append_refresh_error(&mut refresh_error, error);
            }
            let final_installed = installed.clone();
            let r_err_clone = refresh_error.clone();
            task_updater(Box::new(move |t| {
                t.status = TaskStatus::Succeeded;
                t.phase = "completed".into();
                t.completed = final_installed.len();
                t.finished_ms = Some(now_ms());
                t.changed_files = Some(final_installed);
                t.refresh_error = r_err_clone;
                t.error = None;
            }));
            Ok(installed)
        }
        Err((partial_installed, err)) => {
            // Never mark a partial/uncertain publication as clean. Startup stays
            // blocked until an explicit recovery preview and confirmation.
            if !partial_installed.is_empty() {
                journal.in_progress = true;
                journal.changed_files = partial_installed.clone();
                journal.failed_files = vec![err.clone()];
                if storage::save_commit_journal_with_root(&pinned_root, &journal).is_err() {
                    append_log("安装记录更新失败，请核对已写入的文件".into()).await;
                }
            }

            let last = attempted.lock().unwrap().clone();
            let mut lines: Vec<_> = journal.planned_files.iter().map(|name| {
                if partial_installed.contains(name) && last.as_ref() == Some(name) { format!("已写入，后续核对未完成：{name}") }
                else if partial_installed.contains(name) { format!("已写入：{name}") }
                else if last.as_ref() == Some(name) { format!("写入失败：{name}") }
                else { format!("未写入：{name}") }
            }).collect();
            let stopped = if *cancel_rx.borrow() { "安装已中止" } else { "安装失败" };
            lines.push(format!("{stopped}，共写入 {} 个文件；请查看任务详情", partial_installed.len()));
            let _ = app.mod_task_admission(&instance_id, pinned_root, |_| async {
                app.finish_scan_log(&instance_id, &log_id, &lines).await
            }).await;

            if !partial_installed.is_empty() {
                if let Err(error) = schedule_diagnosis(&app, &instance_id, pinned_root, &log_id).await {
                    append_refresh_error(&mut refresh_error, error);
                }
            }
            let refresh_error = refresh_error.clone();
            let err_clone = err.clone();
            task_updater(Box::new(move |t| {
                t.status = TaskStatus::Failed;
                t.phase = "failed".into();
                t.refresh_error = refresh_error;
                t.finished_ms = Some(now_ms());
                t.changed_files = Some(partial_installed);
                t.error = Some(err_clone);
            }));
            Err(err)
        }
    }
}
