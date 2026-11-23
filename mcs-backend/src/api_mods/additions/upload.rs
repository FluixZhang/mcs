//! Custom Jar upload, streaming staging, and deep metadata inspection.
//!
//! Enforces:
//! 1. Streaming upload directly into pinned StagingDir descriptor (max 256 MiB).
//! 2. CAS single-link regular file verification via pinned descriptor.
//! 3. Pure inspection without bytecode execution:
//!    - Verifies zip structure and mod metadata (fabric.mod.json, mods.toml, neoforge.mods.toml).
//!    - Enforces loader and MC version compatibility (clear mismatch is blocked).
//!    - Checks client-only environment (requires explicit risk acknowledgment).
//!    - Rejects logical filename collisions (including disabled variants), not duplicate content or IDs.
//!    - Inherent dependencies (minecraft, java, loader) resolved against actual environment.
//! 4. Full plan & confirmation cycle: upload requires explicit plan confirmation before
//!    publishing to `mods/`.

use super::staging::StagingDir;
use super::storage;
use super::types::{
    secure_random_token, DependencyView, InternalArtifact,
    InternalPlan, Plan, TargetModView, Task, TaskStatus, MAX_SINGLE_FILE_BYTES,
};
use crate::application::Application;
use axum::extract::Multipart;
use serde_json::json;
use sha2::Digest;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Receives a streaming multipart upload directly into the pinned task staging directory.
pub async fn receive_upload_stream(
    staging_dir: &StagingDir,
    multipart: Multipart,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<(String, PathBuf, u64, String, String), String> {
    if *cancel_rx.borrow() { return Err("操作已取消".into()); }
    tokio::select! {
        biased;
        _ = cancel_rx.changed() => Err("操作已取消".into()),
        result = tokio::time::timeout(std::time::Duration::from_secs(120), receive_upload_inner(staging_dir, multipart)) => {
            result.map_err(|_| "上传超过 120 秒期限".to_string())?
        }
    }
}

async fn receive_upload_inner(
    staging_dir: &StagingDir,
    mut multipart: Multipart,
) -> Result<(String, PathBuf, u64, String, String), String> {
    let mut field = multipart
        .next_field()
        .await
        .map_err(|e| format!("读取上传数据失败: {e}"))?
        .ok_or_else(|| "需要包含 file 字段的 multipart 上传".to_string())?;

    let raw_file_name = field
        .file_name()
        .map(|s| s.to_string())
        .ok_or_else(|| "上传文件缺少文件名".to_string())?;

    super::validation::validate_mod_file_name(&raw_file_name)?;
    let file_name = raw_file_name;

    // Open file directly via pinned descriptor with O_CREAT | O_EXCL | O_NOFOLLOW
    let std_file = staging_dir
        .create_file(&file_name)
        .map_err(|e| format!("无法在暂存目录创建文件 {file_name}: {e}"))?;

    let mut tokio_file = std_file;

    let mut total_bytes = 0u64;
    let mut sha1_hasher = sha1::Sha1::new();
    let mut sha512_hasher = sha2::Sha512::new();

    use std::io::Write;
    while let Some(chunk) = field.chunk().await.map_err(|e| format!("读取文件块失败: {e}"))? {
        total_bytes = total_bytes.saturating_add(chunk.len() as u64);
        if total_bytes > MAX_SINGLE_FILE_BYTES {
            drop(tokio_file);
            let _ = staging_dir.unlink_file(&file_name);
            return Err("文件大小超过 256 MiB 限制".into());
        }

        sha1_hasher.update(&chunk);
        sha512_hasher.update(&chunk);

        tokio_file
            .write_all(&chunk)
            .map_err(|e| format!("写入暂存文件失败: {e}"))?;
    }

    tokio_file.flush().map_err(|e| e.to_string())?;
    tokio_file.sync_all().map_err(|e| e.to_string())?;
    drop(tokio_file);

    let sha1 = format!("{:x}", sha1_hasher.finalize());
    let sha512 = format!("{:x}", sha512_hasher.finalize());

    // Verify single-link regular file
    staging_dir
        .ensure_single_link_regular(&file_name)
        .map_err(|e| {
            let _ = staging_dir.unlink_file(&file_name);
            e
        })?;

    let dest = staging_dir.file_path(&file_name);
    Ok((file_name, dest, total_bytes, sha1, sha512))
}

/// Deeply inspects an uploaded jar and generates an execution plan.
pub async fn run_upload_inspect(
    app: Arc<Application>,
    instance_id: String,
    task_id: String,
    file_name: String,
    staging_dir: StagingDir,
    size_bytes: u64,
    sha1: String,
    sha512: String,
    actor_sub: Option<String>,
    cancel_rx: watch::Receiver<bool>,
    task_updater: Arc<dyn Fn(Box<dyn FnOnce(&mut Task) + Send>) + Send + Sync>,
    pinned_root: &std::fs::File,
) -> Result<(Plan, StagingDir), (String, StagingDir)> {
    if let Err(error) = super::community::begin_task_audit(&app, &instance_id, pinned_root, &task_id, "mod_upload_inspect",
        format!("已收到 {file_name}，正在检查兼容性和依赖"), json!({"sha512": sha512, "actor": actor_sub})).await {
        return Err((error, staging_dir));
    }
    let result: Result<Plan, String> = async {
        if *cancel_rx.borrow() { return Err("操作已取消".into()); }
        task_updater(Box::new(|t| { t.status = TaskStatus::Running; t.phase = "inspecting".into(); }));
        let (instance, records, physical_hashes) = super::community::preparation_snapshot(&app, &instance_id, pinned_root, &task_id, cancel_rx.clone(), &task_updater).await?;
        let artifact = InternalArtifact {
            file_name: file_name.clone(), download_url: None, size_bytes, sha1: Some(sha1.clone()), sha512: Some(sha512.clone()),
            is_dependency: false, relation: None, staged_path: Some(staging_dir.file_path(&file_name)),
        };
        let environment_fingerprint = super::community::environment_fingerprint(&instance, pinned_root)?;
        let results = super::community::validate_staged(pinned_root.try_clone().map_err(|e| e.to_string())?, staging_dir.descriptor().map_err(|e| e.to_string())?, vec![artifact.clone()], instance.clone(), records, environment_fingerprint.clone(), ()).await?;
        let validated = results.first().ok_or("缺少上传校验结果")?;
        let deps = validated.missing_server_dependencies.iter().map(|id| DependencyView {
            id: id.clone(), name: Some(id.clone()), icon_url: None, version_range: None, relation: "required".into(), required: true,
            state: "missing".into(), satisfied_by: None, file: None, reason: Some("未找到可信平台制品来源，需人工补齐；不会按模组 ID 猜测下载来源".into()), will_install: false,
        }).collect();
        let plan_id = format!("plan-{}", secure_random_token());
        use std::os::unix::fs::MetadataExt;
        let metadata = pinned_root.metadata().map_err(|e| e.to_string())?;
        let mut internal = InternalPlan {
            source_batch_id: None, source_task_id:Some(task_id.clone()),
            plan: Plan {
                plan_id: plan_id.clone(), confirmation_token: secure_random_token(), expires_at_ms: now_ms() + 600_000,
                include_dependencies: false,
                target_mod: TargetModView {
                    provider: None, project_id: validated.metadata.mod_id.clone(), version_id: validated.metadata.version.clone(),
                    name: validated.metadata.name.clone().unwrap_or_else(|| file_name.clone()), file_name: file_name.clone(), size_bytes,
                    sha512: Some(sha512.clone()), loader: instance.metadata.loader.map(|l| super::validation::loader_str(l).into()),
                    game_versions: vec![instance.metadata.mc_version.clone()],
                },
                install_items: Vec::new(), dependencies: deps, risks: Vec::new(), warnings: Vec::new(), blockers: Vec::new(),
            },
            artifacts: vec![artifact], instance_id: instance_id.clone(), instance_dev: metadata.dev(), instance_ino: metadata.ino(),
            instance_created_at: instance.metadata.created_at.clone(), actor_sub, preparation_blockers: Vec::new(), preparation_risks: Vec::new(),
            physical_hashes, created_at_ms: now_ms(), committed: false, execution_task_id: None,
            environment_fingerprint,
        };
        super::community::apply_validation(&mut internal, &results);
        if *cancel_rx.borrow() { return Err("操作已取消".into()); }
        let dir = storage::StorageDir::open_with_root(pinned_root, true).map_err(|e| e.to_string())?.ok_or("无法打开计划目录")?;
        dir.write_json(&format!("plan-{plan_id}.json"), &internal, 512 * 1024).map_err(|e| e.to_string())?;
        let public = internal.plan;
        let view = public.clone();
        task_updater(Box::new(move |t| {
            t.status = TaskStatus::Succeeded; t.phase = "plan_ready".into(); t.plan_id = Some(view.plan_id.clone());
            t.finished_ms = Some(now_ms()); t.total = 1; t.completed = 1; t.plan = Some(view);
        }));
        app.mod_metadata_write(&instance_id, pinned_root, |_| async {
            app.finish_scan_log(&instance_id, &task_id, &[format!("已生成安装计划：{} 项风险，{} 项阻止安装；尚未写入文件", public.risks.len(), public.blockers.len())]).await
        }).await.map_err(|e| e.to_string())?;
        Ok(public)
    }.await;
    if result.is_err() {
        let line = if *cancel_rx.borrow() { "检查已取消，未安装文件" } else { "未能完成上传文件检查，请查看任务详情" };
        let _ = app.mod_task_admission(&instance_id, pinned_root, |_| async {
            app.finish_scan_log(&instance_id, &task_id, &[line.into()]).await
        }).await;
    }
    match result { Ok(plan) => Ok((plan, staging_dir)), Err(error) => Err((error, staging_dir)) }
}
