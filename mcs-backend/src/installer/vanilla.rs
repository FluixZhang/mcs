use crate::config::traits::ConfigStore;
use crate::fetcher::traits::ArtifactFetcher;
use crate::installer::staging::{finalize_unlink_and_commit, StagingGuard};
use crate::installer::traits::JobLogStore;
use crate::installer::types::*;
use crate::jvm::manager::JvmManager;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

/// Deliver the vanilla base for bare and pack installations through the same
/// foundation pool as validation. Uses digest-keyed SingleFlight so concurrent
/// installations wait on one transfer. Cache write-back failure (e.g. ENOSPC)
/// fails closed instead of silently proceeding into installer execution.
pub(crate) async fn place_base(
    fetcher: &dyn ArtifactFetcher, meta: &crate::fetcher::types::VanillaServerMeta, dest: &Path,
) -> Result<bool, InstallerError> {
    let Some(root) = fetcher.foundation_data_root() else {
        let hit = fetcher.is_cached("sha1", &meta.sha1).await;
        fetcher.fetch_artifact(&meta.download_url, Some(("sha1", &meta.sha1)), "server.jar", dest).await?;
        return Ok(hit);
    };
    let vanilla_label = {
        let ver = meta.mc_version.trim();
        if !ver.is_empty()
            && ver
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
        {
            format!("vanilla/{ver}/server.jar")
        } else {
            "vanilla/server.jar".to_string()
        }
    };
    let try_hit = |root: &Path, dest: &Path| {
        let root = root.to_owned();
        let hash = meta.sha1.clone();
        let size = meta.size_bytes;
        let dest = dest.to_owned();
        let label = vanilla_label.clone();
        async move {
            let Some(size) = size else { return Ok(false); };
            match tokio::task::spawn_blocking(move || {
                let hit = crate::foundation_cache::copy_sha1(&root, &hash, size, &dest)?;
                if hit.is_some() {
                    let _ = crate::foundation_cache::set_label_by_sha1(&root, &hash, size, &label);
                }
                Ok::<Option<u64>, std::io::Error>(hit)
            })
            .await
            {
                Ok(Ok(Some(_))) => Ok(true),
                Ok(Ok(None)) => Ok(false),
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(false),
                Ok(Err(e)) => Err(InstallerError::ExecutionFailed(format!("Foundation cache lookup failed: {e}"))),
                Err(e) => Err(InstallerError::ExecutionFailed(format!("Foundation cache task failed: {e}"))),
            }
        }
    };

    if try_hit(root, dest).await? {
        return Ok(true);
    }

    let sf_key = format!("sha1:{}:{}", meta.sha1.to_ascii_lowercase(), meta.size_bytes.unwrap_or(0));
    let root_owned = root.to_owned();
    let url = meta.download_url.clone();
    let sha1 = meta.sha1.clone();
    let size_opt = meta.size_bytes;
    let label_leader = vanilla_label.clone();

    let was_leader = crate::foundation_cache::coordinate_singleflight(&sf_key, || async {
        // Re-check cache after acquiring singleflight leadership.
        if try_hit(&root_owned, dest).await? {
            return Ok(());
        }
        let options = crate::fetcher::types::ArtifactDownloadOptions {
            max_bytes: size_opt.unwrap_or(512 << 20), ..Default::default()
        };
        fetcher.fetch_foundation_artifact(&url, Some(("sha1", &sha1)), "server.jar", dest, options).await?;
        let actual_size = tokio::fs::metadata(dest).await?.len();
        if let Some(size) = size_opt {
            if actual_size != size {
                return Err(InstallerError::ExecutionFailed("Mojang server.jar size differs from manifest".into()));
            }
        }
        let (r, h, d, lbl) = (root_owned.clone(), sha1.clone(), dest.to_owned(), label_leader.clone());
        match tokio::task::spawn_blocking(move || crate::foundation_cache::store_verified_labeled(&r, &d, "sha1", &h, Some(&lbl))).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                tracing::warn!(error = %e, "Foundation cache busy during server.jar write-back; continuing with verified local file");
                Ok(())
            }
            Ok(Err(e)) => Err(InstallerError::ExecutionFailed(format!(
                "Failed to persist verified server.jar into foundation cache (disk full or I/O error): {e}"
            ))),
            Err(e) => Err(InstallerError::ExecutionFailed(format!(
                "Foundation cache write task panicked: {e}"
            ))),
        }
    }).await?;

    if !was_leader {
        if try_hit(root, dest).await? {
            return Ok(true);
        }
        // Leader failed or size was unknown: fetch directly once.
        let options = crate::fetcher::types::ArtifactDownloadOptions {
            max_bytes: meta.size_bytes.unwrap_or(512 << 20), ..Default::default()
        };
        fetcher.fetch_foundation_artifact(&meta.download_url, Some(("sha1", &meta.sha1)), "server.jar", dest, options).await?;
        if let Some(size) = meta.size_bytes {
            if tokio::fs::metadata(dest).await?.len() != size {
                return Err(InstallerError::ExecutionFailed("Mojang server.jar size differs from manifest".into()));
            }
        }
        let (r, h, d, lbl) = (root.to_owned(), meta.sha1.clone(), dest.to_owned(), vanilla_label);
        match tokio::task::spawn_blocking(move || crate::foundation_cache::store_verified_labeled(&r, &d, "sha1", &h, Some(&lbl))).await {
            Ok(Ok(())) => (),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                tracing::warn!(error = %e, "Foundation cache busy during server.jar write-back; continuing with verified local file");
            }
            Ok(Err(e)) => {
                return Err(InstallerError::ExecutionFailed(format!("Failed to persist verified server.jar into foundation cache: {e}")));
            }
            Err(e) => {
                return Err(InstallerError::ExecutionFailed(format!("Foundation cache write task panicked: {e}")));
            }
        }
    }
    Ok(false)
}

pub struct VanillaPipeline;

impl VanillaPipeline {
    /// 执行 Vanilla 原版全流程安装 (全部网络与元数据拉取委托给 ArtifactFetcher)
    pub async fn execute(
        job_id: &str,
        req: &InstallRequest,
        mc_version: &str,
        staging_root: &Path,
        jvm_manager: &JvmManager,
        fetcher: &dyn ArtifactFetcher,
        config_store: &dyn ConfigStore,
        log_store: Arc<dyn JobLogStore>,
        server_jar_override: Option<(String, String)>,
        progress_tx: Option<ProgressSender>,
    ) -> Result<InstallResult, InstallerError> {
        let mut seq: u64 = 0;
        let progress_tx_cloned = progress_tx.clone();
        let mut log = |stage: &str, level: LogLevel, msg: &str| {
            seq += 1;
            let entry = JobLogEntry {
                job_id: job_id.to_string(),
                seq_id: seq,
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
        };

        // 1. 初始化 Staging 隔离沙箱
        log("resolving", LogLevel::INFO, "Creating staging isolation sandbox...");
        let guard = StagingGuard::create(staging_root, job_id).await?;
        let staging_dir = guard.path();

        // 2. 匹配并确保可用 JVM
        log("resolving", LogLevel::INFO, &format!("Resolving matching Java for Minecraft {}...", mc_version));
        let jvm_res = jvm_manager.resolve_or_ensure(mc_version, None, None).await?;
        let java_path = jvm_res.matched_jvm.java_path;
        log(
            "resolving",
            LogLevel::INFO,
            &format!("Matched Java runtime: {} (Path: {:?})", jvm_res.matched_jvm.display_name, java_path),
        );

        // 3. 获取官方 server.jar 元数据 (统一委托给 ArtifactFetcher)
        log("download_server_jar", LogLevel::INFO, "Resolving official server.jar metadata via ArtifactFetcher...");
        let meta = if let Some((url, sha1)) = server_jar_override {
            crate::fetcher::types::VanillaServerMeta {
                mc_version: mc_version.to_string(),
                download_url: url,
                sha1,
                size_bytes: None,
            }
        } else {
            fetcher.resolve_vanilla_server(mc_version).await?
        };

        log("download_server_jar", LogLevel::INFO, "Checking shared foundation cache for the exact Mojang server.jar...");
        let staging_server_jar = staging_dir.join("server.jar");
        let start_t = std::time::Instant::now();
        let is_cached = place_base(fetcher, &meta, &staging_server_jar).await?;
        let elapsed = start_t.elapsed().as_secs_f64();
        let size_bytes = tokio::fs::metadata(&staging_server_jar).await.map(|m| m.len()).unwrap_or(0);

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
            &format!("server.jar ready ({:.2} MB, cache_hit: {}, took {:.2}s).", size_bytes as f64 / 1024.0 / 1024.0, is_cached, elapsed),
        );

        // 5. 配置环境 (EULA 与启动参数)
        log("configure", LogLevel::INFO, "Configuring instance environment...");
        if req.options.agree_eula {
            let eula_file = staging_dir.join("eula.txt");
            tokio::fs::write(&eula_file, b"# Generated by MCS Installer\neula=true\n").await?;
            log("configure", LogLevel::INFO, "EULA agreement written (eula=true).");
        } else {
            log("configure", LogLevel::WARN, "EULA was not accepted; server will require EULA confirmation on first run.");
        }

        let default_mem = config_store
            .get("installer", "default_memory_mb")
            .await
            .ok()
            .and_then(|v| v.as_u64())
            .unwrap_or(4096) as u32;

        let max_mb = req.options.max_memory_mb.unwrap_or(default_mem);
        let jvm_args = vec![
            format!("-Xms{}M", max_mb / 2),
            format!("-Xmx{}M", max_mb),
            "-jar".to_string(),
            "server.jar".to_string(),
            "nogui".to_string(),
        ];

        let launch_spec = LaunchSpec {
            working_dir: req.target_dir.clone(),
            java_path: java_path.clone(),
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

        // 6. 彻底解除硬链接并原子提交至目标实例目录
        log("finalize_commit", LogLevel::INFO, "Unlinking cache hardlinks & committing atomically to instance directory...");
        finalize_unlink_and_commit(staging_dir, &req.target_dir, req.options.force_overwrite).await?;
        guard.commit(); // 取消沙箱自动删除

        log("succeeded", LogLevel::INFO, &format!("Instance '{}' installed successfully to {:?}.", req.instance_name, req.target_dir));

        let modpack_origin = Some(crate::instance::ModpackOriginInfo {
            provider: crate::modpack::ModpackProvider::Local,
            project_id: "vanilla".into(),
            project_name: "Minecraft Vanilla".into(),
            project_slug: Some("minecraft-vanilla".into()),
            version_id: mc_version.to_string(),
            version_name: mc_version.to_string(),
            icon_url: None,
            summary: Some("Official Minecraft Vanilla Server".into()),
            website_url: Some("https://www.minecraft.net/".into()),
            file_hashes: HashMap::new(),
            // 基础服务端(原版)的合成来源，会在安装编排层标记为 disabled。
            disabled: false,
        });

        let receipt = InstallReceipt {
            instance_id: req.instance_id.clone(),
            mc_version: mc_version.to_string(),
            loader: None,
            loader_version: None,
            server_jar_path: req.target_dir.join("server.jar"),
            installed_at: chrono_like_now(),
            modpack_origin,
        };

        Ok(InstallResult {
            instance_id: req.instance_id.clone(),
            launch_spec,
            receipt,
            warnings: vec![],
        })
    }
}

fn chrono_like_now() -> String {
    let now = std::time::SystemTime::now();
    let d = now.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("timestamp:{}", d.as_secs())
}

#[cfg(test)]
mod foundation_tests {
    use super::*;
    use crate::{config::InMemoryConfigStore, fetcher::{DiskCasArtifactCache, ReqwestModpackFetcher, types::VanillaServerMeta}};
    use sha1::{Digest, Sha1};
    use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};

    #[tokio::test]
    async fn vanilla_base_download_populates_only_foundation_then_restores_offline() {
        let data = tempfile::tempdir().unwrap();
        let fetcher = ReqwestModpackFetcher::new(Arc::new(InMemoryConfigStore::new()),
            Some(Arc::new(DiskCasArtifactCache::new(data.path().join("mod-cas")))))
            .with_foundation_data_root(data.path().into());
        let bytes = b"verified base fixture";
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/server.jar", socket.local_addr().unwrap());
        let once = tokio::spawn(async move {
            let (mut s, _) = socket.accept().await.unwrap();
            let _ = s.read(&mut [0; 1024]).await.unwrap();
            s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len()).as_bytes()).await.unwrap();
            s.write_all(bytes).await.unwrap();
        });
        let meta = VanillaServerMeta { mc_version: "fixture".into(), download_url: url,
            sha1: format!("{:x}", Sha1::digest(bytes)), size_bytes: Some(bytes.len() as u64) };
        let dest = data.path().join("server.jar");
        assert!(!place_base(&fetcher, &meta, &dest).await.unwrap());
        once.await.unwrap();
        assert!(!fetcher.is_cached("sha1", &meta.sha1).await);
        std::fs::write(&dest, b"instance-private edit").unwrap();
        let second = data.path().join("second.jar");
        assert!(place_base(&fetcher, &meta, &second).await.unwrap());
        assert_eq!(std::fs::read(second).unwrap(), bytes);
    }
}
