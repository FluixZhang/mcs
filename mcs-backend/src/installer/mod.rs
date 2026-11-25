pub mod service;
pub mod staging;
pub mod store;
pub mod traits;
pub mod types;
pub mod schema;
pub mod file_limits;
pub(crate) mod provenance;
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
pub mod curseforge;
pub use curseforge::*;
mod process_output;
mod fabric;
pub mod loader;
pub use loader::*;
pub mod modrinth;
pub use modrinth::*;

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
    use crate::modpack::{ModLoaderType, ModpackProvider};
    use std::collections::HashMap;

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

    #[tokio::test]
    async fn test_curseforge_standalone_server_pack_with_flattening() {
        let temp_root = tempdir().unwrap();
        let staging_root = temp_root.path().join("staging");
        let target_dir = temp_root.path().join("instances/cf_server_pack");
        let runtimes_root = temp_root.path().join("runtimes");

        // 构建离线 JVM 与依赖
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

        jvm_probe
            .register_mock_output(
                expected_java.clone(),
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

        // 生成带单层嵌套的 Server Pack Zip 压缩包
        let mock_zip_path = temp_root.path().join("server_pack_mock.zip");
        {
            let file = std::fs::File::create(&mock_zip_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();

            zip.add_directory("ATM9-Server-Pack-1.0/", options).unwrap();
            zip.start_file("ATM9-Server-Pack-1.0/server.properties", options).unwrap();
            use std::io::Write;
            zip.write_all(b"motd=CurseForge Server Pack Test\n").unwrap();
            zip.start_file("ATM9-Server-Pack-1.0/server.jar", options).unwrap();
            zip.write_all(b"mock server jar content").unwrap();
            zip.start_file("ATM9-Server-Pack-1.0/run.sh", options).unwrap();
            zip.write_all(b"#!/bin/bash\njava -jar server.jar\n").unwrap();
            zip.finish().unwrap();
        }

        // 注册 CurseForge 文件与开服包
        fetcher
            .register_curseforge_file(crate::fetcher::types::CurseForgeFileMeta {
                id: 1001,
                mod_id: 5555,
                display_name: "Mock Server Pack".into(),
                file_name: "server_pack_mock.zip".into(),
                download_url: Some(mock_zip_path.to_string_lossy().to_string()),
                is_server_pack: true,
                server_pack_file_id: None,
                sha1: None,
                size_bytes: 1024,
                game_versions: vec!["1.20.1".into()],
                published_at: String::new(),
                download_count: 0,
                release_type: 1,
            })
            .await;

        let req = InstallRequest {
            instance_id: "cf_server_pack".into(),
            instance_name: "CurseForge Server Pack Test".into(),
            target_dir: target_dir.clone(),
            target: InstallTarget::CurseForge {
                mod_id: 5555,
                file_id: Some(1001),
                file_url: None,
            },
            options: InstallOptions {
                agree_eula: true,
                max_memory_mb: Some(4096),
                force_overwrite: true,
            },
        };

        let result = CurseForgePipeline::execute(
            "cf_job_1",
            &req,
            5555,
            Some(1001),
            None,
            &staging_root,
            &jvm_mgr,
            fetcher.as_ref(),
            config_store.as_ref(),
            install_store.clone(),
            None,
        )
        .await
        .expect("Server pack installation must succeed");

        assert_eq!(result.instance_id, "cf_server_pack");
        // 验证多层嵌套扁平化 (文件被提升至根目录，而非留在 ATM9-Server-Pack-1.0/ 内部)
        assert!(target_dir.join("server.jar").exists(), "server.jar must exist in root");
        assert!(target_dir.join("server.properties").exists(), "server.properties must exist in root");
        assert!(target_dir.join("eula.txt").exists(), "eula.txt must exist");
        assert!(!target_dir.join("ATM9-Server-Pack-1.0").exists(), "Nested directory must be flattened");
    }

    #[tokio::test]
    async fn test_curseforge_manifest_branch_with_per_resource_progress_and_opt_out() {
        let temp_root = tempdir().unwrap();
        let staging_root = temp_root.path().join("staging");
        let target_dir = temp_root.path().join("instances/cf_manifest_test");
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

        jvm_probe
            .register_mock_output(
                expected_java.clone(),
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

        // 构造包含 manifest.json 与 overrides 的压缩包
        let mock_zip_path = temp_root.path().join("client_manifest.zip");
        {
            let file = std::fs::File::create(&mock_zip_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();

            use std::io::Write;
            zip.start_file("manifest.json", options).unwrap();
            let manifest_json = r#"{
                "minecraft": {
                    "version": "1.20.1",
                    "modLoaders": [{"id": "forge-47.2.0", "primary": true}]
                },
                "manifestType": "minecraftModpack",
                "manifestVersion": 1,
                "name": "Test Mini Pack",
                "version": "1.0.0",
                "author": "tester",
                "files": [
                    {"projectID": 100, "fileID": 2001, "required": true},
                    {"projectID": 101, "fileID": 2002, "required": true},
                    {"projectID": 102, "fileID": 2003, "required": false}
                ],
                "overrides": "overrides"
            }"#;
            zip.write_all(manifest_json.as_bytes()).unwrap();

            zip.add_directory("overrides/", options).unwrap();
            zip.start_file("overrides/config/test.toml", options).unwrap();
            zip.write_all(b"# Override Config\nkey = \"value\"\n").unwrap();
            zip.start_file("libraries/net/minecraftforge/forge/47.2.0/unix_args.txt", options).unwrap();
            zip.write_all(b"-cp fixture\n").unwrap();
            zip.finish().unwrap();
        }

        // 注册整合包主文件
        fetcher
            .register_curseforge_file(crate::fetcher::types::CurseForgeFileMeta {
                id: 9999,
                mod_id: 8888,
                display_name: "Test Mini Pack".into(),
                file_name: "client_manifest.zip".into(),
                download_url: Some(mock_zip_path.to_string_lossy().to_string()),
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

        // 注册 3 个依赖 Mod：
        // 2001: 正常下载
        fetcher
            .register_curseforge_file(crate::fetcher::types::CurseForgeFileMeta {
                id: 2001,
                mod_id: 100,
                display_name: "Create Mod".into(),
                file_name: "create-1.20.1.jar".into(),
                download_url: Some("https://mock.cf/create.jar".into()),
                is_server_pack: false,
                server_pack_file_id: None,
                sha1: Some("sha1_create".into()),
                size_bytes: 5000000,
                game_versions: vec!["1.20.1".into()],
                published_at: String::new(),
                download_count: 0,
                release_type: 1,
            })
            .await;

        // 2002: 正常下载
        fetcher
            .register_curseforge_file(crate::fetcher::types::CurseForgeFileMeta {
                id: 2002,
                mod_id: 101,
                display_name: "JEI Mod".into(),
                file_name: "jei-1.20.1.jar".into(),
                download_url: Some("https://mock.cf/jei.jar".into()),
                is_server_pack: false,
                server_pack_file_id: None,
                sha1: Some("sha1_jei".into()),
                size_bytes: 1000000,
                game_versions: vec!["1.20.1".into()],
                published_at: String::new(),
                download_count: 0,
                release_type: 1,
            })
            .await;

        // 2003: 作者开启版权保护 (Opt-out, download_url 为 None)
        fetcher
            .register_curseforge_file(crate::fetcher::types::CurseForgeFileMeta {
                id: 2003,
                mod_id: 102,
                display_name: "Restricted Mod".into(),
                file_name: "optout-1.20.1.jar".into(),
                download_url: None, // Opt-out!
                is_server_pack: false,
                server_pack_file_id: None,
                sha1: None,
                size_bytes: 200000,
                game_versions: vec!["1.20.1".into()],
                published_at: String::new(),
                download_count: 0,
                release_type: 1,
            })
            .await;

        // 注册官方 Vanilla server.jar (供客户端 manifest 补齐基础服务端)
        fetcher
            .register_vanilla_meta(
                "1.20.1",
                crate::fetcher::types::VanillaServerMeta {
                    mc_version: "1.20.1".into(),
                    download_url: "https://mock.mojang/server.jar".into(),
                    sha1: "sha1_vanilla_server".into(),
                    size_bytes: Some(40000000),
                },
            )
            .await;

        let req = InstallRequest {
            instance_id: "cf_manifest_test".into(),
            instance_name: "CurseForge Manifest Modpack Test".into(),
            target_dir: target_dir.clone(),
            target: InstallTarget::CurseForge {
                mod_id: 8888,
                file_id: Some(9999),
                file_url: None,
            },
            options: InstallOptions {
                agree_eula: true,
                max_memory_mb: Some(4096),
                force_overwrite: true,
            },
        };
        let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel::<InstallProgressEvent>();
        let collector_handle = tokio::spawn(async move {
            let mut evts = Vec::new();
            while let Some(evt) = progress_rx.recv().await {
                evts.push(evt);
            }
            evts
        });

        let result = CurseForgePipeline::execute(
            "cf_job_2",
            &req,
            8888,
            Some(9999),
            None,
            &staging_root,
            &jvm_mgr,
            fetcher.as_ref(),
            config_store.as_ref(),
            install_store.clone(),
            Some(progress_tx),
        )
        .await
        .expect("Manifest modpack installation must complete");

        // 1. 验证 overrides 生效
        assert!(target_dir.join("config/test.toml").exists(), "Overrides config must be applied");
        // 2. 验证 mods/ 包含正常下载的模组
        assert!(target_dir.join("mods/create-1.20.1.jar").exists());
        assert!(target_dir.join("mods/jei-1.20.1.jar").exists());
        // 3. 验证基础服务端已就绪
        assert!(target_dir.join("server.jar").exists());
        // 4. 验证 Opt-out 产生警告而没有崩溃整个安装任务
        assert!(!result.warnings.is_empty(), "Must record Opt-out warning");
        assert!(result.warnings.iter().any(|w| w.contains("Opt-out")));

        // 5. 验证独立事件流 (供终端 CLI 渲染进度条或 Web WebSocket 推送)
        let events = collector_handle.await.unwrap();
        assert!(!events.is_empty(), "Must emit fine-grained progress events for CLI/Web");
        assert!(events.iter().any(|e| e.resource_name == "create-1.20.1.jar"));
        assert!(events.iter().any(|e| e.resource_name == "jei-1.20.1.jar"));

        // 6. 验证持久化阶段日志完整记录下载结果与耗时
        let logs = install_store.get_full_logs("cf_job_2").await.unwrap();
        let download_logs: Vec<_> = logs.iter().filter(|l| l.stage_node == "download_mods").collect();
        assert!(!download_logs.is_empty(), "Stage-scoped logs for download_mods must exist");
        assert!(download_logs.iter().any(|l| l.message.contains("create-1.20.1.jar")));
        assert!(download_logs.iter().any(|l| l.message.contains("jei-1.20.1.jar")));
    }

    #[tokio::test]
    async fn test_modrinth_pipeline_end_to_end_keeps_client_files_without_metadata_analysis() {
        let temp_root = tempdir().unwrap();
        let staging_root = temp_root.path().join("staging");
        let target_dir = temp_root.path().join("instances/mr_test_inst");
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

        jvm_probe
            .register_mock_output(
                expected_java.clone(),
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

        // 构造 .mrpack 压缩文件 (含 modrinth.index.json 与 overrides)
        let mock_mrpack_path = temp_root.path().join("sample_pack.mrpack");
        {
            let file = std::fs::File::create(&mock_mrpack_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();

            use std::io::Write;
            zip.start_file("modrinth.index.json", options).unwrap();
            let index_json = r#"{
                "formatVersion": 1,
                "game": "minecraft",
                "versionId": "v1.0.0",
                "name": "Server Optimization Pack",
                "summary": "Lightweight server pack",
                "files": [
                    {
                        "path": "mods/server-mod.jar",
                        "hashes": {"sha1": "sha1_server_mod"},
                        "env": {"client": "optional", "server": "required"},
                        "downloads": ["https://mock.cdn/server-mod.jar"]
                    },
                    {
                        "path": "mods/client-only-mod.jar",
                        "hashes": {"sha1": "sha1_client_mod"},
                        "env": {"client": "required", "server": "unsupported"},
                        "downloads": ["https://mock.cdn/client-only-mod.jar"]
                    }
                ],
                "dependencies": {
                    "minecraft": "1.20.1",
                    "fabric-loader": "0.14.22"
                }
            }"#;
            zip.write_all(index_json.as_bytes()).unwrap();

            zip.add_directory("overrides/", options).unwrap();
            zip.start_file("overrides/config/server.properties", options).unwrap();
            zip.write_all(b"motd=Modrinth Server Pack Test\n").unwrap();
            zip.finish().unwrap();
        }

        // 注册 Modrinth 项目与版本详情
        let mr_detail = crate::modpack::ModpackDetail {
            summary: crate::modpack::ModpackSummary {
                id: "modrinth:server-opt".into(),
                provider: crate::modpack::ModpackProvider::Modrinth,
                raw_id: "proj_mr_1".into(),
                slug: "server-opt".into(),
                name: "Server Optimization Pack".into(),
                summary: "Lightweight server pack".into(),
                icon_url: Some("https://cdn.modrinth/icon.png".into()),
                banner_url: None,
                authors: vec![],
                download_count: 50000,
                follows_count: None,
                categories: vec!["fabric".into()],
                game_versions: vec!["1.20.1".into()],
                loaders: vec![ModLoaderType::Fabric],
                updated_at: "".into(),
            },
            description_markdown: "".into(),
            website_url: None,
            wiki_url: None,
            issues_url: None,
            source_url: None,
            client_side: "optional".into(),
            server_side: "required".into(),
            versions: vec![
                crate::modpack::ModpackVersionSummary {
                    version_id: "v1.0.0".into(),
                    version_name: "1.0.0 Release".into(),
                    version_number: "1.0.0".into(),
                    channel: crate::modpack::ReleaseChannel::Release,
                    game_versions: vec!["1.20.1".into()],
                    loaders: vec![ModLoaderType::Fabric],
                    published_at: "".into(),
                    download_count: 0,
                    primary_file: crate::modpack::ModpackFile {
                        file_id: "v1.0.0".into(),
                        filename: "Server-Opt-1.0.0.mrpack".into(),
                        size_bytes: 4096,
                        download_url: Some(mock_mrpack_path.to_string_lossy().to_string()),
                        is_download_restricted: false,
                        hashes: HashMap::new(),
                        server_pack_kind: crate::modpack::ServerPackKind::ClientManifestOnly {
                            mod_count: 2,
                            has_loader_installer: false,
                        },
                    },
                    resources: Vec::new(),
                }
            ],
        };
        fetcher.register_detail("server-opt", mr_detail).await;

        // 注册原版 server.jar
        fetcher
            .register_vanilla_meta(
                "1.20.1",
                crate::fetcher::types::VanillaServerMeta {
                    mc_version: "1.20.1".into(),
                    download_url: "https://mock.mojang/server.jar".into(),
                    sha1: "sha1_vanilla_server".into(),
                    size_bytes: Some(40000000),
                },
            )
            .await;

        let req = InstallRequest {
            instance_id: "mr_test_inst".into(),
            instance_name: "Modrinth Server Opt Test".into(),
            target_dir: target_dir.clone(),
            target: InstallTarget::Modrinth {
                project_id_or_slug: "server-opt".into(),
                version_id: Some("v1.0.0".into()),
                file_url: None,
            },
            options: InstallOptions {
                agree_eula: true,
                max_memory_mb: Some(4096),
                force_overwrite: true,
            },
        };

        let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel::<InstallProgressEvent>();
        let collector = tokio::spawn(async move {
            let mut evts = Vec::new();
            while let Some(evt) = progress_rx.recv().await {
                evts.push(evt);
            }
            evts
        });

        let result = crate::installer::modrinth::ModrinthPipeline::execute(
            "mr_job_1",
            &req,
            "server-opt",
            Some("v1.0.0"),
            None,
            &staging_root,
            &jvm_mgr,
            fetcher.as_ref(),
            config_store.as_ref(),
            install_store.clone(),
            Some(progress_tx),
        )
        .await
        .expect("Modrinth pipeline must succeed");

        // 1. 验证基本实例信息与收据
        assert_eq!(result.instance_id, "mr_test_inst");
        assert_eq!(result.receipt.mc_version, "1.20.1");
        assert_eq!(result.receipt.loader, Some(ModLoaderType::Fabric));

        // 2. 验证 overrides 目录覆盖成果
        assert!(target_dir.join("config/server.properties").exists(), "Overrides config must be applied");
        assert!(target_dir.join("eula.txt").exists(), "eula.txt must exist");

        // Installation keeps declared client files; only explicit post-install
        // diagnostics may decide whether the user should disable them.
        assert!(target_dir.join("mods/server-mod.jar").exists(), "Server mod must be downloaded");
        assert!(target_dir.join("mods/client-only-mod.jar").exists(), "Client mod must be kept until explicit diagnosis/action");
        assert!(!target_dir.join("mods/client-only-mod.jar.client-only-disabled").exists());
        assert!(!target_dir.join(".mcs/mod-metadata").exists());
        assert!(!target_dir.join(".mcs/mod-diagnostics").exists());

        // 4. 验证 ModpackOriginInfo 溯源信息
        let origin = result.receipt.modpack_origin.expect("Must have modpack origin info");
        assert_eq!(origin.provider, ModpackProvider::Modrinth);
        assert_eq!(origin.project_name, "Server Optimization Pack");
        assert_eq!(origin.version_id, "v1.0.0");
        assert!(origin.icon_url.is_none(), "unavailable artwork must not fall back to an external rendering URL");

        // 5. 验证事件流采集
        let events = collector.await.unwrap();
        assert!(events.iter().any(|e| e.resource_name.contains("server-mod.jar")), "Must emit event for server-mod.jar");
        assert!(events.iter().any(|e| e.resource_name.contains("client-only-mod.jar")), "Every declared file must have download progress");
    }
}
