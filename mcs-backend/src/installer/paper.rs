use crate::config::traits::ConfigStore;
use crate::fetcher::traits::ArtifactFetcher;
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
    /// 执行 Paper 服务端全流程安装 (全部网络与元数据拉取委托给 ArtifactFetcher)
    pub async fn execute(
        job_id: &str,
        req: &InstallRequest,
        mc_version: &str,
        requested_build: Option<u32>,
        staging_root: &Path,
        jvm_manager: &JvmManager,
        fetcher: &dyn ArtifactFetcher,
        config_store: &dyn ConfigStore,
        log_store: Arc<dyn JobLogStore>,
        build_override: Option<PaperBuildMeta>,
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

        // 3. 解析 Paper 构建包元数据 (统一委托给 ArtifactFetcher)
        log("resolving", LogLevel::INFO, &format!("Resolving PaperMC build metadata via ArtifactFetcher (Requested build: {:?})...", requested_build));
        let meta = if let Some(m) = build_override {
            crate::fetcher::types::PaperServerMeta {
                mc_version: mc_version.to_string(),
                build_id: m.build_id,
                filename: m.filename,
                download_url: m.download_url,
                sha256: m.sha256,
                size_bytes: m.size_bytes,
            }
        } else {
            fetcher.resolve_paper_build(mc_version, requested_build).await?
        };

        log(
            "resolving",
            LogLevel::INFO,
            &format!("Selected Paper build #{} (File: {}, SHA256: {})", meta.build_id, meta.filename, meta.sha256),
        );

        // 4. 下载并校验 paper.jar (走 CAS 缓存与 SHA-256 校验)
        let is_cached = fetcher.is_cached("sha256", &meta.sha256).await;
        if is_cached {
            log("download_server_jar", LogLevel::INFO, &format!("{} cached in CAS pool (zero-network instant delivery).", meta.filename));
        } else {
            log("download_server_jar", LogLevel::INFO, &format!("Fetching Paper JAR from PaperMC CDN (Build #{}, SHA256: {})...", meta.build_id, meta.sha256));
        }

        let staging_paper_jar = staging_dir.join("paper.jar");
        let start_t = std::time::Instant::now();
        fetcher
            .fetch_artifact(
                &meta.download_url,
                Some(("sha256", &meta.sha256)),
                &meta.filename,
                &staging_paper_jar,
            )
            .await?;
        let elapsed = start_t.elapsed().as_secs_f64();
        let size_bytes = tokio::fs::metadata(&staging_paper_jar).await.map(|m| m.len()).unwrap_or(0);

        if let Some(ref tx) = progress_tx {
            let _ = tx.send(InstallProgressEvent {
                stage: "download_server_jar".into(),
                resource_name: meta.filename.clone(),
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
            &format!("Paper JAR ready ({:.2} MB, cache_hit: {}, took {:.2}s).", size_bytes as f64 / 1024.0 / 1024.0, is_cached, elapsed),
        );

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

        let modpack_origin = Some(crate::instance::ModpackOriginInfo {
            provider: crate::modpack::ModpackProvider::Local,
            project_id: "paper".into(),
            project_name: "PaperMC".into(),
            project_slug: Some("papermc".into()),
            version_id: format!("{}", meta.build_id),
            version_name: format!("PaperMC {} (Build #{})", mc_version, meta.build_id),
            icon_url: Some("https://papermc.io/favicon.ico".into()),
            summary: Some("High performance Minecraft server software".into()),
            website_url: Some("https://papermc.io/".into()),
            file_hashes: HashMap::new(),
            disabled: false,
        });

        let receipt = InstallReceipt {
            instance_id: req.instance_id.clone(),
            mc_version: mc_version.to_string(),
            loader: None,
            loader_version: Some(format!("paper-build-{}", meta.build_id)),
            server_jar_path: req.target_dir.join("paper.jar"),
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
