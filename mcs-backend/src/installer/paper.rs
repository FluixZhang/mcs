use crate::config::traits::ConfigStore;
use crate::fetcher::traits::ModpackFetcher;
use crate::installer::staging::{finalize_unlink_and_commit, StagingGuard};
use crate::installer::traits::JobLogStore;
use crate::installer::types::*;
use crate::jvm::manager::JvmManager;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

pub struct PaperPipeline;

#[derive(Debug, Clone)]
pub struct PaperBuildMeta {
    pub build_id: u32,
    pub filename: String,
    pub download_url: String,
    pub sha256: String,
    pub size_bytes: u64,
}

impl PaperPipeline {
    /// 从 PaperMC 官方 API v3 中查找指定 MC 版本的 builds (端点 URL 来自 ConfigStore)
    pub async fn resolve_build_meta(
        config_store: &dyn ConfigStore,
        mc_version: &str,
        requested_build: Option<u32>,
    ) -> Result<PaperBuildMeta, InstallerError> {
        let base_url = config_store
            .get("installer", "papermc_api_base_url")
            .await
            .ok()
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| "https://fill.papermc.io/v3".to_string());

        let timeout_secs = config_store
            .get("installer", "api_timeout_secs")
            .await
            .ok()
            .and_then(|v| v.as_u64())
            .unwrap_or(15);

        let api_url = format!("{}/projects/paper/versions/{}/builds", base_url.trim_end_matches('/'), mc_version);
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(timeout_secs))
            .build()
            .unwrap_or_default();

        let res = client
            .get(&api_url)
            .send()
            .await
            .map_err(|e| InstallerError::FetcherError(crate::fetcher::FetcherError::HttpError {
                url: api_url.clone(),
                message: e.to_string(),
            }))?;

        if res.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(InstallerError::VersionNotFound(format!(
                "PaperMC does not support Minecraft version '{}'",
                mc_version
            )));
        }

        if !res.status().is_success() {
            let status = res.status().as_u16();
            let body = res.text().await.unwrap_or_default();
            return Err(InstallerError::FetcherError(crate::fetcher::FetcherError::HttpStatusError {
                url: api_url,
                status,
                body,
            }));
        }

        let builds_json: serde_json::Value = res.json().await.map_err(|e| {
            InstallerError::FetcherError(crate::fetcher::FetcherError::NetworkError(e))
        })?;

        let builds_arr = builds_json.as_array().ok_or_else(|| {
            InstallerError::VersionNotFound(format!("Invalid builds payload for Paper {}", mc_version))
        })?;

        if builds_arr.is_empty() {
            return Err(InstallerError::VersionNotFound(format!(
                "No builds found for Paper {}",
                mc_version
            )));
        }

        // 挑选目标构建
        let target_build_json = if let Some(b_id) = requested_build {
            builds_arr
                .iter()
                .find(|item| item.get("id").and_then(|v| v.as_u64()) == Some(b_id as u64))
                .ok_or_else(|| {
                    InstallerError::VersionNotFound(format!(
                        "Paper {} build {} not found",
                        mc_version, b_id
                    ))
                })?
        } else {
            // 默认选择最新构建（列表最后一个）
            builds_arr.last().unwrap()
        };

        let build_id = target_build_json
            .get("id")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;

        let downloads = target_build_json
            .get("downloads")
            .and_then(|d| d.as_object())
            .ok_or_else(|| {
                InstallerError::VersionNotFound(format!(
                    "Missing downloads section in Paper {} build {}",
                    mc_version, build_id
                ))
            })?;

        // 优先寻找 "server:default"，若无则寻找任意含 "url" 的 server 条目
        let server_download = downloads
            .get("server:default")
            .or_else(|| downloads.values().find(|v| v.get("url").is_some()))
            .ok_or_else(|| {
                InstallerError::VersionNotFound(format!(
                    "No valid server download object in Paper {} build {}",
                    mc_version, build_id
                ))
            })?;

        let filename = server_download
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("paper.jar")
            .to_string();

        let download_url = server_download
            .get("url")
            .and_then(|u| u.as_str())
            .ok_or_else(|| {
                InstallerError::VersionNotFound(format!(
                    "Missing download url in Paper {} build {}",
                    mc_version, build_id
                ))
            })?
            .to_string();

        let sha256 = server_download
            .get("checksums")
            .and_then(|c| c.get("sha256"))
            .and_then(|s| s.as_str())
            .ok_or_else(|| {
                InstallerError::VersionNotFound(format!(
                    "Missing sha256 checksum in Paper {} build {}",
                    mc_version, build_id
                ))
            })?
            .to_string();

        let size_bytes = server_download.get("size").and_then(|s| s.as_u64()).unwrap_or(0);

        Ok(PaperBuildMeta {
            build_id,
            filename,
            download_url,
            sha256,
            size_bytes,
        })
    }

    /// 执行 Paper 服务端全流程安装
    pub async fn execute(
        job_id: &str,
        req: &InstallRequest,
        mc_version: &str,
        requested_build: Option<u32>,
        staging_root: &Path,
        jvm_manager: &JvmManager,
        fetcher: &dyn ModpackFetcher,
        config_store: &dyn ConfigStore,
        log_store: Arc<dyn JobLogStore>,
        build_override: Option<PaperBuildMeta>,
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

        // 1. 初始化 Staging 隔离沙箱
        log("resolving", LogLevel::INFO, "Creating staging isolation sandbox for Paper installation...");
        let guard = StagingGuard::create(staging_root, job_id).await?;
        let staging_dir = guard.path();

        // 2. 匹配并确保可用 JVM
        log("resolving", LogLevel::INFO, &format!("Resolving matching Java for Paper MC {}...", mc_version));
        let jvm_res = jvm_manager.resolve_or_ensure(mc_version, None, None).await?;
        let java_path = jvm_res.matched_jvm.java_path;
        log(
            "resolving",
            LogLevel::INFO,
            &format!("Matched Java runtime: {} (Path: {:?})", jvm_res.matched_jvm.display_name, java_path),
        );

        // 3. 解析 Paper 构建包元数据 (通过 ConfigStore 获取 URL)
        log("resolving", LogLevel::INFO, &format!("Resolving PaperMC build metadata (Requested build: {:?})...", requested_build));
        let meta = if let Some(m) = build_override {
            m
        } else {
            Self::resolve_build_meta(config_store, mc_version, requested_build).await?
        };

        log(
            "resolving",
            LogLevel::INFO,
            &format!("Selected Paper build #{} (File: {}, SHA256: {})", meta.build_id, meta.filename, meta.sha256),
        );

        // 4. 下载并校验 paper.jar (走 CAS 缓存与 SHA-256 校验)
        log("download_server_jar", LogLevel::INFO, &format!("Fetching Paper JAR from {}...", meta.download_url));
        let staging_paper_jar = staging_dir.join("paper.jar");
        fetcher
            .fetch_artifact(
                &meta.download_url,
                Some(("sha256", &meta.sha256)),
                &meta.filename,
                &staging_paper_jar,
            )
            .await?;
        log("download_server_jar", LogLevel::INFO, "Paper JAR verified and ready in sandbox.");

        // 5. 配置环境 (EULA 与启动参数)
        log("configure", LogLevel::INFO, "Configuring instance environment and EULA agreement...");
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
            "paper.jar".to_string(),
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
        guard.commit(); // 取消沙箱自动清理

        log("succeeded", LogLevel::INFO, &format!("Paper instance '{}' (build #{}) installed successfully.", req.instance_name, meta.build_id));

        let receipt = InstallReceipt {
            instance_id: req.instance_id.clone(),
            mc_version: mc_version.to_string(),
            loader: None,
            loader_version: Some(format!("paper-build-{}", meta.build_id)),
            server_jar_path: req.target_dir.join("paper.jar"),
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
