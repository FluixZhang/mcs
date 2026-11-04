use crate::config::traits::ConfigStore;
use crate::fetcher::traits::ModpackFetcher;
use crate::installer::staging::{finalize_unlink_and_commit, StagingGuard};
use crate::installer::traits::JobLogStore;
use crate::installer::types::*;
use crate::jvm::manager::JvmManager;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

pub struct VanillaPipeline;

impl VanillaPipeline {
    /// 从 Mojang 官方 version_manifest_v2 中查找指定版本的 server.jar URL 与 SHA1 (URL 来自 ConfigStore)
    pub async fn resolve_version_meta(
        config_store: &dyn ConfigStore,
        mc_version: &str,
    ) -> Result<(String, String), InstallerError> {
        let manifest_url = config_store
            .get("installer", "mojang_manifest_url")
            .await
            .ok()
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| {
                "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json".to_string()
            });

        let timeout_secs = config_store
            .get("installer", "api_timeout_secs")
            .await
            .ok()
            .and_then(|v| v.as_u64())
            .unwrap_or(15);

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(timeout_secs))
            .build()
            .unwrap_or_default();

        let res = client
            .get(&manifest_url)
            .send()
            .await
            .map_err(|e| InstallerError::FetcherError(crate::fetcher::FetcherError::HttpError {
                url: manifest_url.clone(),
                message: e.to_string(),
            }))?;

        let manifest: serde_json::Value = res.json().await.map_err(|e| {
            InstallerError::FetcherError(crate::fetcher::FetcherError::NetworkError(e))
        })?;

        let versions = manifest
            .get("versions")
            .and_then(|v| v.as_array())
            .ok_or_else(|| InstallerError::VersionNotFound(mc_version.to_string()))?;

        let version_entry = versions
            .iter()
            .find(|v| v.get("id").and_then(|id| id.as_str()) == Some(mc_version))
            .ok_or_else(|| InstallerError::VersionNotFound(mc_version.to_string()))?;

        let detail_url = version_entry
            .get("url")
            .and_then(|u| u.as_str())
            .ok_or_else(|| InstallerError::VersionNotFound(mc_version.to_string()))?;

        let detail_res = client
            .get(detail_url)
            .send()
            .await
            .map_err(|e| InstallerError::FetcherError(crate::fetcher::FetcherError::HttpError {
                url: detail_url.to_string(),
                message: e.to_string(),
            }))?;

        let detail_json: serde_json::Value = detail_res.json().await.map_err(|e| {
            InstallerError::FetcherError(crate::fetcher::FetcherError::NetworkError(e))
        })?;

        let server_download = detail_json
            .get("downloads")
            .and_then(|d| d.get("server"))
            .ok_or_else(|| InstallerError::VersionNotFound(format!("No server build for MC {}", mc_version)))?;

        let download_url = server_download
            .get("url")
            .and_then(|u| u.as_str())
            .ok_or_else(|| InstallerError::VersionNotFound("Missing server url".into()))?
            .to_string();

        let sha1 = server_download
            .get("sha1")
            .and_then(|s| s.as_str())
            .ok_or_else(|| InstallerError::VersionNotFound("Missing server sha1".into()))?
            .to_string();

        Ok((download_url, sha1))
    }

    /// 执行 Vanilla 原版全流程安装
    pub async fn execute(
        job_id: &str,
        req: &InstallRequest,
        mc_version: &str,
        staging_root: &Path,
        jvm_manager: &JvmManager,
        fetcher: &dyn ModpackFetcher,
        config_store: &dyn ConfigStore,
        log_store: Arc<dyn JobLogStore>,
        server_jar_override: Option<(String, String)>,
    ) -> Result<InstallResult, InstallerError> {
        let mut seq: u64 = 0;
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
            let store = log_store.clone();
            tokio::spawn(async move {
                let _ = store.append(entry).await;
            });
        };

        // 1. 初始化 Staging 沙箱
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

        // 3. 获取官方 server.jar 元数据 (通过 ConfigStore 获取 URL 配置)
        log("download_server_jar", LogLevel::INFO, "Resolving official server.jar download URL & SHA-1...");
        let (download_url, sha1) = if let Some(meta) = server_jar_override {
            meta
        } else {
            Self::resolve_version_meta(config_store, mc_version).await?
        };

        // 4. 下载并校验 server.jar (通过 Fetcher，可享 CAS 缓存)
        log("download_server_jar", LogLevel::INFO, &format!("Fetching server.jar (SHA1: {})...", sha1));
        let staging_server_jar = staging_dir.join("server.jar");
        fetcher
            .fetch_artifact(
                &download_url,
                Some(("sha1", &sha1)),
                "server.jar",
                &staging_server_jar,
            )
            .await?;
        log("download_server_jar", LogLevel::INFO, "server.jar verified and ready in sandbox.");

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

        // 6. 彻底解除硬链接并原子提交至目标实例目录
        log("finalize_commit", LogLevel::INFO, "Unlinking cache hardlinks & committing atomically to instance directory...");
        finalize_unlink_and_commit(staging_dir, &req.target_dir, req.options.force_overwrite).await?;
        guard.commit(); // 取消沙箱自动删除

        log("succeeded", LogLevel::INFO, &format!("Instance '{}' installed successfully to {:?}.", req.instance_name, req.target_dir));

        let receipt = InstallReceipt {
            instance_id: req.instance_id.clone(),
            mc_version: mc_version.to_string(),
            loader: None,
            loader_version: None,
            server_jar_path: req.target_dir.join("server.jar"),
            installed_at: chrono_like_now(),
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
