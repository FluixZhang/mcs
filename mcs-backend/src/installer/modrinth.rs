use crate::config::traits::ConfigStore;
use crate::fetcher::traits::ArtifactFetcher;
use crate::installer::curseforge::extract_zip_safely;
use crate::installer::loader::LoaderInstaller;
use crate::installer::staging::{finalize_unlink_and_commit, StagingGuard, ZipLimits};
use crate::installer::traits::JobLogStore;
use crate::installer::types::*;
use crate::jvm::manager::JvmManager;
use crate::modpack::{ModLoaderType, ModpackProvider};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::Semaphore;


pub struct ModrinthPipeline;

#[derive(Debug, Clone, Deserialize)]
pub struct ModrinthIndex {
    #[serde(rename = "formatVersion")]
    pub format_version: Option<u32>,
    pub game: String,
    #[serde(rename = "versionId")]
    pub version_id: String,
    pub name: String,
    pub summary: Option<String>,
    #[serde(default)]
    pub files: Vec<ModrinthIndexFile>,
    #[serde(default)]
    pub dependencies: HashMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModrinthIndexFile {
    pub path: String,
    pub hashes: HashMap<String, String>,
    pub env: Option<ModrinthFileEnv>,
    pub downloads: Vec<String>,
    #[serde(rename = "fileSize")]
    pub file_size: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModrinthFileEnv {
    #[serde(default = "default_env_side")]
    pub client: String,
    #[serde(default = "default_env_side")]
    pub server: String,
}

fn default_env_side() -> String {
    "required".to_string()
}

impl ModrinthPipeline {
    /// 执行 Modrinth 整合包全流程安装 (.mrpack 解析、env.server 过滤、overrides 覆盖、并发下载与 Loader 安装)
    pub async fn execute(
        job_id: &str,
        req: &InstallRequest,
        project_id_or_slug: &str,
        version_id: Option<&str>,
        file_url: Option<String>,
        staging_root: &Path,
        jvm_manager: &JvmManager,
        fetcher: &dyn ArtifactFetcher,
        config_store: &dyn ConfigStore,
        log_store: Arc<dyn JobLogStore>,
        progress_tx: Option<ProgressSender>,
    ) -> Result<InstallResult, InstallerError> {
        let seq = Arc::new(AtomicU64::new(0));
        let job_id_str = job_id.to_string();
        let log_store_cloned = log_store.clone();

        let progress_tx_cloned = progress_tx.clone();
        let log = Arc::new(move |stage: &str, level: LogLevel, msg: &str| {
            let next_seq = seq.fetch_add(1, Ordering::SeqCst) + 1;
            let entry = JobLogEntry {
                job_id: job_id_str.clone(),
                seq_id: next_seq,
                stage_node: stage.to_string(),
                timestamp: chrono_like_now(),
                level,
                message: msg.to_string(),
            };
            if let Some(ref tx) = progress_tx_cloned {
                let _ = tx.send(InstallProgressEvent {
                    stage: stage.to_string(),
                    resource_name: "".to_string(),
                    current: 0,
                    total: 0,
                    size_bytes: 0,
                    is_cache_hit: false,
                    elapsed_secs: 0.0,
                    is_done: false,
                    message: Some(msg.to_string()),
                });
            }
            let store = log_store_cloned.clone();
            tokio::spawn(async move {
                let _ = store.append(entry).await;
            });
        });

        // 1. 初始化 Staging 隔离沙箱
        log("resolving", LogLevel::INFO, "Creating staging isolation sandbox for Modrinth installation...");
        let guard = StagingGuard::create(staging_root, job_id).await?;
        let staging_dir = guard.path();

        // 2. Acquisition: remote download into staging, or the caller's uploaded file in place.
        let archive = Self::acquire_archive(
            req, project_id_or_slug, version_id, file_url, staging_dir, fetcher, log.clone(), progress_tx.clone(),
        )
        .await?;

        // 3. 安全解压 .mrpack 文件
        log("extract", LogLevel::INFO, "Extracting .mrpack archive with ZipSlip security inspection...");
        let content_dir = staging_dir.join("content");
        tokio::fs::create_dir(&content_dir).await?;
        let zip_limits = ZipLimits::from_config_store(config_store).await;
        extract_zip_safely(&archive.path, &content_dir, zip_limits)?;
        if !archive.uploaded { tokio::fs::remove_file(&archive.path).await?; }
        let staging_dir = content_dir.as_path();

        // 4. 解析 modrinth.index.json
        let index_path = staging_dir.join("modrinth.index.json");
        if !index_path.exists() {
            return Err(InstallerError::ExecutionFailed(
                "Invalid .mrpack archive: missing 'modrinth.index.json'".into(),
            ));
        }

        let index_bytes = tokio::fs::read(&index_path).await?;
        let index: ModrinthIndex = serde_json::from_slice(&index_bytes).map_err(|e| {
            InstallerError::ExecutionFailed(format!("Failed to parse modrinth.index.json: {}", e))
        })?;

        validate_index(&index, archive.uploaded, zip_limits.max_file_bytes)?;
        let mc_version = index
            .dependencies
            .get("minecraft")
            .cloned()
            .unwrap_or_else(|| "1.20.1".to_string());

        // 识别 Loader 类型与版本
        let (loader_type, primary_loader_raw) = if let Some(ver) = index.dependencies.get("neoforge") {
            (Some(ModLoaderType::NeoForge), format!("neoforge-{}", ver))
        } else if let Some(ver) = index.dependencies.get("forge") {
            (Some(ModLoaderType::Forge), format!("forge-{}", ver))
        } else if let Some(ver) = index.dependencies.get("fabric-loader") {
            (Some(ModLoaderType::Fabric), format!("fabric-{}", ver))
        } else if let Some(ver) = index.dependencies.get("quilt-loader") {
            (Some(ModLoaderType::Quilt), format!("quilt-{}", ver))
        } else {
            (None, "vanilla".to_string())
        };

        log(
            "inspect",
            LogLevel::INFO,
            &format!("Parsed Modrinth index: Minecraft {}, Loader: {:?} ({}), Total files: {}", mc_version, loader_type, primary_loader_raw, index.files.len()),
        );

        // 5. 匹配并确保可用 JVM
        let jvm_res = jvm_manager.resolve_or_ensure(&mc_version, loader_type, None).await?;
        let java_path = jvm_res.matched_jvm.java_path;
        log(
            "resolving",
            LogLevel::INFO,
            &format!("Matched Java runtime: {} (Path: {:?})", jvm_res.matched_jvm.display_name, java_path),
        );

        // 6. 应用 overrides 目录覆盖 (客户端/通用 overrides 及 server-overrides)
        for overrides_name in &["overrides", "server-overrides"] {
            let ov_dir = staging_dir.join(overrides_name);
            if ov_dir.exists() && ov_dir.is_dir() {
                log("configure", LogLevel::INFO, &format!("Applying overrides from directory '{}'...", overrides_name));
                apply_overrides_recursive(&ov_dir, staging_dir).await?;
                let _ = tokio::fs::remove_dir_all(&ov_dir).await;
            }
        }
        let _ = tokio::fs::remove_file(&index_path).await; // 清理 index.json

        // 7. 过滤并下载服务端依赖文件 (严格遵从 env.server != "unsupported")
        let mut server_files = Vec::new();
        let mut skipped_client_only = 0;

        for f in index.files {
            let is_server_supported = match &f.env {
                Some(env) => env.server != "unsupported",
                None => true,
            };

            if is_server_supported {
                server_files.push(f);
            } else {
                skipped_client_only += 1;
            }
        }

        log(
            "download_mods",
            LogLevel::INFO,
            &format!("Filtering files: {} required/optional for server (skipped {} client-only mods).", server_files.len(), skipped_client_only),
        );

        let total_mods = server_files.len();
        let semaphore = Arc::new(Semaphore::new(8)); // 8 并发流控
        let completed_counter = Arc::new(AtomicUsize::new(0));
        let mut download_tasks = Vec::new();
        let mut warnings = Vec::new();
        // Per-file provenance is collected only for files the installer actually
        // fetched; overrides land in `mods/` without a download and are never
        // attributed to the pack.
        let mut provider_hints = crate::installer::staging::ProviderHintCollector::new();

        for file_entry in server_files {
            let sem = semaphore.clone();
            let dest = staging_dir.join(&file_entry.path);
            if let Some(parent) = dest.parent() { tokio::fs::create_dir_all(parent).await?; }
            let log_fn = log.clone();
            let counter = completed_counter.clone();
            let tx_opt = progress_tx.clone();
            let sha1 = file_entry.hashes.get("sha1").cloned();
            let dl_url = file_entry.downloads.first().cloned();
            let file_name = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| file_entry.path.clone());
            // Provenance + declared hashes for the hint; only used for a verified download.
            let rel_path = file_entry.path.clone();
            let provider_ref = modrinth_file_ref_from_downloads(&file_entry.downloads);
            let declared: BTreeMap<String, String> = file_entry
                .hashes
                .iter()
                .map(|(kind, value)| (kind.to_ascii_lowercase(), value.trim().to_ascii_lowercase()))
                .collect();

            if let Some(url) = dl_url {
                // Archive-supplied download URLs are untrusted: gate before the shared fetcher.
                if archive.uploaded { crate::installer::staging::validate_download_url(&url)?; }
                download_tasks.push(async move {
                    let _permit = sem.acquire().await.unwrap();
                    let is_cached = if let Some(ref h) = sha1 {
                        fetcher.is_cached("sha1", h).await
                    } else {
                        false
                    };
                    let start_t = std::time::Instant::now();
                    let hash_tuple = sha1.as_deref().map(|h| ("sha1", h));
                    let res = fetcher.fetch_artifact(&url, hash_tuple, &file_name, &dest).await;
                    let elapsed = start_t.elapsed().as_secs_f64();
                    let done_so_far = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    let size_bytes = tokio::fs::metadata(&dest).await.map(|m| m.len()).unwrap_or(0);

                    if let Some(ref tx) = tx_opt {
                        let _ = tx.send(InstallProgressEvent {
                            stage: "download_mods".into(),
                            resource_name: file_name.clone(),
                            current: done_so_far,
                            total: total_mods,
                            size_bytes,
                            is_cache_hit: is_cached,
                            elapsed_secs: elapsed,
                            is_done: true,
                            message: None,
                        });
                    }

                    match &res {
                        Ok(_) => {
                            log_fn(
                                "download_mods",
                                LogLevel::INFO,
                                &format!(
                                    "[{}/{}] '{}' ({:.1} KB, cache_hit: {}, took {:.2}s) [OK]",
                                    done_so_far, total_mods, file_name, size_bytes as f64 / 1024.0, is_cached, elapsed
                                ),
                            );
                        }
                        Err(e) => {
                            log_fn(
                                "download_mods",
                                LogLevel::WARN,
                                &format!(
                                    "[{}/{}] Failed: '{}' - {} [ERROR]",
                                    done_so_far, total_mods, file_name, e
                                ),
                            );
                        }
                    }

                    (rel_path, provider_ref, sha1, declared, res)
                });
            } else {
                let w = format!("Mod file '{}' has no accessible download URL.", file_name);
                warnings.push(w);
            }
        }

        let total_active_downloads = download_tasks.len();
        log(
            "download_mods",
            LogLevel::INFO,
            &format!("Spawning {} active concurrent download tasks (CAS cache enabled)...", total_active_downloads),
        );

        let mut completed = 0;
        let results = futures_util::future::join_all(download_tasks).await;
        for (rel_path, provider_ref, sha1, declared, res) in results {
            match res {
                Ok(_) => {
                    completed += 1;
                    // Only a download verified against the platform sha1 earns a hint;
                    // an override or an unverifiable file stays unknown.
                    if let (Some(provider_ref), Some(hash)) = (provider_ref, sha1.as_deref()) {
                        provider_hints.record_download(
                            crate::installer::staging::PROVIDER_MODRINTH,
                            &provider_ref.project_id,
                            &provider_ref.version_id,
                            Some(&provider_ref.version_id),
                            &rel_path,
                            "sha1",
                            hash,
                            &declared,
                        );
                    }
                }
                Err(e) => {
                    let w = format!("Failed to download mod file {}: {}", rel_path, e);
                    warnings.push(w);
                }
            }
        }

        log(
            "download_mods",
            LogLevel::INFO,
            &format!(
                "Mod downloading completed: {}/{} successful (Warnings: {}).",
                completed, total_active_downloads, warnings.len()
            ),
        );

        // 7b. 服务端安全过滤: 禁用仅客户端 Mod (索引文件与 overrides/ 都可能带入)
        // 在 overrides 应用与索引文件下载完成之后, 扫描 mods/ 顶层并禁用仅客户端 Jar。
        let disabled_client_mods =
            crate::installer::staging::disable_client_only_mods(&staging_dir.join("mods"), log.as_ref()).await?;
        if !disabled_client_mods.is_empty() {
            log(
                "mods",
                LogLevel::WARN,
                &format!("Disabled {} client-only mod(s) that cannot run on a dedicated server.", disabled_client_mods.len()),
            );
            warnings.extend(disabled_client_mods);
        }

        // 7c. 传递式硬依赖剪除: 禁用硬依赖已被移除的 Mod (固定点迭代)
        // 部分环境为 "*" 的 Mod 会硬依赖刚被禁用的仅客户端 Mod, 导致加载器硬依赖解析失败。
        let disabled_unsatisfied_mods =
            crate::installer::staging::prune_mods_missing_hard_dependencies(&staging_dir.join("mods"), log.as_ref()).await?;
        if !disabled_unsatisfied_mods.is_empty() {
            log(
                "mods",
                LogLevel::WARN,
                &format!("Disabled {} mod(s) whose hard dependencies are not provided by any enabled mod.", disabled_unsatisfied_mods.len()),
            );
            warnings.extend(disabled_unsatisfied_mods);
        }

        // 8. 确保服务端基础 Jar (如 server.jar)
        let server_jar_path = staging_dir.join("server.jar");
        if !server_jar_path.exists() {
            let v_meta = fetcher.resolve_vanilla_server(&mc_version).await?;
            let is_cached = fetcher.is_cached("sha1", &v_meta.sha1).await;
            let start_t = std::time::Instant::now();
            fetcher
                .fetch_artifact(
                    &v_meta.download_url,
                    Some(("sha1", &v_meta.sha1)),
                    "server.jar",
                    &server_jar_path,
                )
                .await?;
            let elapsed = start_t.elapsed().as_secs_f64();
            let size_bytes = tokio::fs::metadata(&server_jar_path).await.map(|m| m.len()).unwrap_or(0);

            if let Some(ref tx) = progress_tx {
                let _ = tx.send(InstallProgressEvent {
                    stage: "download_server_jar".into(),
                    resource_name: "server.jar".into(),
                    current: 1,
                    total: 1,
                    size_bytes,
                    is_cache_hit: is_cached,
                    elapsed_secs: elapsed,
                    is_done: true,
                    message: None,
                });
            }

            log(
                "download_server_jar",
                LogLevel::INFO,
                &format!("Base server.jar placed ({:.2} MB, cache_hit: {}, took {:.2}s).", size_bytes as f64 / 1024.0 / 1024.0, is_cached, elapsed),
            );
        }

        // 9. 解析并准备 Loader 依赖库 (libraries/) 与启动参数
        let launch_config = LoaderInstaller::ensure_loader_dependencies_with_config(
            staging_dir,
            &mc_version,
            &primary_loader_raw,
            &java_path,
            fetcher,
            log.clone(),
            progress_tx.clone(),
            Some(config_store),
        )
        .await?;

        // 10. 配置环境与 EULA 协议处理
        log("configure", LogLevel::INFO, "Configuring instance environment and EULA agreement...");
        if req.options.agree_eula {
            let eula_file = staging_dir.join("eula.txt");
            tokio::fs::write(&eula_file, b"# Generated by MCS Installer\neula=true\n").await?;
            log("configure", LogLevel::INFO, "EULA agreement written (eula=true).");
        } else {
            log("configure", LogLevel::WARN, "EULA was not accepted; server will require EULA confirmation on first run.");
        }

        // 11. 生成 LaunchSpec
        let default_mem = config_store
            .get("installer", "default_memory_mb")
            .await
            .ok()
            .and_then(|v| v.as_u64())
            .unwrap_or(4096) as u32;
        let max_mb = req.options.max_memory_mb.unwrap_or(default_mem);

        let mut jvm_args = vec![
            format!("-Xms{}M", max_mb / 2),
            format!("-Xmx{}M", max_mb),
        ];
        jvm_args.extend(launch_config.jvm_args_suffix);

        let launch_spec = LaunchSpec {
            working_dir: req.target_dir.clone(),
            java_path,
            jvm_args,
            env: HashMap::new(),
        };

        // Ensure the dedicated server never pauses when empty: the platform
        // needs the console and tick telemetry to keep working with zero players.
        match crate::installer::staging::ensure_pause_when_empty_disabled(staging_dir).await {
            Ok(true) => log("configure", LogLevel::INFO, "Set pause-when-empty-seconds=0 (server keeps running with no players)."),
            Ok(false) => log("configure", LogLevel::INFO, "pause-when-empty-seconds already disabled."),
            Err(error) => return Err(error),
        }

        // Persist per-file platform provenance hints at completion. Local,
        // non-blocking and best-effort: a valid install never fails because hint
        // metadata was unavailable. Written before the atomic commit so the
        // staging->final move carries it into the instance directory.
        let hints = provider_hints.into_hints();
        if !hints.is_empty() {
            match crate::installer::staging::write_mod_provider_hints(staging_dir, &hints).await {
                Ok(_) => log(
                    "finalize_commit",
                    LogLevel::INFO,
                    &format!("Recorded {} per-file platform provenance hint(s) for downloaded mods.", hints.hints.len()),
                ),
                Err(error) => log(
                    "finalize_commit",
                    LogLevel::WARN,
                    &format!("Could not persist mod provider hints (non-fatal): {error}"),
                ),
            }
        }

        // 12. 解除硬链接并原子提交至最终实例目录
        log("finalize_commit", LogLevel::INFO, "Unlinking cache hardlinks & committing atomically to instance directory...");
        finalize_unlink_and_commit(staging_dir, &req.target_dir, req.options.force_overwrite).await?;
        guard.commit(); // 取消沙箱自动清理

        log(
            "succeeded",
            LogLevel::INFO,
            &format!("Modrinth instance '{}' (MC {}) installed successfully.", req.instance_name, mc_version),
        );

        let modpack_origin = archive.origin;

        let receipt = InstallReceipt {
            instance_id: req.instance_id.clone(),
            mc_version: mc_version.clone(),
            loader: launch_config.loader_type.or(loader_type),
            loader_version: launch_config.loader_version,
            server_jar_path: req.target_dir.join("server.jar"),
            installed_at: chrono_like_now(),
            modpack_origin,
        };

        Ok(InstallResult {
            instance_id: req.instance_id.clone(),
            launch_spec,
            receipt,
            warnings,
        })
    }

    /// Resolve the .mrpack archive for a request.
    ///
    /// Uploaded archives are referenced in place and never deleted. Remote archives
    /// are downloaded through the shared ArtifactFetcher facade into the staging
    /// sandbox, and the verified provider provenance is captured for the receipt.
    async fn acquire_archive(
        req: &InstallRequest,
        project_id_or_slug: &str,
        version_id: Option<&str>,
        file_url: Option<String>,
        staging_dir: &Path,
        fetcher: &dyn ArtifactFetcher,
        log: Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync>,
        progress_tx: Option<ProgressSender>,
    ) -> Result<crate::installer::staging::AcquiredArchive, InstallerError> {
        use crate::installer::staging::AcquiredArchive;

        if let InstallTarget::LocalArchive { archive_path, .. } = &req.target {
            log("download_modpack", LogLevel::INFO, "Using uploaded Modrinth archive; no network acquisition performed.");
            return Ok(AcquiredArchive {
                path: archive_path.clone(),
                uploaded: true,
                origin: crate::installer::staging::archive_origin(req),
                server_meta: None,
                force_server: false,
            });
        }

        // 2. 解析项目与版本元数据以确定 .mrpack 下载直链与哈希
        log("download_modpack", LogLevel::INFO, &format!("Resolving Modrinth project metadata ('{}')...", project_id_or_slug));
        let detail = fetcher
            .get_modpack_detail(ModpackProvider::Modrinth, project_id_or_slug)
            .await?;

        let (target_version_id, target_version_name, dl_url, original_filename, sha1_expected) = if let Some(url) = file_url {
            let ver_id = version_id.unwrap_or("custom").to_string();
            (ver_id.clone(), format!("{}.mrpack", ver_id), url, "modpack.mrpack".to_string(), None)
        } else {
            if detail.versions.is_empty() {
                return Err(InstallerError::ResourceNotFound(format!(
                    "Modrinth project '{}' has no published versions",
                    project_id_or_slug
                )));
            }

            let version_item = if let Some(vid) = version_id {
                detail.versions.iter().find(|v| v.version_id == vid || v.version_number == vid).ok_or_else(|| {
                    InstallerError::ResourceNotFound(format!("Version '{}' not found for project '{}'", vid, project_id_or_slug))
                })?
            } else {
                detail.versions.first().unwrap()
            };

            let primary_file = &version_item.primary_file;
            let dl = primary_file.download_url.clone().ok_or_else(|| {
                InstallerError::ResourceNotFound(format!("Version file '{}' has no download URL", primary_file.filename))
            })?;
            let sha1 = primary_file.hashes.get("sha1").cloned();

            (
                version_item.version_id.clone(),
                version_item.version_name.clone(),
                dl,
                primary_file.filename.clone(),
                sha1,
            )
        };

        let is_cached = if let Some(ref h) = sha1_expected {
            fetcher.is_cached("sha1", h).await
        } else {
            false
        };

        if is_cached {
            log("download_modpack", LogLevel::INFO, &format!("Modpack archive '{}' cached in CAS pool (zero-network instant delivery).", original_filename));
        } else {
            log("download_modpack", LogLevel::INFO, &format!("Downloading Modpack archive '{}' from {}...", original_filename, dl_url));
        }

        let mrpack_temp_path = staging_dir.join("modpack_archive.mrpack");
        let hash_tuple = sha1_expected.as_deref().map(|h| ("sha1", h));
        let dl_start = std::time::Instant::now();
        fetcher
            .fetch_artifact(&dl_url, hash_tuple, &original_filename, &mrpack_temp_path)
            .await?;
        let dl_elapsed = dl_start.elapsed().as_secs_f64();
        let archive_size = tokio::fs::metadata(&mrpack_temp_path).await.map(|m| m.len()).unwrap_or(0);

        if let Some(ref tx) = progress_tx {
            let _ = tx.send(InstallProgressEvent {
                stage: "download_modpack".into(),
                resource_name: original_filename.clone(),
                current: 1,
                total: 1,
                size_bytes: archive_size,
                is_cache_hit: is_cached,
                elapsed_secs: dl_elapsed,
                is_done: true,
                message: None,
            });
        }

        log(
            "download_modpack",
            LogLevel::INFO,
            &format!("Archive '{}' ready ({:.2} MB, cache_hit: {}, took {:.2}s).", original_filename, archive_size as f64 / 1024.0 / 1024.0, is_cached, dl_elapsed),
        );

        let mut file_hashes = HashMap::new();
        if let Some(ref h) = sha1_expected {
            file_hashes.insert("sha1".to_string(), h.clone());
        }

        let origin = Some(crate::instance::ModpackOriginInfo {
            provider: ModpackProvider::Modrinth,
            project_id: detail.summary.raw_id.clone(),
            project_name: detail.summary.name.clone(),
            project_slug: Some(detail.summary.slug.clone()),
            version_id: target_version_id,
            version_name: target_version_name,
            icon_url: detail.summary.icon_url.clone(),
            summary: Some(detail.summary.summary.clone()),
            website_url: Some(format!("https://modrinth.com/modpack/{}", detail.summary.slug)),
            file_hashes,
            disabled: false,
        });

        Ok(AcquiredArchive { path: mrpack_temp_path, uploaded: false, origin, server_meta: None, force_server: false })
    }
}

/// 递归将 overrides 目录中的文件/文件夹拷贝覆盖到目标目录
async fn apply_overrides_recursive(src: &Path, dst: &Path) -> Result<(), InstallerError> {
    let mut read_dir = tokio::fs::read_dir(src).await?;
    while let Some(entry) = read_dir.next_entry().await? {
        let entry_path = entry.path();
        let target_path = dst.join(entry.file_name());

        if entry_path.is_dir() {
            tokio::fs::create_dir_all(&target_path).await?;
            Box::pin(apply_overrides_recursive(&entry_path, &target_path)).await?;
        } else {
            if let Some(p) = target_path.parent() {
                tokio::fs::create_dir_all(p).await?;
            }
            tokio::fs::copy(&entry_path, &target_path).await?;
        }
    }
    Ok(())
}

/// The platform identity parsed from a Modrinth CDN download URL, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ModrinthFileRef {
    project_id: String,
    /// Modrinth version id (the provider file id for the primary version file).
    version_id: String,
}

/// Parse `https://cdn.modrinth.com/data/<project>/versions/<version>/<file>`.
///
/// Only the official CDN is trusted as a provenance source; any other host is
/// treated as unknown (never guessed).
fn modrinth_file_ref(url: &str) -> Option<ModrinthFileRef> {
    let url = reqwest::Url::parse(url).ok()?;
    if !url.host_str()?.eq_ignore_ascii_case("cdn.modrinth.com") {
        return None;
    }
    let segments: Vec<&str> = url.path_segments()?.collect();
    if segments.len() == 5 && segments[0] == "data" && segments[2] == "versions" {
        let project_id = segments[1].trim();
        let version_id = segments[3].trim();
        if !project_id.is_empty() && !version_id.is_empty() {
            return Some(ModrinthFileRef {
                project_id: project_id.to_string(),
                version_id: version_id.to_string(),
            });
        }
    }
    None
}

/// First download URL that resolves to a Modrinth CDN file identity.
fn modrinth_file_ref_from_downloads(downloads: &[String]) -> Option<ModrinthFileRef> {
    downloads.iter().find_map(|url| modrinth_file_ref(url))
}

fn validate_index(index: &ModrinthIndex, uploaded: bool, max_file_bytes: u64) -> Result<(), InstallerError> {
    use crate::installer::staging::{validate_download_url, validate_relative_path, validate_version};
    if index.game != "minecraft" || index.format_version != Some(1) || !index.dependencies.contains_key("minecraft") {
        return Err(InstallerError::ExecutionFailed("Unsupported Modrinth index (requires Minecraft formatVersion 1 and minecraft dependency)".into()));
    }
    for value in index.dependencies.values() { validate_version(value)?; }
    let mut paths = std::collections::HashSet::new();
    for file in &index.files {
        validate_relative_path(&file.path)?;
        if !paths.insert(file.path.to_lowercase()) {
            return Err(InstallerError::ExecutionFailed("Duplicate Modrinth file path".into()));
        }
        // Uploaded archives may point anywhere; gate URLs before they reach the fetcher.
        if uploaded {
            for url in &file.downloads { validate_download_url(url)?; }
        }
        if file.file_size.is_some_and(|s| s > max_file_bytes) {
            return Err(InstallerError::ExecutionFailed("Modrinth file exceeds size limit".into()));
        }
    }
    for path in &paths {
        let mut parent = Path::new(path).parent();
        while let Some(p) = parent {
            if paths.contains(&p.to_string_lossy().to_string()) {
                return Err(InstallerError::ExecutionFailed("Modrinth file/directory conflict".into()));
            }
            parent = p.parent();
        }
    }
    Ok(())
}

fn chrono_like_now() -> String {
    let now = std::time::SystemTime::now();
    let d = now.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("timestamp:{}", d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetcher::mock::MockModpackFetcher;
    use crate::installer::store::InMemoryInstallStore;
    use crate::jvm::downloader::{MockJvmDownloader, MockReleaseProvider};
    use crate::jvm::manager::JvmManager;
    use crate::jvm::probe::MockProbe;
    use crate::jvm::rule_engine::DefaultJvmRuleEngine;
    use crate::jvm::store::InMemoryJvmStore;
    use crate::jvm::traits::JvmStore;
    use crate::jvm::types::{JvmRuntime, JvmSource, JvmVendor};
    use crate::modpack::{
        ModpackDetail, ModpackFile, ModpackProvider, ModpackSummary, ModpackVersionSummary,
        ReleaseChannel, ServerPackKind,
    };
    use std::collections::BTreeSet;
    use std::io::Write;

    fn file_tree(root: &Path) -> BTreeSet<String> {
        fn walk(dir: &Path, base: &Path, out: &mut BTreeSet<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let rel = path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                if path.is_dir() {
                    out.insert(format!("{rel}/"));
                    walk(&path, base, out);
                } else {
                    out.insert(rel);
                }
            }
        }
        let mut out = BTreeSet::new();
        walk(root, root, &mut out);
        out
    }

    async fn mock_jvm(root: &Path) -> Arc<JvmManager> {
        let store = Arc::new(InMemoryJvmStore::new());
        let arch = std::env::consts::ARCH;
        let java = root
            .join(format!("temurin-17-{arch}"))
            .join("bin")
            .join(if cfg!(windows) { "java.bat" } else { "java" });
        tokio::fs::create_dir_all(java.parent().unwrap()).await.unwrap();
        tokio::fs::write(&java, b"mock").await.unwrap();
        store
            .save(&JvmRuntime {
                id: "system:java-17".into(),
                display_name: "Java 17".into(),
                source: JvmSource::System,
                java_path: java,
                home_path: root.to_path_buf(),
                major_version: 17,
                full_version: "17.0.10".into(),
                vendor: JvmVendor::EclipseAdoptium,
                architecture: arch.to_string(),
                is_jdk: true,
                detected_at: "now".into(),
            })
            .await
            .unwrap();
        Arc::new(JvmManager::new(
            store,
            Arc::new(MockProbe::new()),
            Arc::new(DefaultJvmRuleEngine::new()),
            Arc::new(MockReleaseProvider::new()),
            Arc::new(MockJvmDownloader::new()),
            root.to_path_buf(),
        ))
    }

    fn build_mrpack(path: &Path) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        zip.start_file("modrinth.index.json", o).unwrap();
        let index = r#"{
            "formatVersion": 1,
            "game": "minecraft",
            "versionId": "v1.0.0",
            "name": "Parity MR Pack",
            "summary": "parity",
            "files": [{
                "path": "mods/server-mod.jar",
                "hashes": {"sha1": "sha1_server_mod"},
                "env": {"client": "optional", "server": "required"},
                "downloads": ["https://mock.cdn.test/server-mod.jar"]
            }],
            "dependencies": {"minecraft": "1.20.1", "fabric-loader": "0.14.22"}
        }"#;
        zip.write_all(index.as_bytes()).unwrap();
        zip.start_file("overrides/config/parity.toml", o).unwrap();
        zip.write_all(b"key = \"value\"\n").unwrap();
        zip.start_file("libraries/.keep", o).unwrap();
        zip.finish().unwrap();
    }

    async fn seed_fetcher(fetcher: &MockModpackFetcher, archive: &Path) {
        fetcher
            .register_detail(
                "server-opt",
                ModpackDetail {
                    summary: ModpackSummary {
                        id: "modrinth:server-opt".into(),
                        provider: ModpackProvider::Modrinth,
                        raw_id: "server-opt".into(),
                        slug: "server-opt".into(),
                        name: "Parity MR Pack".into(),
                        summary: "parity".into(),
                        icon_url: Some("https://cdn.modrinth/icon.png".into()),
                        banner_url: None,
                        authors: vec![],
                        download_count: 10,
                        follows_count: None,
                        categories: vec![],
                        game_versions: vec!["1.20.1".into()],
                        loaders: vec![ModLoaderType::Fabric],
                        updated_at: "".into(),
                    },
                    description_markdown: String::new(),
                    website_url: None,
                    wiki_url: None,
                    issues_url: None,
                    source_url: None,
                    client_side: "optional".into(),
                    server_side: "required".into(),
                    versions: vec![ModpackVersionSummary {
                        version_id: "v1.0.0".into(),
                        version_name: "1.0.0".into(),
                        version_number: "1.0.0".into(),
                        channel: ReleaseChannel::Release,
                        game_versions: vec!["1.20.1".into()],
                        loaders: vec![ModLoaderType::Fabric],
                        published_at: String::new(),
                        download_count: 0,
                        primary_file: ModpackFile {
                            file_id: "v1.0.0".into(),
                            filename: "Parity-1.0.0.mrpack".into(),
                            size_bytes: 4096,
                            download_url: Some(archive.to_string_lossy().to_string()),
                            is_download_restricted: false,
                            hashes: HashMap::new(),
                            server_pack_kind: ServerPackKind::ClientManifestOnly {
                                mod_count: 1,
                                has_loader_installer: false,
                            },
                        },
                        resources: Vec::new(),
                    }],
                },
            )
            .await;
        fetcher
            .register_vanilla_meta(
                "1.20.1",
                crate::fetcher::types::VanillaServerMeta {
                    mc_version: "1.20.1".into(),
                    download_url: "https://mock.mojang/server.jar".into(),
                    sha1: "sha1_vanilla".into(),
                    size_bytes: Some(100),
                },
            )
            .await;
    }

    #[tokio::test]
    async fn local_and_remote_modrinth_manifest_parity() {
        let tmp = tempfile::tempdir().unwrap();
        let staging_root = tmp.path().join("staging");
        let runtimes = tmp.path().join("runtimes");
        let archive = tmp.path().join("parity.mrpack");
        build_mrpack(&archive);

        let jvm = mock_jvm(&runtimes).await;
        let fetcher = Arc::new(MockModpackFetcher::new());
        seed_fetcher(&fetcher, &archive).await;
        let store = Arc::new(InMemoryInstallStore::new());
        let config = Arc::new(crate::config::InMemoryConfigStore::new());

        let remote_dir = tmp.path().join("remote");
        let remote_req = InstallRequest {
            instance_id: "remote".into(),
            instance_name: "Remote".into(),
            target_dir: remote_dir.clone(),
            target: InstallTarget::Modrinth {
                project_id_or_slug: "server-opt".into(),
                version_id: Some("v1.0.0".into()),
                file_url: None,
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(2048), force_overwrite: false },
        };
        let remote = ModrinthPipeline::execute(
            "mr_remote", &remote_req, "server-opt", Some("v1.0.0"), None, &staging_root,
            &jvm, fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect("remote install must succeed");

        let local_dir = tmp.path().join("local");
        let local_req = InstallRequest {
            instance_id: "local".into(),
            instance_name: "Local".into(),
            target_dir: local_dir.clone(),
            target: InstallTarget::LocalArchive {
                archive_path: archive.clone(),
                format: "modrinth".into(),
                origin: remote.receipt.modpack_origin.clone(),
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(2048), force_overwrite: false },
        };
        let local = ModrinthPipeline::execute(
            "mr_local", &local_req, "", None, None, &staging_root,
            &jvm, fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect("local install must succeed");

        assert_eq!(file_tree(&local_dir), file_tree(&remote_dir));
        assert!(local_dir.join("mods/server-mod.jar").exists());
        assert!(local_dir.join("config/parity.toml").exists());
        assert_eq!(local.launch_spec.jvm_args, remote.launch_spec.jvm_args);
        assert_eq!(local.receipt.mc_version, remote.receipt.mc_version);
        assert_eq!(local.receipt.loader, remote.receipt.loader);
        assert!(archive.exists());
        assert_eq!(local.receipt.modpack_origin, remote.receipt.modpack_origin);
        assert_eq!(local.receipt.modpack_origin.unwrap().provider, ModpackProvider::Modrinth);
    }

    #[tokio::test]
    async fn local_modrinth_rejects_private_download_url() {
        let tmp = tempfile::tempdir().unwrap();
        let staging_root = tmp.path().join("staging");
        let runtimes = tmp.path().join("runtimes");
        let archive = tmp.path().join("evil.mrpack");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            zip.start_file("modrinth.index.json", o).unwrap();
            let index = r#"{
                "formatVersion": 1, "game": "minecraft", "versionId": "v1", "name": "evil",
                "files": [{"path": "mods/x.jar", "hashes": {}, "env": {"server": "required"},
                           "downloads": ["http://127.0.0.1:8080/steal"]}],
                "dependencies": {"minecraft": "1.20.1"}
            }"#;
            zip.write_all(index.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        let jvm = mock_jvm(&runtimes).await;
        let fetcher = Arc::new(MockModpackFetcher::new());
        fetcher
            .register_vanilla_meta(
                "1.20.1",
                crate::fetcher::types::VanillaServerMeta {
                    mc_version: "1.20.1".into(),
                    download_url: "https://mock.mojang/server.jar".into(),
                    sha1: "sha1_vanilla".into(),
                    size_bytes: Some(100),
                },
            )
            .await;
        let store = Arc::new(InMemoryInstallStore::new());
        let config = Arc::new(crate::config::InMemoryConfigStore::new());
        let req = InstallRequest {
            instance_id: "evil".into(),
            instance_name: "Evil".into(),
            target_dir: tmp.path().join("target"),
            target: InstallTarget::LocalArchive {
                archive_path: archive,
                format: "modrinth".into(),
                origin: None,
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(2048), force_overwrite: false },
        };
        let err = ModrinthPipeline::execute(
            "mr_evil", &req, "", None, None, &staging_root, &jvm,
            fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect_err("private download URL must be rejected");
        assert!(err.to_string().contains("HTTPS") || err.to_string().contains("download"), "{err}");
    }

    /// A `.jar` whose `fabric.mod.json` declares `environment: "client"` (here smuggled
    /// in via `overrides/mods/`) must be disabled on a server install, while a `"*"`
    /// mod and the indexed server mod are kept.
    fn fabric_jar(environment: &str) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        zip.start_file("fabric.mod.json", o).unwrap();
        zip.write_all(format!(r#"{{"environment":"{}"}}"#, environment).as_bytes()).unwrap();
        zip.finish().unwrap().into_inner()
    }

    #[tokio::test]
    async fn server_install_disables_client_only_override_mod() {
        let tmp = tempfile::tempdir().unwrap();
        let staging_root = tmp.path().join("staging");
        let archive = tmp.path().join("bmc2.mrpack");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            zip.start_file("modrinth.index.json", o).unwrap();
            let index = r#"{
                "formatVersion": 1, "game": "minecraft", "versionId": "v1", "name": "BMC2",
                "files": [{
                    "path": "mods/server-mod.jar",
                    "hashes": {}, "env": {"client": "optional", "server": "required"},
                    "downloads": ["https://mock.cdn.test/server-mod.jar"]
                }],
                "dependencies": {"minecraft": "1.20.1", "fabric-loader": "0.14.22"}
            }"#;
            zip.write_all(index.as_bytes()).unwrap();
            zip.start_file("overrides/mods/clientonly.jar", o).unwrap();
            zip.write_all(&fabric_jar("client")).unwrap();
            zip.start_file("overrides/mods/keep-mod.jar", o).unwrap();
            zip.write_all(&fabric_jar("*")).unwrap();
            zip.start_file("overrides/config/keep.toml", o).unwrap();
            zip.write_all(b"k = 1\n").unwrap();
            zip.finish().unwrap();
        }

        let jvm = mock_jvm(&tmp.path().join("runtimes")).await;
        let fetcher = Arc::new(MockModpackFetcher::new());
        fetcher
            .register_vanilla_meta(
                "1.20.1",
                crate::fetcher::types::VanillaServerMeta {
                    mc_version: "1.20.1".into(),
                    download_url: "https://mock.mojang/server.jar".into(),
                    sha1: "sha1_vanilla".into(),
                    size_bytes: Some(100),
                },
            )
            .await;
        let store = Arc::new(InMemoryInstallStore::new());
        let config = Arc::new(crate::config::InMemoryConfigStore::new());
        let target = tmp.path().join("target");
        let req = InstallRequest {
            instance_id: "bmc2".into(),
            instance_name: "BMC2".into(),
            target_dir: target.clone(),
            target: InstallTarget::LocalArchive {
                archive_path: archive,
                format: "modrinth".into(),
                origin: None,
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(2048), force_overwrite: false },
        };
        let result = ModrinthPipeline::execute(
            "mr_bmc2", &req, "", None, None, &staging_root, &jvm,
            fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect("install must succeed");

        assert!(target.join("mods/server-mod.jar").exists());
        assert!(target.join("mods/keep-mod.jar").exists());
        assert!(!target.join("mods/clientonly.jar").exists());
        assert!(target.join("mods/clientonly.jar.client-only-disabled").exists());
        assert!(target.join("config/keep.toml").exists());
        assert!(
            result.warnings.iter().any(|w| w.contains("clientonly.jar") && w.contains("client-only")),
            "{result:?}"
        );
    }

    const MR_SHA1: &str = "0123456789abcdef0123456789abcdef01234567";
    const MR_SHA512: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// A .mrpack whose indexed mod points at the official Modrinth CDN, plus an
    /// override mod that is not in the index.
    fn build_hint_mrpack(path: &Path) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        zip.start_file("modrinth.index.json", o).unwrap();
        let index = format!(
            r#"{{
                "formatVersion": 1, "game": "minecraft", "versionId": "v1.0.0",
                "name": "Hint MR Pack", "summary": "hints",
                "files": [{{
                    "path": "mods/server-mod.jar",
                    "hashes": {{"sha1": "{MR_SHA1}", "sha512": "{MR_SHA512}"}},
                    "env": {{"client": "optional", "server": "required"}},
                    "downloads": ["https://cdn.modrinth.com/data/1KVo5zza/versions/FLkaba1E/server-mod.jar"]
                }}],
                "dependencies": {{"minecraft": "1.20.1", "fabric-loader": "0.14.22"}}
            }}"#
        );
        zip.write_all(index.as_bytes()).unwrap();
        zip.start_file("overrides/mods/override-mod.jar", o).unwrap();
        zip.write_all(b"override, never downloaded").unwrap();
        zip.start_file("libraries/.keep", o).unwrap();
        zip.finish().unwrap();
    }

    #[tokio::test]
    async fn mrpack_install_records_modrinth_hints_only_for_indexed_files() {
        let tmp = tempfile::tempdir().unwrap();
        let staging_root = tmp.path().join("staging");
        let archive = tmp.path().join("hint.mrpack");
        build_hint_mrpack(&archive);

        let jvm = mock_jvm(&tmp.path().join("runtimes")).await;
        let fetcher = Arc::new(MockModpackFetcher::new());
        fetcher
            .register_vanilla_meta(
                "1.20.1",
                crate::fetcher::types::VanillaServerMeta {
                    mc_version: "1.20.1".into(), download_url: "https://mock.mojang/server.jar".into(),
                    sha1: "sha1_vanilla".into(), size_bytes: Some(100),
                },
            )
            .await;
        let store = Arc::new(InMemoryInstallStore::new());
        let config = Arc::new(crate::config::InMemoryConfigStore::new());
        let target = tmp.path().join("target");
        let req = InstallRequest {
            instance_id: "mr_hints".into(),
            instance_name: "MR Hints".into(),
            target_dir: target.clone(),
            target: InstallTarget::LocalArchive {
                archive_path: archive.clone(),
                format: "modrinth".into(),
                origin: None,
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(2048), force_overwrite: false },
        };
        ModrinthPipeline::execute(
            "mr_hints_job", &req, "", None, None, &staging_root, &jvm,
            fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect("mrpack install must succeed");

        assert!(target.join("mods/server-mod.jar").exists());
        assert!(target.join("mods/override-mod.jar").exists());

        let hints = crate::installer::staging::read_mod_provider_hints(&target).expect("hint file");
        assert_eq!(hints.hints.len(), 1, "only the indexed download earns a hint: {hints:?}");
        let hint = hints.lookup(MR_SHA1, MR_SHA512).expect("modrinth hint");
        assert_eq!(hint.provider, "modrinth");
        assert_eq!(hint.project_id, "1KVo5zza");
        assert_eq!(hint.file_id, "FLkaba1E");
        assert_eq!(hint.path.as_deref(), Some("mods/server-mod.jar"));
        // The platform-declared sha512 is carried for exact cross-checking.
        assert_eq!(hint.expected.get("sha512"), Some(&MR_SHA512.to_string()));
        // The override is never attributed to the pack.
        assert!(hints.lookup_path("mods/override-mod.jar").is_none());
        assert!(!staging_root.join("staging_mr_hints_job").exists());
    }
}
