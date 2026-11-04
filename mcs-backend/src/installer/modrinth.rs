use crate::config::traits::ConfigStore;
use crate::fetcher::traits::ArtifactFetcher;
use crate::installer::curseforge::extract_zip_safely;
use crate::installer::loader::LoaderInstaller;
use crate::installer::staging::{finalize_unlink_and_commit, StagingGuard};
use crate::installer::traits::JobLogStore;
use crate::installer::types::*;
use crate::jvm::manager::JvmManager;
use crate::modpack::{ModLoaderType, ModpackProvider};
use serde::Deserialize;
use std::collections::HashMap;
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

        // 3. 安全解压 .mrpack 文件
        log("extract", LogLevel::INFO, "Extracting .mrpack archive with ZipSlip security inspection...");
        extract_zip_safely(&mrpack_temp_path, staging_dir)?;
        let _ = tokio::fs::remove_file(&mrpack_temp_path).await;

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
        let jvm_res = jvm_manager.resolve_or_ensure(&mc_version, None, None).await?;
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

        for file_entry in server_files {
            let sem = semaphore.clone();
            let dest = staging_dir.join(&file_entry.path);
            let log_fn = log.clone();
            let counter = completed_counter.clone();
            let tx_opt = progress_tx.clone();
            let sha1 = file_entry.hashes.get("sha1").cloned();
            let dl_url = file_entry.downloads.first().cloned();
            let file_name = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| file_entry.path.clone());

            if let Some(url) = dl_url {
                download_tasks.push(async move {
                    let _permit = sem.acquire().await.unwrap();
                    let is_cached = if let Some(ref h) = sha1 {
                        fetcher.is_cached("sha1", h).await
                    } else {
                        false
                    };
                    let start_t = std::time::Instant::now();
                    let hash_tuple = sha1.as_deref().map(|h| ("sha1", h));
                    let res = fetcher
                        .fetch_artifact(&url, hash_tuple, &file_name, &dest)
                        .await;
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

                    (file_name, res)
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
        for (fname, res) in results {
            match res {
                Ok(_) => {
                    completed += 1;
                }
                Err(e) => {
                    let w = format!("Failed to download mod file {}: {}", fname, e);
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
        let launch_config = LoaderInstaller::ensure_loader_dependencies(
            staging_dir,
            &mc_version,
            &primary_loader_raw,
            &java_path,
            fetcher,
            log.clone(),
            progress_tx.clone(),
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

        // 12. 解除硬链接并原子提交至最终实例目录
        log("finalize_commit", LogLevel::INFO, "Unlinking cache hardlinks & committing atomically to instance directory...");
        finalize_unlink_and_commit(staging_dir, &req.target_dir, req.options.force_overwrite).await?;
        guard.commit(); // 取消沙箱自动清理

        log(
            "succeeded",
            LogLevel::INFO,
            &format!("Modrinth instance '{}' (MC {}) installed successfully.", req.instance_name, mc_version),
        );

        let mut file_hashes = HashMap::new();
        if let Some(ref h) = sha1_expected {
            file_hashes.insert("sha1".to_string(), h.clone());
        }

        let modpack_origin = Some(crate::instance::ModpackOriginInfo {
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
        });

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

fn chrono_like_now() -> String {
    let now = std::time::SystemTime::now();
    let d = now.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("timestamp:{}", d.as_secs())
}
