pub mod service;
pub mod staging;
pub mod store;
pub mod traits;
pub mod types;
pub mod vanilla;

pub use service::*;
pub use staging::*;
pub use store::*;
pub use traits::*;
pub use types::*;
pub use vanilla::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetcher::mock::MockModpackFetcher;
    use crate::jvm::downloader::MockJvmDownloader;
    use crate::jvm::manager::JvmManager;
    use crate::jvm::probe::MockProbe;
    use crate::jvm::rule_engine::DefaultJvmRuleEngine;
    use crate::jvm::store::InMemoryJvmStore;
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

        let service = InstallService::new(
            install_store.clone(),
            install_store.clone(),
            jvm_mgr,
            fetcher,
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

        // 2. 模拟注入 server.jar 的 URL 与 SHA-1 (离线测试)
        let override_meta = Some((
            "https://mock.mojang/server.jar".to_string(),
            "7849fc32ce8499aabbccddeeff00112233445566".to_string(),
        ));

        // 3. 执行安装
        let result = service
            .install(req.clone(), override_meta)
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
}
