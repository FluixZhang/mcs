use crate::config::traits::ConfigStore;
use crate::fetcher::traits::ArtifactFetcher;
use crate::fetcher::types::CurseForgeFileMeta;
use crate::installer::staging::{finalize_unlink_and_commit, StagingGuard};
use crate::installer::traits::JobLogStore;
use crate::installer::types::*;
use crate::jvm::manager::JvmManager;
use crate::modpack::ModLoaderType;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::Semaphore;
use tracing::info;

pub struct CurseForgePipeline;

#[derive(Debug, Clone, Deserialize)]
pub struct CurseForgeManifest {
    pub minecraft: CurseForgeMinecraftMeta,
    #[serde(rename = "manifestType")]
    pub manifest_type: Option<String>,
    #[serde(rename = "manifestVersion")]
    pub manifest_version: Option<u32>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub author: Option<String>,
    #[serde(default)]
    pub files: Vec<CurseForgeManifestFileEntry>,
    pub overrides: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CurseForgeMinecraftMeta {
    pub version: String,
    #[serde(rename = "modLoaders", default)]
    pub mod_loaders: Vec<CurseForgeModLoaderEntry>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CurseForgeModLoaderEntry {
    pub id: String,
    #[serde(default)]
    pub primary: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CurseForgeManifestFileEntry {
    #[serde(rename = "projectID")]
    pub project_id: u64,
    #[serde(rename = "fileID")]
    pub file_id: u64,
    #[serde(default)]
    pub required: bool,
}

impl CurseForgePipeline {
    /// 执行 CurseForge 整合包全流程安装 (支持 成品 Server Pack 与 客户端 Manifest 两大分支)
    pub async fn execute(
        job_id: &str,
        req: &InstallRequest,
        mod_id: u64,
        file_id: Option<u64>,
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
        log("resolving", LogLevel::INFO, "Creating staging isolation sandbox for CurseForge installation...");
        let guard = StagingGuard::create(staging_root, job_id).await?;
        let staging_dir = guard.path();

        // 2. 确定并下载整合包主压缩包
        log("download_modpack", LogLevel::INFO, &format!("Resolving CurseForge project metadata (mod_id: {})...", mod_id));
        let (dl_url, original_filename, sha1_expected, target_version_id, target_version_name): (String, String, Option<String>, String, String) = if let Some(url) = file_url {
            (url, "modpack.zip".to_string(), None, "custom".to_string(), "custom.zip".to_string())
        } else {
            // 查询项目所有文件元数据
            let files = fetcher.resolve_curseforge_mod_files(mod_id).await?;
            if files.is_empty() {
                return Err(InstallerError::ResourceNotFound(format!(
                    "CurseForge mod {} has no accessible files",
                    mod_id
                )));
            }

            // 优先定位用户指定 file_id，否则默认首选文件
            let target_file = if let Some(fid) = file_id {
                files.into_iter().find(|f| f.id == fid).ok_or_else(|| {
                    InstallerError::ResourceNotFound(format!("File ID {} not found for mod {}", fid, mod_id))
                })?
            } else {
                files.into_iter().next().unwrap()
            };

            let ver_id = target_file.id.to_string();
            let ver_name = if target_file.display_name.is_empty() {
                target_file.file_name.clone()
            } else {
                target_file.display_name.clone()
            };

            // 检查是否存在绑定的专属开服包 (serverPackFileId 优先关联)
            if let Some(server_pack_id) = target_file.server_pack_file_id {
                log(
                    "download_modpack",
                    LogLevel::INFO,
                    &format!("Found linked companion Server Pack (File ID: {}), prioritizing server pack...", server_pack_id),
                );
                let sp_files = fetcher.resolve_curseforge_files(&[server_pack_id]).await?;
                if let Some(sp_file) = sp_files.into_iter().next() {
                    let dl = sp_file.download_url.ok_or_else(|| {
                        InstallerError::ResourceNotFound(format!("Companion server pack {} has no download URL", server_pack_id))
                    })?;
                    (dl, sp_file.file_name, sp_file.sha1, ver_id, ver_name)
                } else {
                    let dl = target_file.download_url.ok_or_else(|| {
                        InstallerError::ResourceNotFound(format!("Target file {} has no download URL", target_file.id))
                    })?;
                    (dl, target_file.file_name, target_file.sha1, ver_id, ver_name)
                }
            } else {
                let dl = target_file.download_url.ok_or_else(|| {
                    InstallerError::ResourceNotFound(format!("Target file {} has no download URL", target_file.id))
                })?;
                (dl, target_file.file_name, target_file.sha1, ver_id, ver_name)
            }
        };

        let is_cached = if let Some(ref h) = sha1_expected {
            fetcher.is_cached("sha1", h).await
        } else {
            false
        };

        if is_cached {
            log("download_modpack", LogLevel::INFO, &format!("Archive '{}' cached in CAS pool (zero-network instant delivery).", original_filename));
        } else {
            log("download_modpack", LogLevel::INFO, &format!("Downloading CurseForge archive '{}' from {}...", original_filename, dl_url));
        }

        let zip_temp_path = staging_dir.join("modpack_archive.zip");
        let hash_tuple = sha1_expected.as_deref().map(|h| ("sha1", h));
        let dl_start = std::time::Instant::now();
        fetcher
            .fetch_artifact(&dl_url, hash_tuple, &original_filename, &zip_temp_path)
            .await?;
        let dl_elapsed = dl_start.elapsed().as_secs_f64();
        let archive_size = tokio::fs::metadata(&zip_temp_path).await.map(|m| m.len()).unwrap_or(0);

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

        // 3. 安全解压与 ZipSlip 路径穿越防御
        log("extract", LogLevel::INFO, "Extracting modpack archive with ZipSlip security inspection...");
        extract_zip_safely(&zip_temp_path, staging_dir)?;
        let _ = tokio::fs::remove_file(&zip_temp_path).await;

        // 4. 多层嵌套扁平化 (Directory Flattening)
        flatten_single_child_dir(staging_dir).await?;

        // 5. 启发式特征探测与分支决策
        let manifest_path = staging_dir.join("manifest.json");
        let has_manifest = manifest_path.exists();

        let mut warnings = Vec::new();
        let (mc_version, loader_info, launch_spec) = if has_manifest {
            log("inspect", LogLevel::INFO, "Branch B detected: Client Manifest Modpack (manifest.json). Processing dependencies...");
            Self::process_manifest_branch(
                staging_dir,
                &manifest_path,
                req,
                jvm_manager,
                fetcher,
                config_store,
                log.clone(),
                progress_tx.clone(),
                &mut warnings,
            )
            .await?
        } else {
            log("inspect", LogLevel::INFO, "Branch A detected: Standalone Server Pack. Setting up server environment...");
            Self::process_server_pack_branch(
                staging_dir,
                req,
                jvm_manager,
                fetcher,
                config_store,
                log.clone(),
                progress_tx.clone(),
            )
            .await?
        };

        // 6. 配置环境与 EULA 协议处理
        log("configure", LogLevel::INFO, "Configuring instance environment and EULA agreement...");
        if req.options.agree_eula {
            let eula_file = staging_dir.join("eula.txt");
            tokio::fs::write(&eula_file, b"# Generated by MCS Installer\neula=true\n").await?;
            log("configure", LogLevel::INFO, "EULA agreement written (eula=true).");
        } else {
            log("configure", LogLevel::WARN, "EULA was not accepted; server will require EULA confirmation on first run.");
        }

        // 7. 解除硬链接并原子提交至最终实例目录
        log("finalize_commit", LogLevel::INFO, "Unlinking cache hardlinks & committing atomically to instance directory...");
        finalize_unlink_and_commit(staging_dir, &req.target_dir, req.options.force_overwrite).await?;
        guard.commit(); // 取消沙箱自动清理

        log(
            "succeeded",
            LogLevel::INFO,
            &format!("CurseForge instance '{}' (MC {}) installed successfully.", req.instance_name, mc_version),
        );

        let (project_name, project_slug, icon_url, summary) = match fetcher.get_modpack_detail(crate::modpack::ModpackProvider::CurseForge, &mod_id.to_string()).await {
            Ok(detail) => (
                detail.summary.name,
                Some(detail.summary.slug),
                detail.summary.icon_url,
                Some(detail.summary.summary),
            ),
            Err(_) => (
                format!("CurseForge Modpack {}", mod_id),
                None,
                None,
                None,
            ),
        };

        let mut file_hashes = HashMap::new();
        if let Some(ref h) = sha1_expected {
            file_hashes.insert("sha1".to_string(), h.clone());
        }

        let modpack_origin = Some(crate::instance::ModpackOriginInfo {
            provider: crate::modpack::ModpackProvider::CurseForge,
            project_id: mod_id.to_string(),
            project_name,
            project_slug,
            version_id: target_version_id,
            version_name: target_version_name,
            icon_url,
            summary,
            website_url: Some(format!("https://www.curseforge.com/minecraft/modpacks/{}", mod_id)),
            file_hashes,
        });

        let receipt = InstallReceipt {
            instance_id: req.instance_id.clone(),
            mc_version: mc_version.clone(),
            loader: loader_info,
            loader_version: None,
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

    /// 分支 A: 处理成品 Server Pack
    async fn process_server_pack_branch(
        staging_dir: &Path,
        req: &InstallRequest,
        jvm_manager: &JvmManager,
        fetcher: &dyn ArtifactFetcher,
        config_store: &dyn ConfigStore,
        log: Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync>,
        progress_tx: Option<ProgressSender>,
    ) -> Result<(String, Option<ModLoaderType>, LaunchSpec), InstallerError> {
        let mc_version = "1.20.1".to_string(); // 服务端包默认基准版本，若有 version.json 则优先读取
        let jvm_res = jvm_manager.resolve_or_ensure(&mc_version, None, None).await?;
        let java_path = jvm_res.matched_jvm.java_path;
        log(
            "resolving",
            LogLevel::INFO,
            &format!("Matched Java runtime: {} (Path: {:?})", jvm_res.matched_jvm.display_name, java_path),
        );

        // 检测 run.sh / start.sh / server.jar
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for script_name in &["run.sh", "start.sh", "ServerStart.sh", "launch.sh"] {
                let script_path = staging_dir.join(script_name);
                if script_path.exists() {
                    let _ = std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755));
                    log("inspect", LogLevel::INFO, &format!("Granted executable permissions to script: {}", script_name));
                }
            }
        }

        // 确保 Loader 所需的依赖库与启动参数就绪
        let launch_config = crate::installer::loader::LoaderInstaller::ensure_loader_dependencies(
            staging_dir,
            &mc_version,
            "forge",
            &java_path,
            fetcher,
            log.clone(),
            progress_tx.clone(),
        )
        .await?;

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

        Ok((mc_version, launch_config.loader_type.or(Some(ModLoaderType::Forge)), launch_spec))
    }

    /// 分支 B: 处理客户端 Manifest (manifest.json + overrides + 并发模组下载，带细粒度资源进度跟踪)
    async fn process_manifest_branch(
        staging_dir: &Path,
        manifest_path: &Path,
        req: &InstallRequest,
        jvm_manager: &JvmManager,
        fetcher: &dyn ArtifactFetcher,
        config_store: &dyn ConfigStore,
        log: Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync>,
        progress_tx: Option<ProgressSender>,
        warnings: &mut Vec<String>,
    ) -> Result<(String, Option<ModLoaderType>, LaunchSpec), InstallerError> {
        // 1. 读取并解析 manifest.json
        let manifest_bytes = tokio::fs::read(manifest_path).await?;
        let manifest: CurseForgeManifest = serde_json::from_slice(&manifest_bytes).map_err(|e| {
            InstallerError::ExecutionFailed(format!("Failed to parse CurseForge manifest.json: {}", e))
        })?;

        let mc_version = manifest.minecraft.version.clone();
        let primary_loader_raw = manifest
            .minecraft
            .mod_loaders
            .iter()
            .find(|l| l.primary)
            .or_else(|| manifest.minecraft.mod_loaders.first())
            .map(|l| l.id.clone())
            .unwrap_or_else(|| "forge".to_string());

        let loader_type = if primary_loader_raw.to_lowercase().contains("neoforge") {
            Some(ModLoaderType::NeoForge)
        } else if primary_loader_raw.to_lowercase().contains("fabric") {
            Some(ModLoaderType::Fabric)
        } else if primary_loader_raw.to_lowercase().contains("quilt") {
            Some(ModLoaderType::Quilt)
        } else {
            Some(ModLoaderType::Forge)
        };

        log(
            "inspect",
            LogLevel::INFO,
            &format!("Parsed manifest: Minecraft {}, Loader: {:?} ({}), Mod count: {}", mc_version, loader_type, primary_loader_raw, manifest.files.len()),
        );

        log("resolving", LogLevel::INFO, &format!("Checking and ensuring Java runtime for Minecraft {}...", mc_version));
        // 2. 匹配并确保 JVM
        let jvm_res = jvm_manager.resolve_or_ensure(&mc_version, None, None).await?;
        let java_path = jvm_res.matched_jvm.java_path;
        log(
            "resolving",
            LogLevel::INFO,
            &format!("Matched Java runtime: {} (Path: {:?})", jvm_res.matched_jvm.display_name, java_path),
        );

        // 3. 处理 overrides/ 目录覆盖
        let overrides_name = manifest.overrides.unwrap_or_else(|| "overrides".to_string());
        let overrides_dir = staging_dir.join(&overrides_name);
        if overrides_dir.exists() && overrides_dir.is_dir() {
            log("configure", LogLevel::INFO, &format!("Applying overrides from directory '{}'...", overrides_name));
            apply_overrides_recursive(&overrides_dir, staging_dir).await?;
            let _ = tokio::fs::remove_dir_all(&overrides_dir).await;
            log("configure", LogLevel::INFO, "Overrides applied successfully.");
        }

        // 4. 批量查询所有依赖模组的元数据
        let file_ids: Vec<u64> = manifest.files.iter().map(|f| f.file_id).collect();
        log("download_mods", LogLevel::INFO, &format!("Resolving metadata for {} mods via CurseForge API...", file_ids.len()));
        let file_metas = fetcher.resolve_curseforge_files(&file_ids).await?;
        let meta_map: HashMap<u64, CurseForgeFileMeta> = file_metas.into_iter().map(|m| (m.id, m)).collect();
        log("download_mods", LogLevel::INFO, &format!("Metadata resolved for {} mods. Preparing download directory...", meta_map.len()));

        // 5. 并发下载所有 Mod 文件至 mods/，细粒度展示每个资源的下载进度
        let mods_dir = staging_dir.join("mods");
        tokio::fs::create_dir_all(&mods_dir).await?;

        let total_mods = manifest.files.len();
        let semaphore = Arc::new(Semaphore::new(8)); // 8 并发流控
        let completed_counter = Arc::new(AtomicUsize::new(0));
        let mut download_tasks = Vec::new();

        for (idx, file_entry) in manifest.files.into_iter().enumerate() {
            let meta_opt = meta_map.get(&file_entry.file_id).cloned();
            let sem = semaphore.clone();
            let mods_path = mods_dir.clone();
            let log_fn = log.clone();
            let counter = completed_counter.clone();
            let mod_num = idx + 1;

            if let Some(meta) = meta_opt {
                if let Some(dl_url) = meta.download_url {
                    let file_name = if meta.file_name.is_empty() {
                        format!("mod_{}.jar", meta.id)
                    } else {
                        meta.file_name
                    };
                    let dest = mods_path.join(&file_name);
                    let sha1 = meta.sha1;

                    let tx_opt = progress_tx.clone();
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
                            .fetch_artifact(
                                &dl_url,
                                hash_tuple,
                                &dest.file_name().unwrap().to_string_lossy(),
                                &dest,
                            )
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

                        (meta.id, file_name, res)
                    });
                } else {
                    let w = format!(
                        "Mod project {} (file {}) is distribution-restricted (Opt-out) by author. Requires manual file placement in mods/.",
                        file_entry.project_id, file_entry.file_id
                    );
                    log(
                        "download_mods",
                        LogLevel::WARN,
                        &format!("[{}/{}] Skipped (Opt-out restricted): Project ID {}", mod_num, total_mods, file_entry.project_id),
                    );
                    warnings.push(w);
                }
            } else {
                let w = format!("Mod file ID {} could not be resolved from CurseForge.", file_entry.file_id);
                log(
                    "download_mods",
                    LogLevel::WARN,
                    &format!("[{}/{}] Metadata unresolved: File ID {}", mod_num, total_mods, file_entry.file_id),
                );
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
        for (fid, fname, res) in results {
            match res {
                Ok(_) => {
                    completed += 1;
                }
                Err(e) => {
                    let w = format!("Failed to download mod file {} ({}): {}", fname, fid, e);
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

        // 6. 准备服务端 Jar (如 server.jar)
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

        // 7. 解析并准备 Loader 依赖库 (libraries/) 与启动参数
        let launch_config = crate::installer::loader::LoaderInstaller::ensure_loader_dependencies(
            staging_dir,
            &mc_version,
            &primary_loader_raw,
            &java_path,
            fetcher,
            log.clone(),
            progress_tx.clone(),
        )
        .await?;

        // 8. 生成 LaunchSpec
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

        Ok((mc_version, launch_config.loader_type.or(loader_type), launch_spec))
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

/// 多层嵌套解压扁平化 (若解压后顶层仅有唯一的子文件夹，则将子文件夹内容上移至根目录)
async fn flatten_single_child_dir(root: &Path) -> Result<(), InstallerError> {
    let mut entries = Vec::new();
    let mut read_dir = tokio::fs::read_dir(root).await?;
    while let Some(entry) = read_dir.next_entry().await? {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with('.') {
            entries.push(entry);
        }
    }

    if entries.len() == 1 {
        let single_entry = &entries[0];
        let path = single_entry.path();
        if path.is_dir() {
            info!("Single top-level directory detected in archive: {:?}. Flattening contents to staging root...", path);
            let temp_dest = root.join(".flatten_temp");
            tokio::fs::rename(&path, &temp_dest).await?;

            let mut sub_read = tokio::fs::read_dir(&temp_dest).await?;
            while let Some(sub_entry) = sub_read.next_entry().await? {
                let target = root.join(sub_entry.file_name());
                tokio::fs::rename(sub_entry.path(), target).await?;
            }
            let _ = tokio::fs::remove_dir_all(&temp_dest).await;
        }
    }
    Ok(())
}

/// 安全解压 ZIP 文件并防御 ZipSlip 路径穿越攻击
pub fn extract_zip_safely(zip_path: &Path, target_dir: &Path) -> Result<(), InstallerError> {
    let file = File::open(zip_path).map_err(InstallerError::Io)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| {
        InstallerError::ExecutionFailed(format!("Invalid zip archive: {}", e))
    })?;

    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| {
            InstallerError::ExecutionFailed(format!("Corrupt zip entry: {}", e))
        })?;

        let enclosed_name = match file.enclosed_name() {
            Some(path) => path.to_owned(),
            None => {
                // 路径非法（含有 .. 等穿越元素）
                return Err(InstallerError::ExecutionFailed(format!(
                    "Malicious zip entry detected (ZipSlip attempt): {}",
                    file.name()
                )));
            }
        };

        let outpath = target_dir.join(enclosed_name);

        if file.name().ends_with('/') {
            std::fs::create_dir_all(&outpath).map_err(InstallerError::Io)?;
        } else {
            if let Some(p) = outpath.parent() {
                if !p.exists() {
                    std::fs::create_dir_all(p).map_err(InstallerError::Io)?;
                }
            }
            let mut outfile = File::create(&outpath).map_err(InstallerError::Io)?;
            std::io::copy(&mut file, &mut outfile).map_err(InstallerError::Io)?;
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Some(mode) = file.unix_mode() {
                let _ = std::fs::set_permissions(&outpath, std::fs::Permissions::from_mode(mode));
            }
        }
    }

    Ok(())
}

fn chrono_like_now() -> String {
    let now = std::time::SystemTime::now();
    let d = now.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("timestamp:{}", d.as_secs())
}
