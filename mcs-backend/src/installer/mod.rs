pub mod service;
pub mod staging;
pub mod store;
pub mod traits;
pub mod types;
pub mod schema;
pub mod paper;
pub mod vanilla;

pub use service::*;
pub use staging::*;
pub use store::*;
pub use traits::*;
pub use types::*;
pub use schema::*;
pub use paper::*;
pub use vanilla::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::traits::{ConfigStore, ConfigurableComponent};
    use crate::fetcher::mock::MockModpackFetcher;
    use crate::jvm::downloader::MockJvmDownloader;
    use crate::jvm::manager::JvmManager;
    use crate::jvm::probe::MockProbe;
    use crate::jvm::rule_engine::DefaultJvmRuleEngine;
    use crate::jvm::store::InMemoryJvmStore;
    use crate::jvm::traits::JvmStore;
    use crate::jvm::types::{JvmRemoteAsset, JvmVendor};
    use std::sync::Arc;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_vanilla_installer_end_to_end_flow() {
        let temp_root = tempdir().unwrap();
        let staging_root = temp_root.path().join("staging");
        let target_dir = temp_root.path().join("instances/vanilla_s1");
        let runtimes_root = temp_root.path().join("runtimes");

        // 1. 初始化依赖组件 (全部纯内存 / 离线 Mock)
        let jvm_store = Arc::new(InMemoryJvmStore::new());
        let jvm_probe = Arc::new(MockProbe::new());
        let jvm_rule = Arc::new(DefaultJvmRuleEngine::new());
        let jvm_release = Arc::new(crate::jvm::downloader::MockReleaseProvider::new());
        let jvm_downloader = Arc::new(MockJvmDownloader::new());

        let arch = std::env::consts::ARCH;
        jvm_release
            .register_asset(JvmRemoteAsset {
                vendor: JvmVendor::EclipseAdoptium,
                major_version: 17,
                full_version: "17.0.10+7".into(),
                os: "linux".into(),
                architecture: arch.to_string(),
                download_url: "https://mock.adoptium/17.tar.gz".into(),
                checksum_sha256: "mock_sha".into(),
                file_size: 100,
            })
            .await;

        let expected_java = runtimes_root
            .join(format!("temurin-17-{}", arch))
            .join("bin")
            .join(if cfg!(windows) { "java.bat" } else { "java" });

        jvm_probe
            .register_mock_output(
                expected_java,
                r#"openjdk version "17.0.10" 2024-01-16
OpenJDK Runtime Environment Temurin-17.0.10+7 (build 17.0.10+7)
OpenJDK 64-Bit Server VM Temurin-17.0.10+7 (build 17.0.10+7, mixed mode)"#
                    .to_string(),
            )
            .await;

        let jvm_mgr = Arc::new(JvmManager::new(
            jvm_store,
            jvm_probe,
            jvm_rule,
            jvm_release,
            jvm_downloader,
            runtimes_root,
        ));

        let install_store = Arc::new(InMemoryInstallStore::new());
        let fetcher = Arc::new(MockModpackFetcher::new());

        let config_store = Arc::new(crate::config::InMemoryConfigStore::new());
        let installer_def = InstallerConfigDef;
        config_store
            .register_schema(installer_def.namespace(), installer_def.config_schema())
            .await
            .unwrap();

        let service = InstallService::new(
            install_store.clone(),
            install_store.clone(),
            config_store,
            jvm_mgr,
            fetcher.clone(),
            staging_root,
        );

        let req = InstallRequest {
            instance_id: "vanilla_s1".into(),
            instance_name: "Vanilla 1.20.4 Test Server".into(),
            target_dir: target_dir.clone(),
            target: InstallTarget::Vanilla {
                mc_version: "1.20.4".into(),
            },
            options: InstallOptions {
                agree_eula: true,
                max_memory_mb: Some(2048),
                force_overwrite: true,
            },
        };

        // 2. 模拟向 Fetcher 注入 Vanilla 元数据 (离线测试)
        fetcher
            .register_vanilla_meta(
                "1.20.4",
                crate::fetcher::types::VanillaServerMeta {
                    mc_version: "1.20.4".into(),
                    download_url: "https://mock.mojang/server.jar".into(),
                    sha1: "7849fc32ce8499aabbccddeeff00112233445566".into(),
                    size_bytes: Some(100),
                },
            )
            .await;

        // 3. 执行安装
        let result = service
            .install(req.clone(), None)
            .await
            .expect("Installation must succeed");

        assert_eq!(result.instance_id, "vanilla_s1");
        assert!(result.launch_spec.java_path.exists());
        assert!(result.launch_spec.jvm_args.contains(&"-Xmx2048M".to_string()));
        assert!(result.launch_spec.jvm_args.contains(&"server.jar".to_string()));

        // 4. 验证实例目标目录的物理成果
        assert!(target_dir.join("server.jar").exists());
        let eula_content = tokio::fs::read_to_string(target_dir.join("eula.txt"))
            .await
            .unwrap();
        assert!(eula_content.contains("eula=true"));

        // 5. 验证单任务独占性：当存在活跃任务时再次提交安装应立即返回 ConflictBusy
        let active_job = InstallJobRecord {
            job_id: "busy_job_1".into(),
            instance_id: "other".into(),
            instance_name: "other".into(),
            overall_status: JobStatus::Running,
            current_node: "resolving".into(),
            active_blocker: None,
            progress_percent: 10.0,
            transition_history: vec![],
            staging_dir: "".into(),
            created_at: "now".into(),
            updated_at: "now".into(),
            error_summary: None,
        };
        install_store.save_job(&active_job).await.unwrap();

        let err = service
            .install(req, None)
            .await
            .expect_err("Must reject while active");
        match err {
            InstallerError::ConflictBusy(id) => assert_eq!(id, "busy_job_1"),
            other => panic!("Expected ConflictBusy, got {:?}", other),
        }

        // 清理伪造的活跃任务
        install_store.delete_job("busy_job_1").await.unwrap_err(); // active job 不能删
        let mut cancelled_job = active_job;
        cancelled_job.overall_status = JobStatus::Cancelled;
        install_store.save_job(&cancelled_job).await.unwrap();
        assert!(install_store.delete_job("busy_job_1").await.unwrap());

        // 6. 验证任务删除以释放磁盘空间
        let jobs = service.list_jobs().await.unwrap();
        assert_eq!(jobs.len(), 1);
        let job_id = &jobs[0].job_id;

        let deleted = service.delete_job(job_id).await.unwrap();
        assert!(deleted);
        assert!(service.list_jobs().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_paper_installer_end_to_end_with_scoped_logs_check() {
        let temp_root = tempdir().unwrap();
        let staging_root = temp_root.path().join("staging");
        let target_dir = temp_root.path().join("instances/paper_s1");
        let runtimes_root = temp_root.path().join("runtimes");

        let jvm_store = Arc::new(InMemoryJvmStore::new());
        let jvm_probe = Arc::new(MockProbe::new());
        let jvm_rule = Arc::new(DefaultJvmRuleEngine::new());
        let jvm_release = Arc::new(crate::jvm::downloader::MockReleaseProvider::new());
        let jvm_downloader = Arc::new(MockJvmDownloader::new());

        let arch = std::env::consts::ARCH;
        let expected_java = runtimes_root
            .join(format!("temurin-17-{}", arch))
            .join("bin")
            .join(if cfg!(windows) { "java.bat" } else { "java" });

        tokio::fs::create_dir_all(expected_java.parent().unwrap()).await.unwrap();
        tokio::fs::write(&expected_java, b"mock").await.unwrap();

        use crate::jvm::types::{JvmRuntime, JvmSource};
        let jvm_17 = JvmRuntime {
            id: "system:java-17".into(),
            display_name: "Java 17".into(),
            source: JvmSource::System,
            java_path: expected_java.clone(),
            home_path: runtimes_root.clone(),
            major_version: 17,
            full_version: "17.0.10".into(),
            vendor: JvmVendor::EclipseAdoptium,
            architecture: arch.to_string(),
            is_jdk: true,
            detected_at: "now".into(),
        };
        jvm_store.save(&jvm_17).await.unwrap();
        let jvm_mgr = Arc::new(JvmManager::new(
            jvm_store,
            jvm_probe,
            jvm_rule,
            jvm_release,
            jvm_downloader,
            runtimes_root,
        ));

        let install_store = Arc::new(InMemoryInstallStore::new());
        let fetcher = Arc::new(MockModpackFetcher::new());
        let config_store = Arc::new(crate::config::InMemoryConfigStore::new());
        let installer_def = InstallerConfigDef;
        config_store
            .register_schema(installer_def.namespace(), installer_def.config_schema())
            .await
            .unwrap();
        let req = InstallRequest {
            instance_id: "paper_s1".into(),
            instance_name: "Paper 1.20.4 Test Server".into(),
            target_dir: target_dir.clone(),
            target: InstallTarget::Paper {
                mc_version: "1.20.4".into(),
                build: Some(319),
            },
            options: InstallOptions {
                agree_eula: true,
                max_memory_mb: Some(4096),
                force_overwrite: true,
            },
        };

        // 注入离线 Paper 构建元数据至 Fetcher
        fetcher
            .register_paper_meta(
                "1.20.4",
                crate::fetcher::types::PaperServerMeta {
                    mc_version: "1.20.4".into(),
                    build_id: 319,
                    filename: "paper-1.20.4-319.jar".into(),
                    download_url: "https://mock.papermc/paper-1.20.4-319.jar".into(),
                    sha256: "33c81def1de8d8b976a3707567074e0922e4381c7766486606aae6da9cf32eeb".into(),
                    size_bytes: 42289091,
                },
            )
            .await;

        let result = PaperPipeline::execute(
            "paper_job_1",
            &req,
            "1.20.4",
            Some(319),
            &staging_root,
            &jvm_mgr,
            fetcher.as_ref(),
            config_store.as_ref(),
            install_store.clone(),
            None,
        )
        .await
        .expect("Paper installation must succeed");

        assert_eq!(result.instance_id, "paper_s1");
        assert!(target_dir.join("paper.jar").exists());
        assert_eq!(result.receipt.loader_version, Some("paper-build-319".into()));

        // --- 细粒度日志检查 ---
        tokio::time::sleep(std::time::Duration::from_millis(50)).await; // 等待异步日志落盘
        let full_logs = install_store.get_full_logs("paper_job_1").await.unwrap();
        assert!(full_logs.len() >= 6, "Expected at least 6 log entries");

        // 1. 验证日志 seq_id 严格单调递增
        for i in 0..full_logs.len() - 1 {
            assert!(full_logs[i].seq_id < full_logs[i + 1].seq_id);
        }

        // 2. 验证分阶段日志过滤能力
        let dl_logs = install_store
            .get_stage_logs("paper_job_1", "download_server_jar")
            .await
            .unwrap();
        assert!(!dl_logs.is_empty());
        assert!(dl_logs.iter().any(|l| l.message.contains("Fetching Paper JAR")));

        let cfg_logs = install_store
            .get_stage_logs("paper_job_1", "configure")
            .await
            .unwrap();
        assert!(!cfg_logs.is_empty());
        assert!(cfg_logs.iter().any(|l| l.message.contains("EULA agreement written")));
    }

    #[tokio::test]
    async fn test_paper_installer_error_scenarios() {
        let temp_root = tempdir().unwrap();
        let staging_root = temp_root.path().join("staging");
        let target_dir = temp_root.path().join("instances/paper_err");
        let runtimes_root = temp_root.path().join("runtimes");

        let jvm_store = Arc::new(InMemoryJvmStore::new());
        let arch = std::env::consts::ARCH;
        let expected_java = runtimes_root.join(format!("temurin-17-{}", arch)).join("bin/java");
        tokio::fs::create_dir_all(expected_java.parent().unwrap()).await.unwrap();
        tokio::fs::write(&expected_java, b"mock").await.unwrap();

        use crate::jvm::types::{JvmRuntime, JvmSource};
        let jvm_17 = JvmRuntime {
            id: "system:java-17".into(),
            display_name: "Java 17".into(),
            source: JvmSource::System,
            java_path: expected_java,
            home_path: runtimes_root.clone(),
            major_version: 17,
            full_version: "17.0.10".into(),
            vendor: JvmVendor::EclipseAdoptium,
            architecture: arch.to_string(),
            is_jdk: true,
            detected_at: "now".into(),
        };
        jvm_store.save(&jvm_17).await.unwrap();

        let jvm_mgr = Arc::new(JvmManager::new(
            jvm_store,
            Arc::new(MockProbe::new()),
            Arc::new(DefaultJvmRuleEngine::new()),
            Arc::new(crate::jvm::downloader::MockReleaseProvider::new()),
            Arc::new(MockJvmDownloader::new()),
            runtimes_root,
        ));

        let install_store = Arc::new(InMemoryInstallStore::new());
        let fetcher = Arc::new(MockModpackFetcher::new());
        let config_store = Arc::new(crate::config::InMemoryConfigStore::new());
        let installer_def = InstallerConfigDef;
        config_store
            .register_schema(installer_def.namespace(), installer_def.config_schema())
            .await
            .unwrap();
        let req = InstallRequest {
            instance_id: "paper_err".into(),
            instance_name: "Paper Error Test".into(),
            target_dir: target_dir.clone(),
            target: InstallTarget::Paper {
                mc_version: "1.20.4".into(),
                build: Some(999),
            },
            options: InstallOptions {
                agree_eula: true,
                max_memory_mb: Some(2048),
                force_overwrite: true,
            },
        };

        // 场景 1: 模拟 SHA-256 校验和不匹配 (损坏文件熔断)
        fetcher.set_simulate_checksum_mismatch(true).await;

        fetcher
            .register_paper_meta(
                "1.20.4",
                crate::fetcher::types::PaperServerMeta {
                    mc_version: "1.20.4".into(),
                    build_id: 999,
                    filename: "paper-corrupt.jar".into(),
                    download_url: "https://mock.papermc/corrupt.jar".into(),
                    sha256: "expected_good_hash_value".into(),
                    size_bytes: 1000,
                },
            )
            .await;

        let err = PaperPipeline::execute(
            "paper_err_job",
            &req,
            "1.20.4",
            Some(999),
            &staging_root,
            &jvm_mgr,
            fetcher.as_ref(),
            config_store.as_ref(),
            install_store.clone(),
            None,
        )
        .await
        .expect_err("Must fail on checksum mismatch");

        // 验证错误类型
        match err {
            InstallerError::FetcherError(crate::fetcher::FetcherError::ChecksumMismatch { .. }) => {
                // 预期熔断
            }
            other => panic!("Expected ChecksumMismatch, got {:?}", other),
        }

        // 验证目标实例目录没有被破坏/创建
        assert!(!target_dir.join("paper.jar").exists());
        // 验证 Staging 临时沙箱已被 StagingGuard 自动清理
        assert!(!staging_root.join("staging_paper_err_job").exists());
    }
}
