use crate::config::traits::ConfigStore;
use crate::fetcher::traits::ArtifactFetcher;
use crate::fetcher::types::CurseForgeFileMeta;
use crate::installer::staging::{finalize_unlink_and_commit, StagingGuard, ZipLimits};
use crate::installer::traits::JobLogStore;
use crate::installer::types::*;
use crate::jvm::manager::JvmManager;
use crate::modpack::ModLoaderType;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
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
        let log = build_logger(job_id, log_store, progress_tx.clone());

        // 1. 初始化 Staging 隔离沙箱
        log("resolving", LogLevel::INFO, "Creating staging isolation sandbox for CurseForge installation...");
        let guard = StagingGuard::create(staging_root, job_id).await?;
        let staging_dir = guard.path().to_path_buf();

        // 2. Acquisition: remote download into staging, or the caller's uploaded file in place.
        let archive = Self::acquire_archive(
            req, mod_id, file_id, file_url, &staging_dir, fetcher, log.clone(), progress_tx.clone(),
        )
        .await?;

        Self::materialize(req, archive, &staging_dir, guard, jvm_manager, fetcher, config_store, log, progress_tx).await
    }

    /// Install a provider-linked server archive using trusted, evidence-validated metadata.
    /// The archive is an upload (never executed) and reuses the exact server-pack
    /// materialization path: official loader deps are prepared only if missing.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_server_archive(
        job_id: &str,
        req: &InstallRequest,
        archive_path: &Path,
        mc_version: &str,
        loader: Option<ModLoaderType>,
        loader_version: Option<String>,
        staging_root: &Path,
        jvm_manager: &JvmManager,
        fetcher: &dyn ArtifactFetcher,
        config_store: &dyn ConfigStore,
        log_store: Arc<dyn JobLogStore>,
        progress_tx: Option<ProgressSender>,
    ) -> Result<InstallResult, InstallerError> {
        let log = build_logger(job_id, log_store, progress_tx.clone());
        log("resolving", LogLevel::INFO, "Creating staging isolation sandbox for linked server archive...");
        let guard = StagingGuard::create(staging_root, job_id).await?;
        let staging_dir = guard.path().to_path_buf();

        let archive = crate::installer::staging::AcquiredArchive {
            path: archive_path.to_path_buf(),
            uploaded: true,
            origin: crate::installer::staging::archive_origin(req),
            server_meta: Some(crate::installer::staging::ServerArchiveMeta {
                mc_version: mc_version.to_string(),
                loader,
                loader_version,
            }),
            force_server: true,
        };

        Self::materialize(req, archive, &staging_dir, guard, jvm_manager, fetcher, config_store, log, progress_tx).await
    }

    /// Shared materialization for modpack and server archives: bounded extract, flatten,
    /// branch selection, EULA, atomic no-overwrite commit, receipt.
    #[allow(clippy::too_many_arguments)]
    async fn materialize(
        req: &InstallRequest,
        archive: crate::installer::staging::AcquiredArchive,
        staging_dir: &Path,
        guard: StagingGuard,
        jvm_manager: &JvmManager,
        fetcher: &dyn ArtifactFetcher,
        config_store: &dyn ConfigStore,
        log: Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync>,
        progress_tx: Option<ProgressSender>,
    ) -> Result<InstallResult, InstallerError> {
        // Safe extraction (identical path for remote and uploaded archives).
        log("extract", LogLevel::INFO, "Extracting modpack archive with ZipSlip security inspection...");
        let content_dir = staging_dir.join("content");
        tokio::fs::create_dir(&content_dir).await?;
        let zip_limits = ZipLimits::from_config_store(config_store).await;
        extract_zip_safely(&archive.path, &content_dir, zip_limits)?;
        if !archive.uploaded { tokio::fs::remove_file(&archive.path).await?; }
        let work_dir = content_dir.as_path();

        // 多层嵌套扁平化 (Directory Flattening)
        flatten_single_child_dir(work_dir).await?;

        // 启发式特征探测与分支决策
        let manifest_path = work_dir.join("manifest.json");
        let use_manifest = !archive.force_server && manifest_path.exists();

        let mut warnings = Vec::new();
        // Per-file provenance is collected only for files the installer actually
        // fetched from a known platform; server-pack contents and overrides are
        // never attributed to the pack.
        let mut provider_hints = crate::installer::staging::ProviderHintCollector::new();
        let (mc_version, loader_info, receipt_loader_version, mut launch_spec) = if use_manifest {
            log("inspect", LogLevel::INFO, "Branch B detected: Client Manifest Modpack (manifest.json). Processing dependencies...");
            Self::process_manifest_branch(
                work_dir,
                &manifest_path,
                req,
                archive.uploaded,
                jvm_manager,
                fetcher,
                config_store,
                log.clone(),
                progress_tx.clone(),
                &mut warnings,
                &mut provider_hints,
                &staging_dir.parent().unwrap_or(staging_dir).join("manual-mods"),
            )
            .await?
        } else {
            let meta = archive.server_meta.clone().ok_or_else(|| InstallerError::ExecutionFailed(
                "Server archive has no trusted Minecraft/loader metadata (paired client manifest or provider file); refusing to guess 1.20.1/Forge.".into()
            ))?;
            log("inspect", LogLevel::INFO, &format!("Branch A detected: Server Pack (MC {}, loader {:?}). Setting up server environment...", meta.mc_version, meta.loader));
            Self::process_server_pack_branch(
                work_dir,
                req,
                archive.uploaded,
                &meta.mc_version,
                meta.loader,
                meta.loader_version.clone(),
                jvm_manager,
                fetcher,
                config_store,
                log.clone(),
                progress_tx.clone(),
                &mut warnings,
            )
            .await?
        };

        // Package-supplied control state is not trusted. Metadata sync and
        // diagnostics are separate post-registration operations.
        crate::installer::staging::discard_pack_control_state(work_dir).await?;

        // 配置环境与 EULA 协议处理
        log("configure", LogLevel::INFO, "Configuring instance environment and EULA agreement...");
        if req.options.agree_eula {
            let eula_file = work_dir.join("eula.txt");
            tokio::fs::write(&eula_file, b"# Generated by MCS Installer\neula=true\n").await?;
            log("configure", LogLevel::INFO, "EULA agreement written (eula=true).");
        } else {
            log("configure", LogLevel::WARN, "EULA was not accepted; server will require EULA confirmation on first run.");
        }

        // Ensure the dedicated server never pauses when empty: the platform
        // needs the console and tick telemetry to keep working with zero players.
        match crate::installer::staging::ensure_pause_when_empty_disabled(work_dir).await {
            Ok(true) => log("configure", LogLevel::INFO, "Set pause-when-empty-seconds=0 (server keeps running with no players)."),
            Ok(false) => log("configure", LogLevel::INFO, "pause-when-empty-seconds already disabled."),
            Err(error) => return Err(error),
        }

        let imported = crate::instance::jvm_parameters::import_pack_arguments(work_dir, &mut launch_spec).await?;
        for warning in &imported { log("configure", LogLevel::WARN, warning); }
        warnings.extend(imported);
        log("configure", LogLevel::INFO, "已读取 user_jvm_args.txt（如有），记录来源；加载器 unix_args.txt 保持只读引用，不展开。");
        // Persist the per-file platform provenance hints at install completion.
        // This is local, non-blocking and best-effort: a valid installation must
        // never fail because hint metadata was unavailable. Written into the
        // staging content before the atomic commit so it is carried into the
        // final instance directory by the staging->final move.
        let hints = provider_hints.into_hints();
        if !hints.is_empty() {
            match crate::installer::staging::write_mod_provider_hints(work_dir, &hints).await {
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

        let mut modpack_origin = archive.origin.clone();
        if let Some(warning) = crate::instance::pack_icon::prepare(work_dir, &req.instance_id, &mut modpack_origin).await { log("configure", LogLevel::WARN, &warning); warnings.push(warning); }
        // 解除硬链接并原子提交至最终实例目录
        log("finalize_commit", LogLevel::INFO, "Unlinking cache hardlinks & committing atomically to instance directory...");
        finalize_unlink_and_commit(work_dir, &req.target_dir, req.options.force_overwrite).await?;
        guard.commit(); // 取消沙箱自动清理

        log(
            "succeeded",
            LogLevel::INFO,
            &format!("CurseForge instance '{}' (MC {}) installed successfully.", req.instance_name, mc_version),
        );

        let receipt = InstallReceipt {
            instance_id: req.instance_id.clone(),
            mc_version: mc_version.clone(),
            loader: loader_info,
            loader_version: receipt_loader_version,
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

    /// Resolve the modpack archive for a request.
    ///
    /// Uploaded archives are referenced in place and never deleted. Remote archives
    /// are downloaded through the shared ArtifactFetcher facade into the staging
    /// sandbox, and the verified provider provenance is captured for the receipt.
    async fn acquire_archive(
        req: &InstallRequest,
        mod_id: u64,
        file_id: Option<u64>,
        file_url: Option<String>,
        staging_dir: &Path,
        fetcher: &dyn ArtifactFetcher,
        log: Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync>,
        progress_tx: Option<ProgressSender>,
    ) -> Result<crate::installer::staging::AcquiredArchive, InstallerError> {
        use crate::installer::staging::AcquiredArchive;

        if let InstallTarget::LocalArchive { archive_path, .. } = &req.target {
            log("download_modpack", LogLevel::INFO, "Using uploaded CurseForge archive; no network acquisition performed.");
            return Ok(AcquiredArchive {
                path: archive_path.clone(),
                uploaded: true,
                origin: crate::installer::staging::archive_origin(req),
                server_meta: None,
                force_server: false,
            });
        }

        log("download_modpack", LogLevel::INFO, &format!("Resolving CurseForge project metadata (mod_id: {})...", mod_id));
        let (dl_url, original_filename, sha1_expected, target_version_id, target_version_name, game_versions): (String, String, Option<String>, String, String, Vec<String>) = if let Some(url) = file_url {
            (url, "modpack.zip".to_string(), None, "custom".to_string(), "custom.zip".to_string(), Vec::new())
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
                    (dl, sp_file.file_name, sp_file.sha1, ver_id, ver_name, sp_file.game_versions)
                } else {
                    let dl = target_file.download_url.ok_or_else(|| {
                        InstallerError::ResourceNotFound(format!("Target file {} has no download URL", target_file.id))
                    })?;
                    (dl, target_file.file_name, target_file.sha1, ver_id, ver_name, target_file.game_versions)
                }
            } else {
                let dl = target_file.download_url.ok_or_else(|| {
                    InstallerError::ResourceNotFound(format!("Target file {} has no download URL", target_file.id))
                })?;
                (dl, target_file.file_name, target_file.sha1, ver_id, ver_name, target_file.game_versions)
            }
        };

        // Trusted metadata from the provider file (validated against archive evidence later).
        let server_meta = derive_server_meta(&game_versions);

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

        let origin = Some(crate::instance::ModpackOriginInfo {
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
            disabled: false,
        });

        Ok(AcquiredArchive { path: zip_temp_path, uploaded: false, origin, server_meta, force_server: false })
    }

    /// 分支 A: 处理成品 Server Pack (Prism/MultiMC/CF 导出)
    ///
    /// Metadata is *never guessed*: the caller supplies the trusted Minecraft version
    /// and loader taken from the paired client manifest / provider file. Declared values
    /// are cross-checked against archive evidence, missing official loader foundations
    /// are prepared, and the real launch entrypoint is discovered. Uploaded scripts are
    /// never executed.
    #[allow(clippy::too_many_arguments)]
    async fn process_server_pack_branch(
        staging_dir: &Path,
        req: &InstallRequest,
        uploaded: bool,
        mc_version: &str,
        loader: Option<ModLoaderType>,
        loader_version: Option<String>,
        jvm_manager: &JvmManager,
        fetcher: &dyn ArtifactFetcher,
        config_store: &dyn ConfigStore,
        log: Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync>,
        progress_tx: Option<ProgressSender>,
        warnings: &mut Vec<String>,
    ) -> Result<(String, Option<ModLoaderType>, Option<String>, LaunchSpec), InstallerError> {
        crate::installer::staging::validate_version(mc_version)?;

        // Prism/MultiMC exports nest the server files under `minecraft/` and ship
        // launcher metadata. CF's isServerPack flag does NOT guarantee a ready server.
        let had_minecraft_dir = staging_dir.join("minecraft").is_dir();
        let client_launcher_pack = had_minecraft_dir
            || staging_dir.join("mmc-pack.json").exists()
            || staging_dir.join("instance.cfg").exists();
        flatten_minecraft_dir(staging_dir).await?;

        // Cross-check declared metadata against archive evidence (mmc-pack.json, args/library paths).
        let path_loader = detect_loader_from_evidence(staging_dir).await;
        let mmc = read_mmc_pack_metadata(staging_dir).await?;
        if let (Some(declared), Some(found)) = (loader, path_loader) {
            if declared != found {
                return Err(InstallerError::ExecutionFailed(format!(
                    "Server archive loader mismatch: provider declared {:?} but archive evidence indicates {:?}",
                    declared, found
                )));
            }
        }
        if let (Some(path), Some(mmc_loader)) = (path_loader, mmc.as_ref().and_then(|m| m.loader)) {
            if path != mmc_loader {
                return Err(InstallerError::ExecutionFailed(format!(
                    "Server archive loader evidence conflict: library paths indicate {:?} but mmc-pack.json says {:?}",
                    path, mmc_loader
                )));
            }
        }
        if let Some(evidence) = &mmc {
            if evidence.mc_version != mc_version {
                return Err(InstallerError::ExecutionFailed(format!(
                    "Server archive Minecraft mismatch: declared {} but mmc-pack.json says {}",
                    mc_version, evidence.mc_version
                )));
            }
            if let (Some(declared), Some(found)) = (loader, evidence.loader) {
                if declared != found {
                    return Err(InstallerError::ExecutionFailed(format!(
                        "Server archive loader mismatch: declared {:?} but mmc-pack.json says {:?}",
                        declared, found
                    )));
                }
            }
            if let (Some(declared), Some(found)) = (&loader_version, &evidence.loader_version) {
                if declared != found {
                    return Err(InstallerError::ExecutionFailed(format!(
                        "Server archive loader version mismatch: declared {} but mmc-pack.json says {}",
                        declared, found
                    )));
                }
            }
        }

        // Effective loader/version: declared wins, then archive path evidence, then reliable mmc-pack data.
        let effective_loader = loader
            .or(path_loader)
            .or_else(|| mmc.as_ref().and_then(|m| m.loader));
        let effective_loader_version = loader_version.clone().or_else(|| {
            mmc.as_ref()
                .filter(|m| m.loader == effective_loader)
                .and_then(|m| m.loader_version.clone())
        });
        // A declared loader with no version can only work if the archive already bundles
        // the loader foundation; otherwise the installer would be skipped and we would
        // silently fall back to a vanilla server.
        if let Some(l) = effective_loader {
            if effective_loader_version.is_none() && path_loader.is_none() {
                return Err(InstallerError::ExecutionFailed(format!(
                    "Server archive declares loader {:?} but no loader version was provided and no foundation is bundled; cannot prepare the official loader (refusing to guess).",
                    l
                )));
            }
        }

        log("resolving", LogLevel::INFO, &format!("Resolving Java runtime for Minecraft {} (loader {:?})...", mc_version, effective_loader));
        let jvm_res = jvm_manager.resolve_or_ensure(mc_version, effective_loader, None).await?;
        let java_path = jvm_res.matched_jvm.java_path;
        log(
            "resolving",
            LogLevel::INFO,
            &format!("Matched Java runtime: {} (Path: {:?})", jvm_res.matched_jvm.display_name, java_path),
        );

        // Uploaded archives keep their own permissions: we never chmod or execute scripts we did not write.
        #[cfg(unix)]
        if !uploaded {
            use std::os::unix::fs::PermissionsExt;
            for script_name in &["run.sh", "start.sh", "ServerStart.sh", "launch.sh"] {
                let script_path = staging_dir.join(script_name);
                if script_path.exists() {
                    let _ = std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755));
                    log("inspect", LogLevel::INFO, &format!("Granted executable permissions to script: {}", script_name));
                }
            }
        }

        // Prepare the official loader foundation only if the archive does not ship it.
        let primary_loader_raw = effective_loader.map(|l| {
            let base = match l {
                ModLoaderType::NeoForge => "neoforge",
                ModLoaderType::Forge => "forge",
                ModLoaderType::Fabric => "fabric",
                ModLoaderType::Quilt => "quilt",
            };
            match &effective_loader_version {
                Some(v) => format!("{}-{}", base, v),
                None => base.to_string(),
            }
        });

        let jvm_args_suffix = if let Some(raw) = &primary_loader_raw {
            if client_launcher_pack && path_loader.is_none() {
                let warning = format!(
                    "Server archive looks like a client launcher pack (mmc-pack.json/instance.cfg/minecraft dir) without a ready server jar; building the official {} foundation from trusted metadata (MC {}) instead of treating it as ready.",
                    raw, mc_version
                );
                log("resolve_loader", LogLevel::WARN, &warning);
                warnings.push(warning);
            }
            crate::installer::loader::LoaderInstaller::ensure_loader_dependencies_with_config(
                staging_dir,
                mc_version,
                raw,
                &java_path,
                fetcher,
                log.clone(),
                progress_tx.clone(),
                Some(config_store),
            )
            .await?
            .jvm_args_suffix
        } else {
            log("resolve_loader", LogLevel::WARN, "Server archive declared no loader; discovering a self-contained launch entrypoint.");
            crate::installer::loader::discover_launch_arguments(staging_dir).await
        };

        if !launch_entrypoint_exists(staging_dir, &jvm_args_suffix) {
            return Err(InstallerError::ExecutionFailed(format!(
                "Server archive for Minecraft {} has no launchable entrypoint (no loader args/jar and no server.jar); refusing to guess.",
                mc_version
            )));
        }

        // Never report a loader we did not actually prepare: the prepared archive must
        // carry matching loader evidence or a matching launch artifact (no silent Vanilla fallback).
        if let Some(l) = effective_loader {
            let evidence = detect_loader_from_evidence(staging_dir).await;
            if evidence != Some(l) && !launch_matches_loader(&jvm_args_suffix, l) {
                return Err(InstallerError::ExecutionFailed(format!(
                    "Declared loader {:?} could not be verified in the prepared server archive (no matching launcher/args); refusing to fall back to a vanilla server.",
                    l
                )));
            }
        }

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
        jvm_args.extend(jvm_args_suffix);

        let launch_spec = LaunchSpec {
            working_dir: req.target_dir.clone(),
            java_path,
            jvm_args,
            env: HashMap::new(),
        };

        Ok((mc_version.to_string(), effective_loader, effective_loader_version, launch_spec))
    }

    /// 分支 B: 处理客户端 Manifest (manifest.json + overrides + 并发模组下载，带细粒度资源进度跟踪)
    async fn process_manifest_branch(
        staging_dir: &Path,
        manifest_path: &Path,
        req: &InstallRequest,
        uploaded: bool,
        jvm_manager: &JvmManager,
        fetcher: &dyn ArtifactFetcher,
        config_store: &dyn ConfigStore,
        log: Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync>,
        progress_tx: Option<ProgressSender>,
        warnings: &mut Vec<String>,
        provider_hints: &mut crate::installer::staging::ProviderHintCollector,
        manual_mods_dir: &Path,
    ) -> Result<(String, Option<ModLoaderType>, Option<String>, LaunchSpec), InstallerError> {
        // 1. 读取并解析 manifest.json
        let acquisition_limits = crate::installer::file_limits::FileLimits::from_store(config_store).await;
        let manifest_bytes = tokio::fs::read(manifest_path).await?;
        let manifest: CurseForgeManifest = serde_json::from_slice(&manifest_bytes).map_err(|e| {
            InstallerError::ExecutionFailed(format!("Failed to parse CurseForge manifest.json: {}", e))
        })?;

        crate::installer::staging::validate_relative_path(manifest.overrides.as_deref().unwrap_or("overrides"))?;
        crate::installer::staging::validate_version(&manifest.minecraft.version)?;
        for loader in &manifest.minecraft.mod_loaders {
            crate::installer::staging::validate_version(&loader.id)?;
        }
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
        let jvm_res = jvm_manager.resolve_or_ensure(&mc_version, loader_type, None).await?;
        let java_path = jvm_res.matched_jvm.java_path;
        log(
            "resolving",
            LogLevel::INFO,
            &format!("Matched Java runtime: {} (Path: {:?})", jvm_res.matched_jvm.display_name, java_path),
        );

        // 3. 处理 overrides/ 目录覆盖
        let overrides_name = manifest.overrides.unwrap_or_else(|| "overrides".to_string());
        crate::installer::staging::validate_relative_path(&overrides_name)?;
        let overrides_dir = staging_dir.join(&overrides_name);
        if overrides_dir.exists() && overrides_dir.is_dir() {
            log("configure", LogLevel::INFO, &format!("Applying overrides from directory '{}'...", overrides_name));
            apply_overrides_recursive(&overrides_dir, staging_dir).await?;
            let _ = tokio::fs::remove_dir_all(&overrides_dir).await;
            log("configure", LogLevel::INFO, "Overrides applied successfully.");
        }

        // 4. 批量查询所有依赖模组的元数据
        let file_ids: Vec<u64> = manifest.files.iter().map(|f| f.file_id).collect();
        log("download_mods", LogLevel::INFO, &format!("正在解析 {} 个文件的下载信息", file_ids.len()));
        let file_metas = fetcher.resolve_curseforge_files(&file_ids).await?;
        let meta_map: HashMap<u64, CurseForgeFileMeta> = file_metas.into_iter().map(|m| (m.id, m)).collect();
        log("download_mods", LogLevel::INFO, &format!("已解析 {} 个下载文件，准备下载目录", meta_map.len()));

        // 5. 并发下载所有 Mod 文件至 mods/，细粒度展示每个资源的下载进度
        let mods_dir = staging_dir.join("mods");
        tokio::fs::create_dir_all(&mods_dir).await?;

        let total_mods = manifest.files.len();
        let semaphore = Arc::new(Semaphore::new(8)); // 8 并发流控
        let completed_counter = Arc::new(AtomicUsize::new(0));
        let mut download_tasks = Vec::new();

        let mut required_failures = Vec::new();
        let mut manual_mods = Vec::new();
        for (idx, file_entry) in manifest.files.into_iter().enumerate() {
            let meta_opt = meta_map.get(&file_entry.file_id).cloned();
            let sem = semaphore.clone();
            let mods_path = mods_dir.clone();
            let log_fn = log.clone();
            let counter = completed_counter.clone();
            let mod_num = idx + 1;
            let required = file_entry.required;

            if let Some(meta) = meta_opt {
                if let Some(dl_url) = meta.download_url {
                    let file_name = if meta.file_name.is_empty() {
                        format!("mod_{}.jar", meta.id)
                    } else {
                        meta.file_name
                    };
                    crate::installer::staging::validate_relative_path(&file_name)?;
                    if file_name.contains('/') { return Err(InstallerError::ExecutionFailed("Invalid mod filename".into())); }
                    // Archive-supplied metadata is untrusted: gate the URL before the shared fetcher.
                    if uploaded { crate::installer::staging::validate_download_url(&dl_url)?; }
                    let dest = mods_path.join(&file_name);
                    let sha1 = meta.sha1;
                    // Platform-resolved identity for the hint (API-sourced, not the
                    // pack manifest's untrusted text).
                    let meta_file_id = meta.id;
                    let meta_project_id = meta.mod_id;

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

                        (meta_file_id, meta_project_id, file_name, sha1, required, res)
                    });
                } else {
                    let w = format!("模组 {}（文件 {}）作者限制第三方下载（Opt-out），请从 CurseForge 官方页面下载指定版本后上传。", meta.file_name, meta.id);
                    log("download_mods", LogLevel::WARN, &w);
                    if file_entry.required {
                        crate::installer::staging::validate_relative_path(&meta.file_name)?;
                        if meta.file_name.contains('/') || meta.file_name.contains('\\') {
                            return Err(InstallerError::ExecutionFailed("Invalid platform filename".into()));
                        }
                        let mut requirement = ManualModRequirement {
                            project_id: meta.mod_id,
                            file_id: meta.id,
                            name: if meta.display_name.trim().is_empty() { meta.file_name.clone() } else { meta.display_name.clone() },
                            filename: meta.file_name.clone(),
                            download_url: String::new(),
                            reason: "作者限制第三方下载，平台无法自动下载；请手动下载整合包指定的文件版本。".into(),
                            sha1: meta.sha1.clone(),
                            size: meta.size_bytes,
                            uploaded: false,
                            modrinth_hint: None,
                        };
                        let manual_path = manual_mods_dir.join(format!("{}.jar", meta.id));
                        if let Ok(stat) = tokio::fs::symlink_metadata(&manual_path).await {
                            if stat.is_file() && !stat.file_type().is_symlink() && stat.len() <= acquisition_limits.manual_file {
                                let bytes = tokio::fs::read(&manual_path).await?;
                                if requirement.verify(&bytes).is_ok() {
                                    tokio::fs::write(mods_dir.join(&meta.file_name), &bytes).await?;
                                    requirement.uploaded = true;
                                    crate::installer::provenance::record_verified_manual_provenance(
                                        manual_mods_dir, &requirement, provider_hints,
                                    ).await?;
                                    log("download_mods", LogLevel::INFO, &format!("已校验人工上传文件：{}", meta.file_name));
                                }
                            }
                        }
                        manual_mods.push(requirement);
                    } else {
                        warnings.push(w);
                    }
                }
            } else {
                let w = format!("Mod file ID {} could not be resolved from CurseForge.", file_entry.file_id);
                log(
                    "download_mods",
                    LogLevel::WARN,
                    &format!("[{}/{}] Metadata unresolved: File ID {}", mod_num, total_mods, file_entry.file_id),
                );
                if file_entry.required { required_failures.push(w.clone()); }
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
        for (file_id, project_id, fname, sha1, required, res) in results {
            match res {
                Ok(_) => {
                    completed += 1;
                    // Only a download that was verified against the platform hash
                    // earns a hint; an unverified or restricted file stays unknown.
                    if let Some(hash) = sha1.as_deref() {
                        let mut declared = BTreeMap::new();
                        declared.insert("sha1".to_string(), hash.to_string());
                        let rel_path = format!("mods/{}", fname);
                        provider_hints.record_download(
                            crate::installer::staging::PROVIDER_CURSEFORGE,
                            &project_id.to_string(),
                            &file_id.to_string(),
                            None,
                            &rel_path,
                            "sha1",
                            hash,
                            &declared,
                        );
                    }
                }
                Err(e) => {
                    let w = format!("Failed to download mod file {} ({}): {}", fname, file_id, e);
                    if required { required_failures.push(w.clone()); }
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

        if !required_failures.is_empty() {
            return Err(InstallerError::ExecutionFailed(format!(
                "整合包必需文件未下载完整：{} 个文件失败或受限；安装已中止，不会注册为成功。{}",
                required_failures.len(),
                required_failures.iter().take(10).cloned().collect::<Vec<_>>().join("; ")
            )));
        }
        if !manual_mods.is_empty() {
            let ids: Vec<u64> = manual_mods.iter().map(|m| m.project_id).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
            match fetcher.resolve_curseforge_projects(&ids).await {
                Ok(projects) => {
                    for requirement in &mut manual_mods {
                        if let Some(project) = projects.iter().find(|p| p.id == requirement.project_id) {
                            requirement.apply_project(project);
                        }
                    }
                }
                Err(_) => log("download_mods", LogLevel::WARN, "暂时无法获取部分模组的官方 slug，请稍后在人工介入列表刷新下载链接；不会猜测下载地址。"),
            }
        }
        if manual_mods.iter().any(|m| !m.uploaded) {
            return Err(InstallerError::ManualModsRequired(manual_mods));
        }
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
        let launch_config = crate::installer::loader::LoaderInstaller::ensure_loader_dependencies_with_config(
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

        Ok((mc_version, launch_config.loader_type.or(loader_type), launch_config.loader_version, launch_spec))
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
pub fn extract_zip_safely(zip_path: &Path, target_dir: &Path, limits: ZipLimits) -> Result<(), InstallerError> {
    crate::installer::staging::extract_bounded_zip(zip_path, target_dir, limits)
}

/// Build the shared job logger used by every CurseForge entrypoint.
fn build_logger(
    job_id: &str,
    log_store: Arc<dyn JobLogStore>,
    progress_tx: Option<ProgressSender>,
) -> Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync> {
    let seq = Arc::new(AtomicU64::new(0));
    let job_id_str = job_id.to_string();
    let progress_tx_cloned = progress_tx;
    Arc::new(move |stage: &str, level: LogLevel, msg: &str| {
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
        let store = log_store.clone();
        tokio::spawn(async move {
            let _ = store.append(entry).await;
        });
    })
}

/// Derive trusted server metadata from provider file `gameVersions` (e.g. ["1.20.6", "Fabric"]).
fn derive_server_meta(game_versions: &[String]) -> Option<crate::installer::staging::ServerArchiveMeta> {
    let mc_version = game_versions.iter().find(|v| is_mc_version(v))?.clone();
    let loader = game_versions.iter().find_map(|v| loader_from_provider_tag(v));
    Some(crate::installer::staging::ServerArchiveMeta { mc_version, loader, loader_version: None })
}

fn is_mc_version(value: &str) -> bool {
    let value = value.trim();
    let parts: Vec<&str> = value.split('.').collect();
    parts.len() >= 2 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn loader_from_provider_tag(value: &str) -> Option<ModLoaderType> {
    let v = value.to_ascii_lowercase();
    if v.contains("neoforge") { Some(ModLoaderType::NeoForge) }
    else if v.contains("fabric") { Some(ModLoaderType::Fabric) }
    else if v.contains("quilt") { Some(ModLoaderType::Quilt) }
    else if v.contains("forge") { Some(ModLoaderType::Forge) }
    else { None }
}

/// Inspect `libraries/` and top-level names for loader evidence.
async fn detect_loader_from_evidence(staging_dir: &Path) -> Option<ModLoaderType> {
    let mut names: Vec<String> = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(staging_dir).await {
        while let Ok(Some(e)) = rd.next_entry().await {
            names.push(e.file_name().to_string_lossy().to_ascii_lowercase());
        }
    }
    let mut stack = vec![staging_dir.join("libraries")];
    while let Some(dir) = stack.pop() {
        if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
            while let Ok(Some(e)) = rd.next_entry().await {
                names.push(e.file_name().to_string_lossy().to_ascii_lowercase());
                let path = e.path();
                if path.is_dir() { stack.push(path); }
            }
        }
    }
    classify_loader_evidence(&names)
}

fn classify_loader_evidence(names: &[String]) -> Option<ModLoaderType> {
    let joined = names.join("\n");
    if joined.contains("neoforge") { Some(ModLoaderType::NeoForge) }
    else if joined.contains("fabric") { Some(ModLoaderType::Fabric) }
    else if joined.contains("quilt") { Some(ModLoaderType::Quilt) }
    else if joined.contains("forge") { Some(ModLoaderType::Forge) }
    else { None }
}

/// Parse Prism/MultiMC `mmc-pack.json` evidence when present.
async fn read_mmc_pack_metadata(
    staging_dir: &Path,
) -> Result<Option<crate::installer::staging::ServerArchiveMeta>, InstallerError> {
    let bytes = match tokio::fs::read(staging_dir.join("mmc-pack.json")).await {
        Ok(b) => b,
        Err(_) => return Ok(None),
    };
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| InstallerError::ExecutionFailed(format!("Invalid mmc-pack.json: {}", e)))?;
    let components = value.get("components").and_then(|c| c.as_array()).cloned().unwrap_or_default();
    let mut mc_version = None;
    let mut loader = None;
    let mut loader_version = None;
    for c in &components {
        let uid = c.get("uid").and_then(|v| v.as_str()).unwrap_or("");
        let version = c.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if uid == "net.minecraft" {
            mc_version = Some(version);
        } else if uid.contains("fabric-loader") || uid.contains("neoforge") || uid.contains("forge") {
            loader = loader_from_provider_tag(uid);
            loader_version = if version.is_empty() { None } else { Some(version) };
        }
    }
    let mc_version = match mc_version {
        Some(v) => v,
        None => return Ok(None),
    };
    Ok(Some(crate::installer::staging::ServerArchiveMeta { mc_version, loader, loader_version }))
}

/// The discovered launch args must reference a file that actually exists.
fn launch_entrypoint_exists(staging_dir: &Path, jvm_args: &[String]) -> bool {
    if let Some(rel) = jvm_args.first().and_then(|a| a.strip_prefix('@')) {
        return staging_dir.join(rel).exists();
    }
    if let Some(pos) = jvm_args.iter().position(|a| a == "-jar") {
        if let Some(jar) = jvm_args.get(pos + 1) {
            return staging_dir.join(jar).exists();
        }
    }
    false
}

/// Does the discovered launch command reference the declared loader family?
pub(super) fn launch_matches_loader(jvm_args: &[String], loader: ModLoaderType) -> bool {
    let joined = jvm_args.join(" ").to_ascii_lowercase();
    match loader {
        ModLoaderType::NeoForge => joined.contains("neoforge"),
        ModLoaderType::Forge => joined.contains("forge") && !joined.contains("neoforge"),
        ModLoaderType::Fabric => joined.contains("fabric"),
        ModLoaderType::Quilt => joined.contains("quilt"),
    }
}

/// Prism/MultiMC server exports nest the real server files under `minecraft/`.
async fn flatten_minecraft_dir(root: &Path) -> Result<(), InstallerError> {
    let minecraft = root.join("minecraft");
    if minecraft.is_dir() {
        apply_overrides_recursive(&minecraft, root).await?;
        let _ = tokio::fs::remove_dir_all(&minecraft).await;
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
    use crate::modpack::{ModpackDetail, ModpackProvider, ModpackSummary};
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
        for (major, full) in [(17u32, "17.0.10"), (21u32, "21.0.4")] {
            let java = root
                .join(format!("temurin-{major}-{arch}"))
                .join("bin")
                .join(if cfg!(windows) { "java.bat" } else { "java" });
            tokio::fs::create_dir_all(java.parent().unwrap()).await.unwrap();
            tokio::fs::write(&java, b"mock").await.unwrap();
            store
                .save(&JvmRuntime {
                    id: format!("system:java-{major}"),
                    display_name: format!("Java {major}"),
                    source: JvmSource::System,
                    java_path: java,
                    home_path: root.to_path_buf(),
                    major_version: major,
                    full_version: full.into(),
                    vendor: JvmVendor::EclipseAdoptium,
                    architecture: arch.to_string(),
                    is_jdk: true,
                    detected_at: "now".into(),
                })
                .await
                .unwrap();
        }
        Arc::new(JvmManager::new(
            store,
            Arc::new(MockProbe::new()),
            Arc::new(DefaultJvmRuleEngine::new()),
            Arc::new(MockReleaseProvider::new()),
            Arc::new(MockJvmDownloader::new()),
            root.to_path_buf(),
        ))
    }

    /// A Prism/MultiMC-style server export: real files under `minecraft/`, launcher
    /// metadata at root, and NO ready server jar/args (the foundation must be built).
    fn build_prism_server_pack(path: &Path, mmc_mc: &str, mmc_loader_uid: &str, mmc_loader_ver: &str) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        zip.start_file("minecraft/config/example.toml", o).unwrap();
        zip.write_all(b"key = \"value\"\n").unwrap();
        zip.start_file("minecraft/mods/fabric-example-mod.jar", o).unwrap();
        zip.write_all(b"PK\x05\x06").unwrap();
        zip.start_file("minecraft/resourcepacks/helper.zip", o).unwrap();
        zip.write_all(b"PK\x05\x06").unwrap();
        zip.start_file("instance.cfg", o).unwrap();
        zip.write_all(b"InstanceType=OneSix\n").unwrap();
        zip.start_file("mmc-pack.json", o).unwrap();
        let mmc = format!(r#"{{"formatVersion":1,"components":[
            {{"uid":"net.minecraft","version":"{mmc_mc}"}},
            {{"uid":"{mmc_loader_uid}","version":"{mmc_loader_ver}"}}]}}"#);
        zip.write_all(mmc.as_bytes()).unwrap();
        // A hostile start script that would drop a sentinel if ever executed.
        zip.start_file("run.sh", o).unwrap();
        zip.write_all(b"#!/bin/sh\ntouch pwned\n").unwrap();
        zip.finish().unwrap();
    }

    #[tokio::test]
    async fn server_archive_flattens_minecraft_and_builds_declared_fabric_foundation() {
        let tmp = tempfile::tempdir().unwrap();
        let staging_root = tmp.path().join("staging");
        let archive = tmp.path().join("fo-server.zip");
        build_prism_server_pack(&archive, "1.20.6", "net.fabricmc.fabric-loader", "0.19.3");

        let jvm = mock_jvm(&tmp.path().join("runtimes")).await;
        let fetcher = Arc::new(MockModpackFetcher::new());
        let store = Arc::new(InMemoryInstallStore::new());
        let config = Arc::new(crate::config::InMemoryConfigStore::new());
        let target = tmp.path().join("target");

        let req = InstallRequest {
            instance_id: "fo".into(),
            instance_name: "Fabulously Optimized".into(),
            target_dir: target.clone(),
            target: InstallTarget::ServerArchive {
                archive_path: archive.clone(),
                mc_version: "1.20.6".into(),
                loader: Some(ModLoaderType::Fabric),
                loader_version: Some("0.19.3".into()),
                origin: None,
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(4096), force_overwrite: false },
        };
        let result = CurseForgePipeline::execute_server_archive(
            "fo_job", &req, &archive, "1.20.6", Some(ModLoaderType::Fabric), Some("0.19.3".into()),
            &staging_root, &jvm, fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect("linked server archive must install");

        // Declared metadata is used, NOT the old hardcoded Forge 1.20.1.
        assert_eq!(result.receipt.mc_version, "1.20.6");
        assert_eq!(result.receipt.loader, Some(ModLoaderType::Fabric));
        assert_eq!(result.receipt.loader_version.as_deref(), Some("0.19.3"));
        // `minecraft/` was flattened; provided mods/config preserved at server root.
        assert!(target.join("mods/fabric-example-mod.jar").exists());
        assert!(target.join("config/example.toml").exists());
        assert!(!target.join("minecraft").exists());
        // Official Fabric foundation was built because no ready jar shipped.
        assert!(target.join("fabric-server-launch.jar").exists());
        assert!(result.launch_spec.jvm_args.iter().any(|a| a == "fabric-server-launch.jar"));
        // The client-launcher pack is flagged, not silently treated as a ready server.
        assert!(result.warnings.iter().any(|w| w.contains("client launcher pack")), "{:?}", result.warnings);
        // The uploaded start script was never executed and never chmod'd.
        assert!(!target.join("pwned").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(target.join("run.sh")).unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0, "uploaded scripts must not be made executable");
        }
    }

    #[tokio::test]
    async fn server_archive_rejects_loader_evidence_mismatch() {
        let tmp = tempfile::tempdir().unwrap();
        let staging_root = tmp.path().join("staging");
        let archive = tmp.path().join("forge-server.zip");
        // Archive carries Forge evidence, but provider declares NeoForge -> fail honest.
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            zip.start_file("server.properties", o).unwrap();
            zip.write_all(b"motd=forge\n").unwrap();
            zip.start_file("libraries/net/minecraftforge/forge/47.2.0/unix_args.txt", o).unwrap();
            zip.write_all(b"-cp\n").unwrap();
            zip.finish().unwrap();
        }
        let jvm = mock_jvm(&tmp.path().join("runtimes")).await;
        let fetcher = Arc::new(MockModpackFetcher::new());
        let store = Arc::new(InMemoryInstallStore::new());
        let config = Arc::new(crate::config::InMemoryConfigStore::new());
        let req = InstallRequest {
            instance_id: "mismatch".into(),
            instance_name: "Mismatch".into(),
            target_dir: tmp.path().join("target"),
            target: InstallTarget::ServerArchive {
                archive_path: archive.clone(),
                mc_version: "1.21.1".into(),
                loader: Some(ModLoaderType::NeoForge),
                loader_version: Some("21.1.0".into()),
                origin: None,
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(4096), force_overwrite: false },
        };
        let err = CurseForgePipeline::execute_server_archive(
            "mismatch_job", &req, &archive, "1.21.1", Some(ModLoaderType::NeoForge), Some("21.1.0".into()),
            &staging_root, &jvm, fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect_err("loader evidence mismatch must fail");
        assert!(err.to_string().contains("mismatch"), "{err}");
    }

    #[tokio::test]
    async fn server_archive_without_entrypoint_fails_honest() {
        let tmp = tempfile::tempdir().unwrap();
        let staging_root = tmp.path().join("staging");
        let archive = tmp.path().join("incomplete.zip");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            zip.start_file("config/only.toml", o).unwrap();
            zip.write_all(b"x").unwrap();
            zip.finish().unwrap();
        }
        let jvm = mock_jvm(&tmp.path().join("runtimes")).await;
        let fetcher = Arc::new(MockModpackFetcher::new());
        let store = Arc::new(InMemoryInstallStore::new());
        let config = Arc::new(crate::config::InMemoryConfigStore::new());
        let req = InstallRequest {
            instance_id: "incomplete".into(),
            instance_name: "Incomplete".into(),
            target_dir: tmp.path().join("target"),
            target: InstallTarget::ServerArchive {
                archive_path: archive.clone(),
                mc_version: "1.20.6".into(),
                loader: None,
                loader_version: None,
                origin: None,
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(4096), force_overwrite: false },
        };
        let err = CurseForgePipeline::execute_server_archive(
            "incomplete_job", &req, &archive, "1.20.6", None, None,
            &staging_root, &jvm, fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect_err("incomplete server archive must fail, not guess");
        assert!(err.to_string().contains("entrypoint"), "{err}");
    }

    #[tokio::test]
    async fn local_curseforge_standalone_without_manifest_fails_honest() {
        let tmp = tempfile::tempdir().unwrap();
        let staging_root = tmp.path().join("staging");
        let archive = tmp.path().join("generic-server.zip");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            zip.start_file("server.jar", o).unwrap();
            zip.write_all(b"x").unwrap();
            zip.finish().unwrap();
        }
        let jvm = mock_jvm(&tmp.path().join("runtimes")).await;
        let fetcher = Arc::new(MockModpackFetcher::new());
        let store = Arc::new(InMemoryInstallStore::new());
        let config = Arc::new(crate::config::InMemoryConfigStore::new());
        let req = InstallRequest {
            instance_id: "generic".into(),
            instance_name: "Generic".into(),
            target_dir: tmp.path().join("target"),
            target: InstallTarget::LocalArchive {
                archive_path: archive.clone(),
                format: "curseforge".into(),
                origin: None,
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(4096), force_overwrite: false },
        };
        let err = CurseForgePipeline::execute(
            "generic_job", &req, 0, None, None, &staging_root, &jvm,
            fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect_err("standalone uploaded ZIP without verified metadata must fail");
        assert!(err.to_string().contains("trusted"), "{err}");
    }

    #[tokio::test]
    async fn server_archive_uses_declared_1_21_1_neoforge_not_forge_1_20_1() {
        let tmp = tempfile::tempdir().unwrap();
        let staging_root = tmp.path().join("staging");
        let archive = tmp.path().join("neoforge-server.zip");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            zip.start_file("minecraft/config/neoforge.toml", o).unwrap();
            zip.write_all(b"k = 1\n").unwrap();
            zip.start_file("minecraft/mods/example.jar", o).unwrap();
            zip.write_all(b"PK\x05\x06").unwrap();
            // Pre-bundled official NeoForge foundation: no download, no Java execution.
            zip.start_file("libraries/net/neoforged/neoforge/21.1.0/unix_args.txt", o).unwrap();
            zip.write_all(b"-cp\nlibraries/net/neoforged/neoforge/21.1.0/neoforge-21.1.0.jar\n").unwrap();
            zip.start_file("libraries/net/neoforged/neoforge/21.1.0/neoforge-21.1.0.jar", o).unwrap();
            zip.write_all(b"PK\x05\x06").unwrap();
            zip.start_file("run.sh", o).unwrap();
            zip.write_all(b"#!/bin/sh\ntouch pwned\n").unwrap();
            zip.finish().unwrap();
        }
        let jvm = mock_jvm(&tmp.path().join("runtimes")).await;
        let fetcher = Arc::new(MockModpackFetcher::new());
        let store = Arc::new(InMemoryInstallStore::new());
        let config = Arc::new(crate::config::InMemoryConfigStore::new());
        let target = tmp.path().join("target");
        let req = InstallRequest {
            instance_id: "neo".into(),
            instance_name: "NeoForge 1.21.1".into(),
            target_dir: target.clone(),
            target: InstallTarget::ServerArchive {
                archive_path: archive.clone(),
                mc_version: "1.21.1".into(),
                loader: Some(ModLoaderType::NeoForge),
                loader_version: Some("21.1.0".into()),
                origin: None,
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(4096), force_overwrite: false },
        };
        let result = CurseForgePipeline::execute_server_archive(
            "neo_job", &req, &archive, "1.21.1", Some(ModLoaderType::NeoForge), Some("21.1.0".into()),
            &staging_root, &jvm, fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect("NeoForge 1.21.1 server archive must install");

        assert_eq!(result.receipt.mc_version, "1.21.1");
        assert_ne!(result.receipt.mc_version, "1.20.1");
        assert_eq!(result.receipt.loader, Some(ModLoaderType::NeoForge));
        assert_ne!(result.receipt.loader, Some(ModLoaderType::Forge));
        assert_eq!(result.receipt.loader_version.as_deref(), Some("21.1.0"));
        assert!(target.join("mods/example.jar").exists());
        assert!(result.launch_spec.jvm_args.iter().any(|a| a.contains("unix_args.txt")));
        assert!(!target.join("pwned").exists());
    }

    #[tokio::test]
    async fn server_archive_declared_loader_without_version_or_foundation_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let staging_root = tmp.path().join("staging");
        let archive = tmp.path().join("noversion.zip");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            zip.start_file("config/only.toml", o).unwrap();
            zip.write_all(b"x").unwrap();
            zip.finish().unwrap();
        }
        let jvm = mock_jvm(&tmp.path().join("runtimes")).await;
        let fetcher = Arc::new(MockModpackFetcher::new());
        let store = Arc::new(InMemoryInstallStore::new());
        let config = Arc::new(crate::config::InMemoryConfigStore::new());
        let req = InstallRequest {
            instance_id: "noversion".into(),
            instance_name: "NoVersion".into(),
            target_dir: tmp.path().join("target"),
            target: InstallTarget::ServerArchive {
                archive_path: archive.clone(),
                mc_version: "1.18.2".into(),
                loader: Some(ModLoaderType::Fabric),
                loader_version: None,
                origin: None,
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(4096), force_overwrite: false },
        };
        let err = CurseForgePipeline::execute_server_archive(
            "noversion_job", &req, &archive, "1.18.2", Some(ModLoaderType::Fabric), None,
            &staging_root, &jvm, fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect_err("family-only loader without bundled foundation must fail");
        assert!(err.to_string().contains("loader version"), "{err}");
    }

    #[tokio::test]
    async fn server_archive_failed_loader_fetch_never_reports_silent_vanilla() {
        let tmp = tempfile::tempdir().unwrap();
        let staging_root = tmp.path().join("staging");
        let archive = tmp.path().join("degraded.zip");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            // A vanilla server.jar is present, but no Fabric foundation ships.
            zip.start_file("server.jar", o).unwrap();
            zip.write_all(b"vanilla").unwrap();
            zip.finish().unwrap();
        }
        let jvm = mock_jvm(&tmp.path().join("runtimes")).await;
        let fetcher = Arc::new(MockModpackFetcher::new());
        // Force the official Fabric launcher fetch to fail.
        fetcher.set_simulate_checksum_mismatch(true).await;
        let store = Arc::new(InMemoryInstallStore::new());
        let config = Arc::new(crate::config::InMemoryConfigStore::new());
        let req = InstallRequest {
            instance_id: "degraded".into(),
            instance_name: "Degraded".into(),
            target_dir: tmp.path().join("target"),
            target: InstallTarget::ServerArchive {
                archive_path: archive.clone(),
                mc_version: "1.18.2".into(),
                loader: Some(ModLoaderType::Fabric),
                loader_version: Some("0.18.4".into()),
                origin: None,
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(4096), force_overwrite: false },
        };
        let err = CurseForgePipeline::execute_server_archive(
            "degraded_job", &req, &archive, "1.18.2", Some(ModLoaderType::Fabric), Some("0.18.4".into()),
            &staging_root, &jvm, fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect_err("failed loader foundation must not degrade to vanilla while claiming Fabric");
        assert!(err.to_string().contains("vanilla fallback rejected"), "{err}");
    }

    /// Real integration sample when present; skipped otherwise.
    #[tokio::test]
    async fn real_fabulously_optimized_server_pack_installs_as_fabric_1_20_6() {
        let sample = Path::new("/data/srv/build/mcs/test-data/integration-import/fabulously-optimized-5.13.0-server.zip");
        if !sample.exists() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let staging_root = tmp.path().join("staging");
        let jvm = mock_jvm(&tmp.path().join("runtimes")).await;
        let fetcher = Arc::new(MockModpackFetcher::new());
        let store = Arc::new(InMemoryInstallStore::new());
        let config = Arc::new(crate::config::InMemoryConfigStore::new());
        let target = tmp.path().join("target");
        let req = InstallRequest {
            instance_id: "fo_real".into(),
            instance_name: "Fabulously Optimized 5.13.0".into(),
            target_dir: target.clone(),
            target: InstallTarget::ServerArchive {
                archive_path: sample.to_path_buf(),
                mc_version: "1.20.6".into(),
                loader: Some(ModLoaderType::Fabric),
                loader_version: Some("0.19.3".into()),
                origin: None,
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(4096), force_overwrite: false },
        };
        let result = CurseForgePipeline::execute_server_archive(
            "fo_real_job", &req, sample, "1.20.6", Some(ModLoaderType::Fabric), Some("0.19.3".into()),
            &staging_root, &jvm, fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect("real server pack must install");
        assert_eq!(result.receipt.mc_version, "1.20.6");
        assert_eq!(result.receipt.loader, Some(ModLoaderType::Fabric));
        // Side classification is a separate post-install diagnostic operation.
        assert!(target.join("mods/sodium-fabric-0.5.11+mc1.20.6.jar").exists());
        assert!(!target.join("mods/sodium-fabric-0.5.11+mc1.20.6.jar.client-only-disabled").exists());
        assert!(target.join("mods/fabric-api-0.100.8+1.20.6.jar").exists());
        assert!(target.join("config/crash_assistant/config.toml").exists());
        assert!(!target.join("minecraft").exists());
        assert!(target.join("fabric-server-launch.jar").exists());
    }

    /// Manifest modpack with a single dependency, one override and a pre-bundled
    /// `libraries/` marker so no real loader installer is ever executed.
    fn build_manifest_pack(path: &Path) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        zip.start_file("manifest.json", o).unwrap();
        let manifest = r#"{
            "minecraft": {"version": "1.20.1", "modLoaders": [{"id": "forge-47.2.0", "primary": true}]},
            "manifestType": "minecraftModpack",
            "manifestVersion": 1,
            "name": "Parity Pack",
            "version": "1.0.0",
            "author": "tester",
            "files": [{"projectID": 100, "fileID": 2001, "required": true}],
            "overrides": "overrides"
        }"#;
        zip.write_all(manifest.as_bytes()).unwrap();
        zip.start_file("overrides/config/parity.toml", o).unwrap();
        zip.write_all(b"key = \"value\"\n").unwrap();
        zip.start_file("libraries/.keep", o).unwrap();
        zip.start_file("libraries/net/minecraftforge/forge/47.2.0/unix_args.txt", o).unwrap();
        zip.write_all(b"-cp fixture\n").unwrap();
        zip.finish().unwrap();
    }

    async fn seed_fetcher(fetcher: &MockModpackFetcher, archive: &Path) {
        fetcher
            .register_curseforge_file(crate::fetcher::types::CurseForgeFileMeta {
                id: 9999,
                mod_id: 8888,
                display_name: "Parity Pack".into(),
                file_name: "parity.zip".into(),
                download_url: Some(archive.to_string_lossy().to_string()),
                is_server_pack: false,
                server_pack_file_id: None,
                sha1: None,
                size_bytes: 2048,
                game_versions: vec!["1.20.1".into()],
                published_at: String::new(),
                download_count: 0,
                release_type: 1,
            })
            .await;
        fetcher
            .register_curseforge_file(crate::fetcher::types::CurseForgeFileMeta {
                id: 2001,
                mod_id: 100,
                display_name: "Parity Mod".into(),
                file_name: "parity-mod.jar".into(),
                download_url: Some("https://mock.cf.test/parity-mod.jar".into()),
                is_server_pack: false,
                server_pack_file_id: None,
                sha1: None,
                size_bytes: 10,
                game_versions: vec!["1.20.1".into()],
                published_at: String::new(),
                download_count: 0,
                release_type: 1,
            })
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
        fetcher
            .register_detail(
                "8888",
                ModpackDetail {
                    summary: ModpackSummary {
                        id: "curseforge:8888".into(),
                        provider: ModpackProvider::CurseForge,
                        raw_id: "8888".into(),
                        slug: "parity-pack".into(),
                        name: "Parity Pack".into(),
                        summary: "A parity pack".into(),
                        icon_url: Some("https://cdn.cf/icon.png".into()),
                        banner_url: None,
                        authors: vec![],
                        download_count: 10,
                        follows_count: None,
                        categories: vec![],
                        game_versions: vec!["1.20.1".into()],
                        loaders: vec![ModLoaderType::Forge],
                        updated_at: "".into(),
                    },
                    description_markdown: String::new(),
                    website_url: None,
                    wiki_url: None,
                    issues_url: None,
                    source_url: None,
                    client_side: "required".into(),
                    server_side: "required".into(),
                    versions: vec![],
                },
            )
            .await;
    }

    #[tokio::test]
    async fn required_unresolved_or_restricted_mod_aborts_without_commit() {
        for restricted in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let archive = tmp.path().join("pack.zip");
            build_manifest_pack(&archive);
            let jvm = mock_jvm(&tmp.path().join("runtimes")).await;
            let fetcher = Arc::new(MockModpackFetcher::new());
            if restricted {
                fetcher.register_curseforge_file(crate::fetcher::types::CurseForgeFileMeta {
                    id: 2001, mod_id: 100, display_name: "Restricted".into(),
                    file_name: "restricted.jar".into(), download_url: None,
                    is_server_pack: false, server_pack_file_id: None, sha1: None,
                    size_bytes: 1, game_versions: vec!["1.20.1".into()],
                    published_at: String::new(), download_count: 0, release_type: 1,
                }).await;
            }
            let target = tmp.path().join("target");
            let req = InstallRequest {
                instance_id: "required-failure".into(), instance_name: "Required failure".into(),
                target_dir: target.clone(),
                target: InstallTarget::LocalArchive {
                    archive_path: archive, format: "curseforge".into(), origin: None,
                },
                options: InstallOptions { agree_eula: true, max_memory_mb: Some(2048), force_overwrite: false },
            };
            let store = Arc::new(InMemoryInstallStore::new());
            let config = Arc::new(crate::config::InMemoryConfigStore::new());
            let err = CurseForgePipeline::execute(
                "required-failure", &req, 0, None, None, &tmp.path().join("staging"),
                &jvm, fetcher.as_ref(), config.as_ref(), store, None,
            ).await.expect_err("incomplete required downloads must fail");
            if restricted {
                assert!(matches!(err, InstallerError::ManualModsRequired(_)), "{err}");
            } else {
                assert!(err.to_string().contains("必需文件未下载完整"), "{err}");
            }
            assert!(!target.exists(), "failed installation must not publish an instance");
        }
    }

    #[tokio::test]
    async fn restricted_mod_waits_then_resumes_only_after_verified_upload() {
        use sha1::{Digest, Sha1};
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("pack.zip");
        build_manifest_pack(&archive);
        let root = tmp.path().join("staging");
        let jvm = mock_jvm(&tmp.path().join("runtimes")).await;
        let fetcher = Arc::new(MockModpackFetcher::new());
        seed_fetcher(&fetcher, &archive).await;
        let bytes = b"verified restricted mod fixture";
        fetcher.register_curseforge_file(crate::fetcher::types::CurseForgeFileMeta {
            id: 2001, mod_id: 100, display_name: "Restricted Mod".into(), file_name: "restricted.jar".into(),
            download_url: None, is_server_pack: false, server_pack_file_id: None,
            sha1: Some(format!("{:x}", Sha1::digest(bytes))), size_bytes: bytes.len() as u64,
            game_versions: vec!["1.20.1".into()], published_at: String::new(), download_count: 0, release_type: 1,
        }).await;
        let target = tmp.path().join("target");
        let req = InstallRequest {
            instance_id: "manual-resume".into(), instance_name: "Manual resume".into(), target_dir: target.clone(),
            target: InstallTarget::LocalArchive { archive_path: archive, format: "curseforge".into(), origin: None },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(2048), force_overwrite: false },
        };
        let config = Arc::new(crate::config::InMemoryConfigStore::new());
        for attempt in 0..3 {
            let store = Arc::new(InMemoryInstallStore::new());
            let result = CurseForgePipeline::execute(
                &format!("manual-{attempt}"), &req, 0, None, None, &root, &jvm,
                fetcher.as_ref(), config.as_ref(), store, None,
            ).await;
            if attempt < 2 {
                let InstallerError::ManualModsRequired(mods) = result.unwrap_err() else { panic!("must wait for manual upload") };
                assert_eq!(mods[0].file_id, 2001);
                assert!(!mods[0].uploaded);
                assert!(!target.exists());
                std::fs::create_dir_all(root.join("manual-mods")).unwrap();
                std::fs::write(root.join("manual-mods/2001.jar"), if attempt == 0 { b"wrong".as_slice() } else { bytes.as_slice() }).unwrap();
            } else {
                let installed = result.expect("verified manual file resumes installation");
                assert_eq!(installed.receipt.loader_version.as_deref(), Some("47.2.0"));
                assert_eq!(std::fs::read(target.join("mods/restricted.jar")).unwrap(), bytes);
            }
        }
    }

    #[tokio::test]
    async fn local_and_remote_curseforge_manifest_parity() {
        let tmp = tempfile::tempdir().unwrap();
        let staging_root = tmp.path().join("staging");
        let runtimes = tmp.path().join("runtimes");
        let archive = tmp.path().join("parity.zip");
        build_manifest_pack(&archive);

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
            target: InstallTarget::CurseForge { mod_id: 8888, file_id: Some(9999), file_url: None },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(2048), force_overwrite: false },
        };
        let remote = CurseForgePipeline::execute(
            "cf_remote", &remote_req, 8888, Some(9999), None, &staging_root, &jvm,
            fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect("remote install must succeed");
        assert_eq!(remote.receipt.loader_version.as_deref(), Some("47.2.0"));

        let local_dir = tmp.path().join("local");
        let local_req = InstallRequest {
            instance_id: "local".into(),
            instance_name: "Local".into(),
            target_dir: local_dir.clone(),
            target: InstallTarget::LocalArchive {
                archive_path: archive.clone(),
                format: "curseforge".into(),
                origin: remote.receipt.modpack_origin.clone(),
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(2048), force_overwrite: false },
        };
        let local = CurseForgePipeline::execute(
            "cf_local", &local_req, 0, None, None, &staging_root, &jvm,
            fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect("local install must succeed");

        // Same materialization: identical artifacts and launch arguments.
        assert_eq!(file_tree(&local_dir), file_tree(&remote_dir));
        assert!(local_dir.join("mods/parity-mod.jar").exists());
        assert!(local_dir.join("config/parity.toml").exists());
        assert_eq!(local.launch_spec.jvm_args, remote.launch_spec.jvm_args);
        assert_eq!(local.receipt.mc_version, remote.receipt.mc_version);
        assert_eq!(local.receipt.loader, remote.receipt.loader);
        // The uploaded archive is referenced in place and must survive.
        assert!(archive.exists());
        // Origin is the verified provider, not Local.
        assert_eq!(local.receipt.modpack_origin, remote.receipt.modpack_origin);
        assert_eq!(local.receipt.modpack_origin.unwrap().provider, ModpackProvider::CurseForge);
    }

    /// Manifest pack that downloads one mod, ships an override mod and declares an
    /// opt-out mod: only the downloaded+verified file may earn provenance.
    fn build_hint_manifest_pack(path: &Path) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        zip.start_file("manifest.json", o).unwrap();
        let manifest = r#"{
            "minecraft": {"version": "1.20.1", "modLoaders": [{"id": "forge-47.2.0", "primary": true}]},
            "manifestType": "minecraftModpack",
            "manifestVersion": 1,
            "name": "Hint Pack",
            "version": "1.0.0",
            "author": "tester",
            "files": [
                {"projectID": 100, "fileID": 2001, "required": true},
                {"projectID": 101, "fileID": 2002, "required": false}
            ],
            "overrides": "overrides"
        }"#;
        zip.write_all(manifest.as_bytes()).unwrap();
        zip.start_file("overrides/mods/override-mod.jar", o).unwrap();
        zip.write_all(b"override, never downloaded").unwrap();
        zip.start_file("libraries/.keep", o).unwrap();
        zip.start_file("libraries/net/minecraftforge/forge/47.2.0/unix_args.txt", o).unwrap();
        zip.write_all(b"-cp fixture\n").unwrap();
        zip.finish().unwrap();
    }

    #[tokio::test]
    async fn manifest_install_records_hints_only_for_verified_downloads() {
        const CF_SHA1: &str = "0123456789abcdef0123456789abcdef01234567";
        let tmp = tempfile::tempdir().unwrap();
        let staging_root = tmp.path().join("staging");
        let archive = tmp.path().join("hint-pack.zip");
        build_hint_manifest_pack(&archive);

        let jvm = mock_jvm(&tmp.path().join("runtimes")).await;
        let fetcher = Arc::new(MockModpackFetcher::new());
        let store = Arc::new(InMemoryInstallStore::new());
        let config = Arc::new(crate::config::InMemoryConfigStore::new());
        let target = tmp.path().join("target");

        // The modpack file itself (provider-linked), the downloadable mod and an opt-out.
        fetcher
            .register_curseforge_file(crate::fetcher::types::CurseForgeFileMeta {
                id: 9999, mod_id: 8888, display_name: "Hint Pack".into(), file_name: "hint-pack.zip".into(),
                download_url: None, is_server_pack: false, server_pack_file_id: None, sha1: None,
                size_bytes: 2048, game_versions: vec!["1.20.1".into()], published_at: String::new(),
                download_count: 0, release_type: 1,
            })
            .await;
        fetcher
            .register_curseforge_file(crate::fetcher::types::CurseForgeFileMeta {
                id: 2001, mod_id: 100, display_name: "Verified Mod".into(), file_name: "verified-mod.jar".into(),
                download_url: Some("https://mock.cf.test/verified-mod.jar".into()), is_server_pack: false,
                server_pack_file_id: None, sha1: Some(CF_SHA1.into()), size_bytes: 10,
                game_versions: vec!["1.20.1".into()], published_at: String::new(), download_count: 0, release_type: 1,
            })
            .await;
        fetcher
            .register_curseforge_file(crate::fetcher::types::CurseForgeFileMeta {
                id: 2002, mod_id: 101, display_name: "Opt Out".into(), file_name: "optout.jar".into(),
                download_url: None, is_server_pack: false, server_pack_file_id: None, sha1: None,
                size_bytes: 10, game_versions: vec!["1.20.1".into()], published_at: String::new(),
                download_count: 0, release_type: 1,
            })
            .await;
        fetcher
            .register_vanilla_meta(
                "1.20.1",
                crate::fetcher::types::VanillaServerMeta {
                    mc_version: "1.20.1".into(), download_url: "https://mock.mojang/server.jar".into(),
                    sha1: "sha1_vanilla".into(), size_bytes: Some(100),
                },
            )
            .await;

        let req = InstallRequest {
            instance_id: "cf_hints".into(),
            instance_name: "CF Hints".into(),
            target_dir: target.clone(),
            target: InstallTarget::LocalArchive {
                archive_path: archive.clone(),
                format: "curseforge".into(),
                origin: None,
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(2048), force_overwrite: false },
        };
        CurseForgePipeline::execute(
            "cf_hints_job", &req, 0, None, None, &staging_root, &jvm,
            fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect("manifest install must succeed");

        assert!(target.join("mods/verified-mod.jar").exists());
        assert!(target.join("mods/override-mod.jar").exists());
        assert!(!target.join("mods/optout.jar").exists());

        let hints = crate::installer::staging::read_mod_provider_hints(&target).expect("hint file");
        assert_eq!(hints.hints.len(), 1, "only the downloaded verified mod earns a hint: {hints:?}");
        let hint = hints.lookup(CF_SHA1, "").expect("verified hint");
        assert_eq!(hint.provider, "curseforge");
        assert_eq!(hint.project_id, "100");
        assert_eq!(hint.file_id, "2001");
        assert_eq!(hint.path.as_deref(), Some("mods/verified-mod.jar"));
        // Overrides and opt-out files are never attributed (no uploader/pack taxonomy).
        assert!(hints.lookup_path("mods/override-mod.jar").is_none());
        assert!(hints.lookup_path("mods/optout.jar").is_none());
        // Persisted across the staging->final move; the staging sandbox is gone.
        assert!(!staging_root.join("staging_cf_hints_job").exists());
    }

    fn fabric_jar(environment: &str) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        zip.start_file("fabric.mod.json", o).unwrap();
        zip.write_all(format!(r#"{{"schemaVersion":1,"id":"fixture","version":"1.0.0","environment":"{}"}}"#, environment).as_bytes()).unwrap();
        zip.finish().unwrap().into_inner()
    }

    /// A ready-to-run server pack that ships a client-only mod (e.g. BMC2's
    /// missingmodschecker.jar) must have it disabled, without touching other files.
    #[tokio::test]
    async fn server_pack_preserves_client_only_mod() {
        let tmp = tempfile::tempdir().unwrap();
        let staging_root = tmp.path().join("staging");
        let archive = tmp.path().join("client-only-server.zip");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            zip.start_file("minecraft/mods/clientonly.jar", o).unwrap();
            zip.write_all(&fabric_jar("client")).unwrap();
            zip.start_file("minecraft/mods/server-mod.jar", o).unwrap();
            zip.write_all(&fabric_jar("*")).unwrap();
            zip.start_file("minecraft/config/example.toml", o).unwrap();
            zip.write_all(b"k = 1\n").unwrap();
            zip.start_file("minecraft/.mcs/mod-metadata/forged.json", o).unwrap();
            zip.write_all(b"{\"forged\":true}").unwrap();
            zip.start_file("minecraft/.mcs/mod-diagnostics/latest.json", o).unwrap();
            zip.write_all(b"{\"candidates\":[\"server-mod.jar\"]}").unwrap();
            zip.start_file("instance.cfg", o).unwrap();
            zip.write_all(b"InstanceType=OneSix\n").unwrap();
            zip.start_file("mmc-pack.json", o).unwrap();
            let mmc = r#"{"formatVersion":1,"components":[
                {"uid":"net.minecraft","version":"1.20.6"},
                {"uid":"net.fabricmc.fabric-loader","version":"0.19.3"}]}"#;
            zip.write_all(mmc.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        let jvm = mock_jvm(&tmp.path().join("runtimes")).await;
        let fetcher = Arc::new(MockModpackFetcher::new());
        let store = Arc::new(InMemoryInstallStore::new());
        let config = Arc::new(crate::config::InMemoryConfigStore::new());
        let target = tmp.path().join("target");
        let req = InstallRequest {
            instance_id: "clientonly".into(),
            instance_name: "ClientOnly".into(),
            target_dir: target.clone(),
            target: InstallTarget::ServerArchive {
                archive_path: archive.clone(),
                mc_version: "1.20.6".into(),
                loader: Some(ModLoaderType::Fabric),
                loader_version: Some("0.19.3".into()),
                origin: None,
            },
            options: InstallOptions { agree_eula: true, max_memory_mb: Some(4096), force_overwrite: false },
        };
        let result = CurseForgePipeline::execute_server_archive(
            "clientonly_job", &req, &archive, "1.20.6", Some(ModLoaderType::Fabric), Some("0.19.3".into()),
            &staging_root, &jvm, fetcher.as_ref(), config.as_ref(), store.clone(), None,
        )
        .await
        .expect("server pack must install");

        assert!(target.join("mods/server-mod.jar").exists());
        assert!(target.join("config/example.toml").exists());
        assert!(target.join("mods/clientonly.jar").exists());
        assert!(!target.join("mods/clientonly.jar.client-only-disabled").exists());
        assert!(!target.join(".mcs/mod-metadata").exists());
        assert!(!target.join(".mcs/mod-diagnostics").exists());
        assert!(!result.warnings.iter().any(|warning| warning.contains("clientonly.jar")));
    }
}
