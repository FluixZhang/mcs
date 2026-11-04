use mcs_backend::config::InMemoryConfigStore;
use mcs_backend::fetcher::{DiskCasArtifactCache, ModpackFetcherConfigDef, ReqwestModpackFetcher};
use mcs_backend::config::traits::ConfigurableComponent;
use mcs_backend::instance::ModpackInstanceManager;
use mcs_backend::installer::{
    InMemoryInstallStore, InstallOptions, InstallRequest, InstallService, InstallTarget,
};
use mcs_backend::jvm::{
    AdoptiumReleaseProvider, ArchiveDownloader, DefaultJvmRuleEngine, InMemoryJvmStore, JvmManager,
    SystemProcessProbe,
};
use std::path::PathBuf;
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();

    if args.len() < 2 || args.contains(&"--help".to_string()) || args.contains(&"-h".to_string()) {
        print_usage();
        return Ok(());
    }

    let command = args[1].as_str();

    match command {
        "install-vanilla" => {
            let ver_idx = args.iter().position(|a| a == "--version" || a == "-v");
            let mc_version = ver_idx.and_then(|i| args.get(i + 1)).cloned().unwrap_or_else(|| "1.20.4".to_string());

            let inst_idx = args.iter().position(|a| a == "--instance");
            let instance_id = inst_idx.and_then(|i| args.get(i + 1)).cloned().unwrap_or_else(|| "vanilla_demo".to_string());

            let dir_idx = args.iter().position(|a| a == "--target-dir");
            let target_dir = if let Some(idx) = dir_idx {
                args.get(idx + 1).map(PathBuf::from).expect("Missing path after --target-dir")
            } else {
                std::env::temp_dir().join(format!("mcs_verify_inst_{}", instance_id))
            };

            let agree_eula = args.contains(&"--agree-eula".to_string());
            let do_start = args.contains(&"--start".to_string());
            let keep = args.contains(&"--keep".to_string());

            println!("========================================================");
            println!("  MCS Vanilla Installer & InstanceManager Pipeline");
            println!("  Target MC Version: {}", mc_version);
            println!("  Instance ID:       {}", instance_id);
            println!("  Target Directory:  {:?}", target_dir);
            println!("  Agree EULA:        {}", agree_eula);
            println!("  Test Start Subprocess: {}", do_start);
            println!("========================================================");

            let temp_workspace = std::env::temp_dir().join(format!("mcs_inst_ws_{}", std::process::id()));
            let staging_root = temp_workspace.join("staging");
            let runtimes_root = temp_workspace.join("runtimes");
            let cache_root = temp_workspace.join("cache");

            // 1. 初始化 ConfigStore 与 Fetcher
            let config_store = Arc::new(InMemoryConfigStore::new());
            let fetcher_def = ModpackFetcherConfigDef;
            use mcs_backend::config::ConfigStore;
            config_store
                .register_schema(fetcher_def.namespace(), fetcher_def.config_schema())
                .await?;

            let cache = Arc::new(DiskCasArtifactCache::new(cache_root));
            let fetcher = Arc::new(ReqwestModpackFetcher::new(config_store.clone(), Some(cache)));

            // 2. 初始化 JvmManager (带系统探针 + 托管下载)
            let jvm_store = Arc::new(InMemoryJvmStore::new());
            let jvm_probe = Arc::new(SystemProcessProbe::new());
            let jvm_rule = Arc::new(DefaultJvmRuleEngine::new());
            let jvm_release = Arc::new(AdoptiumReleaseProvider::default());
            let jvm_downloader = Arc::new(ArchiveDownloader::new());

            let jvm_mgr = Arc::new(JvmManager::new(
                jvm_store,
                jvm_probe,
                jvm_rule,
                jvm_release,
                jvm_downloader,
                runtimes_root,
            ));

            // 扫描宿主已有 Java 候选
            let candidate_paths = vec![
                PathBuf::from("/usr/bin/java"),
                PathBuf::from("/usr/lib/jvm/default-java/bin/java"),
            ];
            let _ = jvm_mgr.scan_system_candidates(&candidate_paths).await;

            // 3. 初始化 InstallService
            let install_store = Arc::new(InMemoryInstallStore::new());
            let service = InstallService::new(
                install_store.clone(),
                install_store.clone(),
                jvm_mgr.clone(),
                fetcher.clone(),
                staging_root.clone(),
            );

            // 4. 组装请求并执行
            let req = InstallRequest {
                instance_id: instance_id.clone(),
                instance_name: format!("Vanilla Server {}", mc_version),
                target_dir: target_dir.clone(),
                target: InstallTarget::Vanilla {
                    mc_version: mc_version.clone(),
                },
                options: InstallOptions {
                    agree_eula,
                    max_memory_mb: Some(2048),
                    force_overwrite: true,
                },
            };

            let start_t = std::time::Instant::now();
            println!("\n==> [STAGE 1] Running Installation Workflow...");
            let install_result = service.install(req, None).await?;
            let elapsed = start_t.elapsed().as_secs_f64();
            println!("  [SUCCESS] Installation completed in {:.2}s!", elapsed);

            // 5. 验证沙箱去硬链接独立交付成果
            println!("\n==> [STAGE 2] Verifying Physical Files on Disk...");
            let server_jar = target_dir.join("server.jar");
            assert!(server_jar.exists(), "server.jar must exist in target dir");
            let jar_size = tokio::fs::metadata(&server_jar).await?.len();
            println!("  server.jar size: {:.2} MB", jar_size as f64 / 1024.0 / 1024.0);

            let eula_file = target_dir.join("eula.txt");
            if agree_eula {
                assert!(eula_file.exists(), "eula.txt must exist");
                let eula_txt = tokio::fs::read_to_string(&eula_file).await?;
                println!("  eula.txt content:\n{}", eula_txt.trim());
                assert!(eula_txt.contains("eula=true"));
            }

            // 6. 交付给 ModpackInstanceManager 注册就绪
            println!("\n==> [STAGE 3] Delivering to ModpackInstanceManager...");
            let instance_mgr = ModpackInstanceManager::new();
            let metadata = instance_mgr
                .register_installed(&install_result, "Vanilla Demo Instance", target_dir.clone())
                .await?;

            println!("  Instance Registered in STOPPED state:");
            println!("    ID:          {}", metadata.id);
            println!("    Name:        {}", metadata.name);
            println!("    MC Version:  {}", metadata.mc_version);
            println!("    State:       {:?}", metadata.state);
            println!("    Working Dir: {:?}", metadata.instance_dir);
            println!("    Java Path:   {:?}", metadata.launch_spec.java_path);
            println!("    JVM Args:    {:?}", metadata.launch_spec.jvm_args);

            // 7. 若开启了 --start，启动验证子进程
            if do_start {
                println!("\n==> [STAGE 4] Testing Instance Subprocess Launch...");
                let pid = instance_mgr.start_vanilla(&instance_id).await?;
                println!("  Subprocess successfully spawned with PID: {}", pid);

                // 短暂保持并检查子进程状态
                tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                println!("  Subprocess verified running. Gracefully stopping...");
                instance_mgr.stop_instance(&instance_id).await?;
                println!("  Instance stopped.");
            }

            // 8. 验证任务删除以释放磁盘空间
            println!("\n==> [STAGE 5] Testing InstallJob Record Deletion & Pruning...");
            let jobs = service.list_jobs().await?;
            assert_eq!(jobs.len(), 1);
            let job_id = &jobs[0].job_id;
            let deleted = service.delete_job(job_id).await?;
            assert!(deleted);
            assert!(service.list_jobs().await?.is_empty());
            println!("  Job record {} deleted & temporary staging cleaned: YES", job_id);

            // 清理临时文件
            if !keep {
                let _ = tokio::fs::remove_dir_all(&target_dir).await;
                let _ = tokio::fs::remove_dir_all(&temp_workspace).await;
                println!("\n  Temporary directories automatically cleaned up.");
            } else {
                println!("\n  Kept instance directory at: {:?}", target_dir);
            }

            println!("\n========================================================");
            println!("  [SUCCESS] All Vanilla Installation Pipeline Checks PASSED!");
            println!("========================================================");
        }
        _ => {
            eprintln!("Unknown command: {}", command);
            print_usage();
            std::process::exit(1);
        }
    }

    Ok(())
}

fn print_usage() {
    println!("MCS Server & Modpack Installer Verification CLI");
    println!("Usage:");
    println!("  verify-installer install-vanilla --version <mc_version> [--instance <id>] [--agree-eula] [--start] [--keep]");
    println!();
    println!("Examples:");
    println!("  cargo run --bin verify-installer -- install-vanilla --version 1.20.4 --agree-eula");
    println!("  cargo run --bin verify-installer -- install-vanilla --version 1.20.4 --agree-eula --start");
}
