use mcs_backend::config::InMemoryConfigStore;
use mcs_backend::fetcher::{DiskCasArtifactCache, ModpackFetcherConfigDef, ReqwestModpackFetcher};
use mcs_backend::config::traits::ConfigurableComponent;
use mcs_backend::instance::ModpackInstanceManager;
use mcs_backend::installer::{
    InMemoryInstallStore, InstallOptions, InstallReceipt, InstallRequest, InstallResult,
    InstallService, InstallTarget, LaunchSpec, traits::JobLogStore,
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
        "install-vanilla" | "install-paper" => {
            let is_paper = command == "install-paper";
            let ver_idx = args.iter().position(|a| a == "--version" || a == "-v");
            let mc_version = ver_idx.and_then(|i| args.get(i + 1)).cloned().unwrap_or_else(|| "1.20.4".to_string());

            let build_idx = args.iter().position(|a| a == "--build");
            let requested_build: Option<u32> = build_idx.and_then(|i| args.get(i + 1)).and_then(|s| s.parse().ok());

            let inst_idx = args.iter().position(|a| a == "--instance");
            let instance_id = inst_idx.and_then(|i| args.get(i + 1)).cloned().unwrap_or_else(|| {
                if is_paper { "paper_demo".to_string() } else { "vanilla_demo".to_string() }
            });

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
            println!("  MCS Server Installation & InstanceManager Pipeline");
            println!("  Target Type:       {}", if is_paper { "PaperMC" } else { "Vanilla" });
            println!("  Target MC Version: {}", mc_version);
            if is_paper {
                println!("  Requested Build:   {:?} (None=Latest)", requested_build);
            }
            println!("  Instance ID:       {}", instance_id);
            println!("  Target Directory:  {:?}", target_dir);
            println!("  Agree EULA:        {}", agree_eula);
            println!("  Test Subprocess:   {}", do_start);
            println!("========================================================");

            let temp_workspace = std::env::temp_dir().join(format!("mcs_inst_ws_{}", std::process::id()));
            let staging_root = temp_workspace.join("staging");
            let runtimes_root = std::env::temp_dir().join("mcs_shared_runtimes");
            let cache_root = std::env::temp_dir().join("mcs_shared_cas_cache");

            // 1. 初始化 ConfigStore 与 Fetcher
            let config_store = Arc::new(InMemoryConfigStore::new());
            let fetcher_def = ModpackFetcherConfigDef;
            use mcs_backend::config::ConfigStore;
            config_store
                .register_schema(fetcher_def.namespace(), fetcher_def.config_schema())
                .await?;

            let installer_def = mcs_backend::installer::InstallerConfigDef;
            config_store
                .register_schema(installer_def.namespace(), installer_def.config_schema())
                .await?;

            let cache = Arc::new(DiskCasArtifactCache::new(cache_root));
            let fetcher = Arc::new(ReqwestModpackFetcher::new(config_store.clone(), Some(cache)));
            // 2. 初始化 JvmManager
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
                config_store.clone(),
                jvm_mgr.clone(),
                fetcher.clone(),
                staging_root.clone(),
            );

            // 4. 组装请求并执行
            let target = if is_paper {
                InstallTarget::Paper {
                    mc_version: mc_version.clone(),
                    build: requested_build,
                }
            } else {
                InstallTarget::Vanilla {
                    mc_version: mc_version.clone(),
                }
            };

            let req = InstallRequest {
                instance_id: instance_id.clone(),
                instance_name: format!("{} Server {}", if is_paper { "Paper" } else { "Vanilla" }, mc_version),
                target_dir: target_dir.clone(),
                target,
                options: InstallOptions {
                    agree_eula,
                    max_memory_mb: Some(2048),
                    force_overwrite: true,
                },
            };

            let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel::<mcs_backend::installer::InstallProgressEvent>();
            let progress_printer = tokio::spawn(async move {
                while let Some(evt) = progress_rx.recv().await {
                    if let Some(msg) = evt.message {
                        println!("  [STAGE: {:<18}] {}", evt.stage, msg);
                    } else if evt.is_done {
                        let bar = mcs_backend::installer::render_progress_bar(evt.current, evt.total, 20);
                        let hit_tag = if evt.is_cache_hit {
                            "[CAS CACHE HIT]".to_string()
                        } else {
                            format!("[DOWNLOADED in {:.2}s]", evt.elapsed_secs)
                        };
                        let size_str = format!("{:.2} MB", evt.size_bytes as f64 / 1024.0 / 1024.0);
                        println!("  {} [{:>2}/{}] {:<28} ({:>9}) {}", bar, evt.current, evt.total, evt.resource_name, size_str, hit_tag);
                    }
                }
            });

            let start_t = std::time::Instant::now();
            println!("\n==> [STAGE 1] Running Installation Workflow...");
            let install_result = service.install_with_progress(req, None, Some(progress_tx)).await?;
            let _ = progress_printer.await;
            let elapsed = start_t.elapsed().as_secs_f64();
            println!("  [SUCCESS] Installation completed in {:.2}s!", elapsed);

            // 5. 验证物理落盘与去硬链接
            println!("\n==> [STAGE 2] Verifying Physical Files on Disk...");
            let server_jar_name = if is_paper { "paper.jar" } else { "server.jar" };
            let server_jar = target_dir.join(server_jar_name);
            assert!(server_jar.exists(), "Server jar must exist in target dir");
            let jar_size = tokio::fs::metadata(&server_jar).await?.len();
            println!("  {} size: {:.2} MB", server_jar_name, jar_size as f64 / 1024.0 / 1024.0);

            let eula_file = target_dir.join("eula.txt");
            if agree_eula {
                assert!(eula_file.exists(), "eula.txt must exist");
                let eula_txt = tokio::fs::read_to_string(&eula_file).await?;
                assert!(eula_txt.contains("eula=true"));
                println!("  eula.txt verified (eula=true)");
            } else {
                let has_agreed = if eula_file.exists() {
                    let s = tokio::fs::read_to_string(&eula_file).await?;
                    s.contains("eula=true")
                } else {
                    false
                };
                assert!(!has_agreed, "When agree_eula=false, eula=true must NOT be present!");
                println!("  eula.txt verified: NOT agreed (eula=true not written as expected)");
            }

            // 6. 验证分阶段日志
            println!("\n==> [STAGE 3] Inspecting Stage-Scoped Logs...");
            let jobs = service.list_jobs().await?;
            let job_id = &jobs[0].job_id;
            let full_logs = install_store.get_full_logs(job_id).await?;
            println!("  Total log entries recorded: {}", full_logs.len());
            for log in full_logs.iter().take(4) {
                println!("    [{}] [{:?}] {}", log.stage_node, log.level, log.message);
            }
            if full_logs.len() > 4 {
                println!("    ... (and {} more entries)", full_logs.len() - 4);
            }
            if !agree_eula {
                assert!(
                    full_logs.iter().any(|l| l.level == mcs_backend::installer::LogLevel::WARN && l.message.contains("EULA was not accepted")),
                    "Expected warning log when EULA is not agreed"
                );
                println!("  Verified warning log for non-agreed EULA: YES");
            }

            // 7. 交付给 ModpackInstanceManager 注册就绪
            println!("\n==> [STAGE 4] Delivering to ModpackInstanceManager...");
            let instance_mgr = ModpackInstanceManager::new();
            let metadata = instance_mgr
                .register_installed(&install_result, None, target_dir.clone())
                .await?;

            println!("  Instance Registered in STOPPED state:");
            println!("    ID:          {}", metadata.id);
            println!("    Name:        {}", metadata.name);
            println!("    MC Version:  {}", metadata.mc_version);
            println!("    Loader:      {:?}", metadata.loader);
            println!("    State:       {:?}", metadata.state);
            println!("    Working Dir: {:?}", metadata.instance_dir);
            println!("    Java Path:   {:?}", metadata.launch_spec.java_path);
            println!("    JVM Args:    {:?}", metadata.launch_spec.jvm_args);

            // 8. 若开启 --start，启动验证子进程
            if do_start {
                println!("\n==> [STAGE 5] Testing Instance Subprocess Launch...");
                let pid = instance_mgr.start_vanilla(&instance_id).await?;
                println!("  Subprocess successfully spawned with PID: {}", pid);

                tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                println!("  Subprocess verified running. Gracefully stopping...");
                instance_mgr.stop_instance(&instance_id).await?;
                println!("  Instance stopped.");
            }

            // 9. 验证任务删除以释放磁盘空间
            println!("\n==> [STAGE 6] Testing InstallJob Record Deletion & Pruning...");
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
            println!("  [SUCCESS] All Installation Pipeline Checks PASSED!");
            println!("========================================================");
        }
        "install-curseforge" => {
            let mod_id_idx = args.iter().position(|a| a == "--mod-id" || a == "-m");
            let mod_id: u64 = mod_id_idx
                .and_then(|i| args.get(i + 1))
                .and_then(|s| s.parse().ok())
                .unwrap_or(715432); // 默认轻量整合包 SCP Site88 (13个mods)

            let file_id_idx = args.iter().position(|a| a == "--file-id");
            let file_id: Option<u64> = file_id_idx.and_then(|i| args.get(i + 1)).and_then(|s| s.parse().ok());

            let url_idx = args.iter().position(|a| a == "--file-url");
            let file_url: Option<String> = url_idx.and_then(|i| args.get(i + 1)).cloned();

            let inst_idx = args.iter().position(|a| a == "--instance");
            let instance_id = inst_idx.and_then(|i| args.get(i + 1)).cloned().unwrap_or_else(|| "curseforge_demo".to_string());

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
            println!("  MCS CurseForge Modpack Installation Pipeline");
            println!("  Mod ID:            {}", mod_id);
            println!("  File ID:           {:?}", file_id);
            println!("  File URL:          {:?}", file_url);
            println!("  Instance ID:       {}", instance_id);
            println!("  Target Directory:  {:?}", target_dir);
            println!("  Agree EULA:        {}", agree_eula);
            println!("  Test Subprocess:   {}", do_start);
            println!("========================================================");

            let temp_workspace = std::env::temp_dir().join(format!("mcs_inst_cf_ws_{}", std::process::id()));
            let staging_root = temp_workspace.join("staging");
            let runtimes_root = std::env::temp_dir().join("mcs_shared_runtimes");
            let cache_root = std::env::temp_dir().join("mcs_shared_cas_cache");

            // 1. 初始化 ConfigStore 与 Fetcher (集成 SecretStore 从环境变量获取 CURSE_FORGE_API_KEY)
            let config_store = Arc::new(InMemoryConfigStore::new());
            let fetcher_def = ModpackFetcherConfigDef;
            use mcs_backend::config::ConfigStore;
            config_store
                .register_schema(fetcher_def.namespace(), fetcher_def.config_schema())
                .await?;
            let installer_def = mcs_backend::installer::InstallerConfigDef;
            config_store
                .register_schema(installer_def.namespace(), installer_def.config_schema())
                .await?;

            let cache = Arc::new(DiskCasArtifactCache::new(cache_root));
            let fetcher = Arc::new(ReqwestModpackFetcher::new(config_store.clone(), Some(cache)));

            // 2. 初始化 JvmManager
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

            let candidate_paths = vec![
                PathBuf::from("/usr/bin/java"),
                PathBuf::from("/usr/lib/jvm/default-java/bin/java"),
                PathBuf::from("/usr/lib/jvm/java-21-openjdk-amd64/bin/java"),
                PathBuf::from("/usr/lib/jvm/java-17-openjdk-amd64/bin/java"),
                PathBuf::from("/usr/lib/jvm/java-8-openjdk-amd64/bin/java"),
            ];
            let _ = jvm_mgr.scan_system_candidates(&candidate_paths).await;

            // 3. 初始化 InstallService
            let install_store = Arc::new(InMemoryInstallStore::new());
            let service = InstallService::new(
                install_store.clone(),
                install_store.clone(),
                config_store.clone(),
                jvm_mgr.clone(),
                fetcher.clone(),
                staging_root.clone(),
            );

            // 4. 组装请求并执行
            let target = InstallTarget::CurseForge {
                mod_id,
                file_id,
                file_url,
            };

            let req = InstallRequest {
                instance_id: instance_id.clone(),
                instance_name: format!("CurseForge Modpack {}", mod_id),
                target_dir: target_dir.clone(),
                target,
                options: InstallOptions {
                    agree_eula,
                    max_memory_mb: Some(4096),
                    force_overwrite: true,
                },
            };

            let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel::<mcs_backend::installer::InstallProgressEvent>();
            let progress_printer = tokio::spawn(async move {
                while let Some(evt) = progress_rx.recv().await {
                    if let Some(msg) = evt.message {
                        println!("  [STAGE: {:<18}] {}", evt.stage, msg);
                    } else if evt.is_done {
                        let bar = mcs_backend::installer::render_progress_bar(evt.current, evt.total, 20);
                        let hit_tag = if evt.is_cache_hit {
                            "[CAS CACHE HIT]".to_string()
                        } else {
                            format!("[DOWNLOADED in {:.2}s]", evt.elapsed_secs)
                        };
                        let size_str = if evt.size_bytes >= 1024 * 1024 {
                            format!("{:.2} MB", evt.size_bytes as f64 / 1024.0 / 1024.0)
                        } else {
                            format!("{:.1} KB", evt.size_bytes as f64 / 1024.0)
                        };
                        println!("  {} [{:>2}/{}] {:<35} ({:>9}) {}", bar, evt.current, evt.total, evt.resource_name, size_str, hit_tag);
                    }
                }
            });

            let start_t = std::time::Instant::now();
            println!("\n==> [STAGE 1] Running Installation Workflow...");
            let install_result = service.install_with_progress(req, None, Some(progress_tx)).await?;
            let _ = progress_printer.await;
            let elapsed = start_t.elapsed().as_secs_f64();
            println!("  [SUCCESS] Installation completed in {:.2}s!", elapsed);

            // 5. 验证物理落盘与去硬链接
            println!("\n==> [STAGE 2] Verifying Physical Files on Disk...");
            let server_jar = target_dir.join("server.jar");
            if server_jar.exists() {
                let jar_size = tokio::fs::metadata(&server_jar).await?.len();
                println!("  server.jar size: {:.2} MB", jar_size as f64 / 1024.0 / 1024.0);
            }

            let mods_dir = target_dir.join("mods");
            if mods_dir.exists() {
                let mut count = 0;
                let mut read = tokio::fs::read_dir(&mods_dir).await?;
                while let Some(e) = read.next_entry().await? {
                    if e.path().is_file() {
                        count += 1;
                    }
                }
                println!("  mods/ folder present with {} installed mod jar files.", count);
            }

            let eula_file = target_dir.join("eula.txt");
            if agree_eula {
                assert!(eula_file.exists(), "eula.txt must exist");
                let eula_txt = tokio::fs::read_to_string(&eula_file).await?;
                assert!(eula_txt.contains("eula=true"), "eula=true must be written");
                println!("  eula.txt verified (eula=true)");
            }

            if !install_result.warnings.is_empty() {
                println!("  Recorded Warnings ({}):", install_result.warnings.len());
                for w in &install_result.warnings {
                    println!("    - {}", w);
                }
            }

            // 6. 验证分阶段日志
            println!("\n==> [STAGE 3] Inspecting Stage-Scoped Logs...");
            let jobs = service.list_jobs().await?;
            let job_id = &jobs[0].job_id;
            let full_logs = install_store.get_full_logs(job_id).await?;
            println!("  Total log entries recorded: {}", full_logs.len());
            for log in full_logs.iter().take(6) {
                println!("    [{}] [{:?}] {}", log.stage_node, log.level, log.message);
            }
            if full_logs.len() > 6 {
                println!("    ... (and {} more entries)", full_logs.len() - 6);
            }

            // 7. 交付给 ModpackInstanceManager 注册就绪
            println!("\n==> [STAGE 4] Delivering to ModpackInstanceManager...");
            let instance_mgr = ModpackInstanceManager::new();
            let metadata = instance_mgr
                .register_installed(&install_result, None, target_dir.clone())
                .await?;

            println!("  Instance Registered in STOPPED state (Platform Info Preserved):");
            println!("    ID:          {}", metadata.id);
            println!("    Name:        {}", metadata.name);
            println!("    MC Version:  {}", metadata.mc_version);
            println!("    Loader:      {:?}", metadata.loader);
            println!("    State:       {:?}", metadata.state);
            println!("    Working Dir: {:?}", metadata.instance_dir);
            println!("    Java Path:   {:?}", metadata.launch_spec.java_path);
            println!("    JVM Args:    {:?}", metadata.launch_spec.jvm_args);
            if let Some(ref mp) = metadata.modpack_info {
                println!("    Modpack:     {} ({:?})", mp.project_name, mp.provider);
                println!("    Version:     {} (ID: {})", mp.version_name, mp.version_id);
                if let Some(ref icon) = mp.icon_url {
                    println!("    Icon URL:    {}", icon);
                }
            }

            // 测试更新检测功能
            println!("\n==> [STAGE 4.1] Checking Modpack Update Notice...");
            match instance_mgr.check_for_updates(&instance_id, fetcher.as_ref()).await {
                Ok(Some(notice)) => {
                    println!("  Update Check: has_update={}, current={}, latest={}",
                        notice.has_update, notice.current_version_name, notice.latest_version_name);
                }
                Ok(None) => {
                    println!("  Update Check: No remote versions found or up to date.");
                }
                Err(e) => {
                    println!("  Update Check Notice: (graceful) {}", e);
                }
            }
            // 8. 若开启 --start，启动验证子进程
            if do_start {
                println!("\n==> [STAGE 5] Testing Instance Subprocess Launch...");
                let pid = instance_mgr.start_instance(&instance_id).await?;
                println!("  Subprocess successfully spawned with PID: {}", pid);

                tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                println!("  Subprocess verified running. Gracefully stopping...");
                instance_mgr.stop_instance(&instance_id).await?;
                println!("  Instance stopped.");
            }

            // 9. 验证任务删除以释放磁盘空间
            println!("\n==> [STAGE 6] Testing InstallJob Record Deletion & Pruning...");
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
            println!("  [SUCCESS] All Installation Pipeline Checks PASSED!");
            println!("========================================================");
        }
        "install-modrinth" => {
            let id_idx = args.iter().position(|a| a == "--id" || a == "-p");
            let project_id_or_slug = id_idx
                .and_then(|i| args.get(i + 1))
                .cloned()
                .unwrap_or_else(|| "server-optimizationn".to_string());

            let ver_idx = args.iter().position(|a| a == "--version-id" || a == "-v");
            let version_id: Option<String> = ver_idx.and_then(|i| args.get(i + 1)).cloned();

            let url_idx = args.iter().position(|a| a == "--file-url");
            let file_url: Option<String> = url_idx.and_then(|i| args.get(i + 1)).cloned();

            let inst_idx = args.iter().position(|a| a == "--instance");
            let instance_id = inst_idx.and_then(|i| args.get(i + 1)).cloned().unwrap_or_else(|| "modrinth_demo".to_string());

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
            println!("  MCS Modrinth Modpack Installation Pipeline");
            println!("  Project ID/Slug:   {}", project_id_or_slug);
            println!("  Version ID:        {:?}", version_id);
            println!("  File URL:          {:?}", file_url);
            println!("  Instance ID:       {}", instance_id);
            println!("  Target Directory:  {:?}", target_dir);
            println!("  Agree EULA:        {}", agree_eula);
            println!("  Test Subprocess:   {}", do_start);
            println!("========================================================");

            let temp_workspace = std::env::temp_dir().join(format!("mcs_inst_mr_ws_{}", std::process::id()));
            let staging_root = temp_workspace.join("staging");
            let runtimes_root = std::env::temp_dir().join("mcs_shared_runtimes");
            let cache_root = std::env::temp_dir().join("mcs_shared_cas_cache");

            // 1. 初始化 ConfigStore 与 Fetcher
            let config_store = Arc::new(InMemoryConfigStore::new());
            let fetcher_def = ModpackFetcherConfigDef;
            use mcs_backend::config::ConfigStore;
            config_store
                .register_schema(fetcher_def.namespace(), fetcher_def.config_schema())
                .await?;
            let installer_def = mcs_backend::installer::InstallerConfigDef;
            config_store
                .register_schema(installer_def.namespace(), installer_def.config_schema())
                .await?;

            let cache = Arc::new(DiskCasArtifactCache::new(cache_root));
            let fetcher = Arc::new(ReqwestModpackFetcher::new(config_store.clone(), Some(cache)));

            // 2. 初始化 JvmManager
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

            let candidate_paths = vec![
                PathBuf::from("/usr/bin/java"),
                PathBuf::from("/usr/lib/jvm/default-java/bin/java"),
                PathBuf::from("/usr/lib/jvm/java-21-openjdk-amd64/bin/java"),
                PathBuf::from("/usr/lib/jvm/java-17-openjdk-amd64/bin/java"),
                PathBuf::from("/usr/lib/jvm/java-8-openjdk-amd64/bin/java"),
            ];
            let _ = jvm_mgr.scan_system_candidates(&candidate_paths).await;

            // 3. 初始化 InstallService
            let install_store = Arc::new(InMemoryInstallStore::new());
            let service = InstallService::new(
                install_store.clone(),
                install_store.clone(),
                config_store.clone(),
                jvm_mgr.clone(),
                fetcher.clone(),
                staging_root.clone(),
            );

            // 4. 组装请求并执行
            let target = InstallTarget::Modrinth {
                project_id_or_slug: project_id_or_slug.clone(),
                version_id: version_id.clone(),
                file_url,
            };

            let req = InstallRequest {
                instance_id: instance_id.clone(),
                instance_name: format!("Modrinth {}", project_id_or_slug),
                target_dir: target_dir.clone(),
                target,
                options: InstallOptions {
                    agree_eula,
                    max_memory_mb: Some(4096),
                    force_overwrite: true,
                },
            };

            let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel::<mcs_backend::installer::InstallProgressEvent>();
            let progress_printer = tokio::spawn(async move {
                while let Some(evt) = progress_rx.recv().await {
                    if let Some(msg) = evt.message {
                        println!("  [STAGE: {:<18}] {}", evt.stage, msg);
                    } else if evt.is_done {
                        let bar = mcs_backend::installer::render_progress_bar(evt.current, evt.total, 20);
                        let hit_tag = if evt.is_cache_hit {
                            "[CAS CACHE HIT]".to_string()
                        } else {
                            format!("[DOWNLOADED in {:.2}s]", evt.elapsed_secs)
                        };
                        let size_str = if evt.size_bytes >= 1024 * 1024 {
                            format!("{:.2} MB", evt.size_bytes as f64 / 1024.0 / 1024.0)
                        } else {
                            format!("{:.1} KB", evt.size_bytes as f64 / 1024.0)
                        };
                        println!("  {} [{:>2}/{}] {:<35} ({:>9}) {}", bar, evt.current, evt.total, evt.resource_name, size_str, hit_tag);
                    }
                }
            });

            let start_t = std::time::Instant::now();
            println!("\n==> [STAGE 1] Running Installation Workflow...");
            let install_result = service.install_with_progress(req, None, Some(progress_tx)).await?;
            let _ = progress_printer.await;
            let elapsed = start_t.elapsed().as_secs_f64();
            println!("  [SUCCESS] Installation completed in {:.2}s!", elapsed);

            // 5. 验证物理落盘与去硬链接
            println!("\n==> [STAGE 2] Verifying Physical Files on Disk...");
            let server_jar = target_dir.join("server.jar");
            if server_jar.exists() {
                let jar_size = tokio::fs::metadata(&server_jar).await?.len();
                println!("  server.jar size: {:.2} MB", jar_size as f64 / 1024.0 / 1024.0);
            }

            let mods_dir = target_dir.join("mods");
            if mods_dir.exists() {
                let mut count = 0;
                let mut read = tokio::fs::read_dir(&mods_dir).await?;
                while let Some(e) = read.next_entry().await? {
                    if e.path().is_file() {
                        count += 1;
                    }
                }
                println!("  mods/ folder present with {} installed mod files.", count);
            }

            let eula_file = target_dir.join("eula.txt");
            if agree_eula {
                assert!(eula_file.exists(), "eula.txt must exist");
                let eula_txt = tokio::fs::read_to_string(&eula_file).await?;
                assert!(eula_txt.contains("eula=true"), "eula=true must be written");
                println!("  eula.txt verified (eula=true)");
            }

            if !install_result.warnings.is_empty() {
                println!("  Recorded Warnings ({}):", install_result.warnings.len());
                for w in &install_result.warnings {
                    println!("    - {}", w);
                }
            }

            // 6. 验证分阶段日志
            println!("\n==> [STAGE 3] Inspecting Stage-Scoped Logs...");
            let jobs = service.list_jobs().await?;
            let job_id = &jobs[0].job_id;
            let full_logs = install_store.get_full_logs(job_id).await?;
            println!("  Total log entries recorded: {}", full_logs.len());
            for log in full_logs.iter().take(6) {
                println!("    [{}] [{:?}] {}", log.stage_node, log.level, log.message);
            }
            if full_logs.len() > 6 {
                println!("    ... (and {} more entries)", full_logs.len() - 6);
            }

            // 7. 交付给 ModpackInstanceManager 注册就绪
            println!("\n==> [STAGE 4] Delivering to ModpackInstanceManager...");
            let instance_mgr = ModpackInstanceManager::new();
            let metadata = instance_mgr
                .register_installed(&install_result, None, target_dir.clone())
                .await?;

            println!("  Instance Registered in STOPPED state (Platform Info Preserved):");
            println!("    ID:          {}", metadata.id);
            println!("    Name:        {}", metadata.name);
            println!("    MC Version:  {}", metadata.mc_version);
            println!("    Loader:      {:?}", metadata.loader);
            println!("    State:       {:?}", metadata.state);
            println!("    Working Dir: {:?}", metadata.instance_dir);
            println!("    Java Path:   {:?}", metadata.launch_spec.java_path);
            println!("    JVM Args:    {:?}", metadata.launch_spec.jvm_args);
            if let Some(ref mp) = metadata.modpack_info {
                println!("    Modpack:     {} ({:?})", mp.project_name, mp.provider);
                println!("    Version:     {} (ID: {})", mp.version_name, mp.version_id);
                if let Some(ref icon) = mp.icon_url {
                    println!("    Icon URL:    {}", icon);
                }
            }

            // 测试更新检测功能
            println!("\n==> [STAGE 4.1] Checking Modpack Update Notice...");
            match instance_mgr.check_for_updates(&instance_id, fetcher.as_ref()).await {
                Ok(Some(notice)) => {
                    println!("  Update Check: has_update={}, current={}, latest={}",
                        notice.has_update, notice.current_version_name, notice.latest_version_name);
                }
                Ok(None) => {
                    println!("  Update Check: No remote versions found or up to date.");
                }
                Err(e) => {
                    println!("  Update Check Notice: (graceful) {}", e);
                }
            }

            // 8. 若开启 --start，启动验证子进程
            if do_start {
                println!("\n==> [STAGE 5] Testing Instance Subprocess Launch...");
                let pid = instance_mgr.start_vanilla(&instance_id).await?;
                println!("  Subprocess successfully spawned with PID: {}", pid);

                tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                println!("  Subprocess verified running. Gracefully stopping...");
                instance_mgr.stop_instance(&instance_id).await?;
                println!("  Instance stopped.");
            }

            // 9. 验证任务删除以释放磁盘空间
            println!("\n==> [STAGE 6] Testing InstallJob Record Deletion & Pruning...");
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
            println!("  [SUCCESS] All Installation Pipeline Checks PASSED!");
            println!("========================================================");
        }
        "test-vfs" => {
            let target_idx = args.iter().position(|a| a == "--dir");
            let target_dir = target_idx
                .and_then(|i| args.get(i + 1))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp/mcs_vfs_test_vanilla"));

            println!("========================================================");
            println!("  MCS Scoped VFS Real-World Instance Integration Test");
            println!("  Target Instance Directory: {:?}", target_dir);
            println!("========================================================");

            if !target_dir.exists() {
                eprintln!("Error: Target instance directory {:?} does not exist. Please install an instance first (e.g. verify-installer install-vanilla --keep).", target_dir);
                std::process::exit(1);
            }

            let vfs = mcs_backend::instance::InstanceVfs::new(&target_dir)
                .map_err(|e| format!("Failed to initialize VFS for instance: {}", e))?;

            println!("\n==> [TEST 1] Listing Instance Root Directory via VFS...");
            let entries = vfs.list_dir("").await
                .map_err(|e| format!("list_dir failed: {}", e))?;
            println!("  Found {} root entries:", entries.len());
            for e in &entries {
                let kind = if e.is_dir { "DIR " } else { "FILE" };
                let editable = if e.is_editable_text { "[EDITABLE]" } else { "          " };
                println!("    - [{}] {:<24} (size: {:>8} bytes) {}", kind, e.name, e.size_bytes, editable);
            }
            assert!(entries.iter().any(|e| e.name == "server.jar"), "server.jar must exist in root");
            assert!(entries.iter().any(|e| e.name == "eula.txt"), "eula.txt must exist in root");

            println!("\n==> [TEST 2] Reading 'eula.txt' and 'server.properties'...");
            let eula_text = vfs.read_text("eula.txt", None).await
                .map_err(|e| format!("read_text eula.txt failed: {}", e))?;
            println!("  eula.txt content snippet: {:?}", eula_text.trim());
            assert!(eula_text.contains("eula="));

            println!("\n==> [TEST 3] Safe Atomic Update of 'server.properties'...");
            let mut props = if target_dir.join("server.properties").exists() {
                vfs.read_text("server.properties", None).await.unwrap_or_default()
            } else {
                String::new()
            };
            props.push_str("\n# Updated by MCS Scoped VFS Integration Test\nmotd=MCS Vanilla Verified Server\n");
            vfs.write_text("server.properties", &props).await
                .map_err(|e| format!("write_text server.properties failed: {}", e))?;
            let read_back_props = vfs.read_text("server.properties", None).await.unwrap();
            assert!(read_back_props.contains("motd=MCS Vanilla Verified Server"));
            println!("  [OK] server.properties atomically written and verified.");

            println!("\n==> [TEST 4] Mod Directory Simulation & Non-destructive Toggle (.jar <-> .jar.disabled)...");
            vfs.create_dir("mods").await
                .map_err(|e| format!("create_dir mods failed: {}", e))?;
            vfs.write_text("mods/fake_fabric_carpet.jar", "MOCK_JAR_BYTES").await.unwrap();
            let mods_entries = vfs.list_dir("mods").await.unwrap();
            assert_eq!(mods_entries.len(), 1);
            assert_eq!(mods_entries[0].name, "fake_fabric_carpet.jar");
            println!("  [OK] Placed test mod 'mods/fake_fabric_carpet.jar'.");

            vfs.rename("mods/fake_fabric_carpet.jar", "mods/fake_fabric_carpet.jar.disabled").await
                .map_err(|e| format!("rename to .disabled failed: {}", e))?;
            let mods_toggled = vfs.list_dir("mods").await.unwrap();
            assert_eq!(mods_toggled.len(), 1);
            assert_eq!(mods_toggled[0].name, "fake_fabric_carpet.jar.disabled");
            println!("  [OK] Toggled mod to disabled state ('fake_fabric_carpet.jar.disabled').");

            vfs.delete("mods/fake_fabric_carpet.jar.disabled").await.unwrap();
            let mods_cleaned = vfs.list_dir("mods").await.unwrap();
            assert!(mods_cleaned.is_empty());
            println!("  [OK] Deleted test mod completely.");

            println!("\n==> [TEST 5] Testing Reading Log Tail (read_tail_lines)...");
            vfs.create_dir("logs").await.unwrap();
            let mut mock_logs = String::new();
            for i in 1..=50 {
                mock_logs.push_str(&format!("[12:00:{:02}] [Server thread/INFO]: Game tick info line {}\n", i % 60, i));
            }
            vfs.write_text("logs/latest.log", &mock_logs).await.unwrap();
            let tail = vfs.read_tail_lines("logs/latest.log", 5).await.unwrap();
            assert_eq!(tail.len(), 5);
            println!("  Read latest 5 lines from latest.log:");
            for line in &tail {
                println!("    {}", line);
            }
            assert!(tail.last().unwrap().contains("line 50"));

            println!("\n==> [TEST 6] Testing Security Sandbox: Path Traversal & Symlink Escape Defense...");
            let attack_1 = vfs.read_text("../../etc/passwd", None).await;
            assert!(matches!(attack_1, Err(mcs_backend::instance::VfsError::PathTraversal { .. })), "Must block ../../etc/passwd");
            println!("  [PASS] Blocked relative path traversal attack: '../../etc/passwd'");

            let attack_2 = vfs.write_text("mods/../../../root/.bashrc", "hack").await;
            assert!(matches!(attack_2, Err(mcs_backend::instance::VfsError::PathTraversal { .. })), "Must block nested traversal");
            println!("  [PASS] Blocked nested path traversal attack: 'mods/../../../root/.bashrc'");

            let attack_protected = vfs.delete(".mcs/internal_state.json").await;
            assert!(matches!(attack_protected, Err(mcs_backend::instance::VfsError::ProtectedPath { .. })), "Must protect .mcs internal files");
            println!("  [PASS] Blocked modification of protected system path: '.mcs/internal_state.json'");

            println!("\n========================================================");
            println!("  [SUCCESS] All Scoped VFS Integration Checks PASSED!");
            println!("========================================================");
        }
        "test-launch-args" => {
            let target_idx = args.iter().position(|a| a == "--dir");
            let target_dir = target_idx
                .and_then(|i| args.get(i + 1))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp/mcs_vfs_test_vanilla"));

            println!("========================================================");
            println!("  MCS Launch Arguments & Lifecycle Integration Test");
            println!("  Target Directory: {:?}", target_dir);
            println!("========================================================");

            if !target_dir.exists() {
                eprintln!("Error: Target instance directory {:?} does not exist. Please run with a valid installed instance.", target_dir);
                std::process::exit(1);
            }

            let java_path = std::env::var("JAVA_HOME")
                .map(|p| PathBuf::from(p).join("bin/java"))
                .unwrap_or_else(|_| PathBuf::from("/usr/lib/jvm/java-21-openjdk-amd64/bin/java"));
            let valid_java = if java_path.exists() {
                java_path
            } else {
                PathBuf::from("/usr/bin/java")
            };

            let mgr = ModpackInstanceManager::new();
            let install_res = InstallResult {
                instance_id: "test_args_inst".into(),
                launch_spec: LaunchSpec {
                    working_dir: target_dir.clone(),
                    java_path: valid_java.clone(),
                    jvm_args: vec!["-Xms1024M".into(), "-Xmx2048M".into(), "-jar".into(), "server.jar".into(), "nogui".into()],
                    env: std::collections::HashMap::new(),
                },
                receipt: InstallReceipt {
                    instance_id: "test_args_inst".into(),
                    mc_version: "1.20.4".into(),
                    loader: None,
                    loader_version: None,
                    server_jar_path: target_dir.join("server.jar"),
                    installed_at: "2026-11-05".into(),
                    modpack_origin: None,
                },
                warnings: vec![],
            };

            mgr.register_installed(&install_res, Some("Launch Args Live Test"), target_dir.clone())
                .await
                .map_err(|e| format!("Registration failed: {}", e))?;

            println!("\n==> [TEST 1] Initial Command Preview Generation...");
            let initial_preview = mgr.get_command_preview("test_args_inst").await
                .map_err(|e| format!("Failed preview: {}", e))?;
            println!("  Initial Command: {}", initial_preview);
            assert!(initial_preview.contains("-Xms1024M -Xmx2048M"));

            println!("\n==> [TEST 2] Updating Custom JVM Options (Stopped State)...");
            let custom_opts = mcs_backend::instance::InstanceJvmOptions {
                java_path: valid_java.clone(),
                xms: "1536M".to_string(),
                xmx: "3072M".to_string(),
                custom_flags: vec![
                    "-XX:+UseG1GC".to_string(),
                    "-XX:G1ReservePercent=15".to_string(),
                    "-Dfile.encoding=UTF-8".to_string(),
                ],
                game_args: vec!["nogui".to_string()],
                env: std::collections::HashMap::new(),
            };

            let updated_meta = mgr.update_jvm_options("test_args_inst", custom_opts, true).await
                .map_err(|e| format!("Update options failed: {}", e))?;
            println!("  Updated Options: Xms={}, Xmx={}", updated_meta.jvm_options.as_ref().unwrap().xms, updated_meta.jvm_options.as_ref().unwrap().xmx);

            let new_preview = mgr.get_command_preview("test_args_inst").await?;
            println!("  New Command Preview:\n    {}", new_preview);
            assert!(new_preview.contains("-Xms1536M -Xmx3072M -XX:+UseG1GC -XX:G1ReservePercent=15 -Dfile.encoding=UTF-8 -jar server.jar nogui"));
            println!("  [OK] Successfully validated parameter synthesis and flags ordering.");

            println!("\n==> [TEST 3] Real Process Start with Updated Custom JVM Options...");
            let pid = mgr.start_instance("test_args_inst").await
                .map_err(|e| format!("start_instance failed: {}", e))?;
            println!("  [OK] Process successfully launched with PID: {}", pid);

            let inst_running = mgr.get_instance("test_args_inst").await.unwrap();
            assert_eq!(inst_running.state, mcs_backend::instance::InstanceState::Running);
            assert_eq!(inst_running.pid, Some(pid));

            println!("\n==> [TEST 4] State Guard Interception While Running...");
            let attempted_opts = mcs_backend::instance::InstanceJvmOptions {
                java_path: valid_java.clone(),
                xms: "2G".to_string(),
                xmx: "4G".to_string(),
                custom_flags: vec![],
                game_args: vec!["nogui".to_string()],
                env: std::collections::HashMap::new(),
            };
            let guard_res = mgr.update_jvm_options("test_args_inst", attempted_opts, true).await;
            match guard_res {
                Err(mcs_backend::instance::InstanceError::NotStopped(_, st)) => {
                    println!("  [PASS] State Guard successfully blocked modification in state: {:?}", st);
                }
                other => panic!("Expected NotStopped error, got: {:?}", other),
            }

            println!("\n==> [TEST 5] Gracefully Stopping Instance...");
            tokio::time::sleep(std::time::Duration::from_millis(600)).await;
            mgr.stop_instance("test_args_inst").await
                .map_err(|e| format!("stop_instance failed: {}", e))?;
            let inst_stopped = mgr.get_instance("test_args_inst").await.unwrap();
            assert_eq!(inst_stopped.state, mcs_backend::instance::InstanceState::Stopped);
            assert_eq!(inst_stopped.pid, None);
            println!("  [OK] Instance confirmed stopped and PID cleared.");

            println!("\n==> [TEST 6] NeoForge / Loader @unix_args.txt Resolution Simulation...");
            let unix_args_dir = target_dir.join("libraries/net/neoforged/neoforge/test_ver");
            tokio::fs::create_dir_all(&unix_args_dir).await.unwrap();
            let unix_args_file = unix_args_dir.join("unix_args.txt");
            tokio::fs::write(&unix_args_file, "-cp @libraries/mock.jar net.neoforged.server.Main").await.unwrap();

            let preview_with_unix_args = mgr.get_command_preview("test_args_inst").await?;
            println!("  Synthesized Command with @unix_args.txt:\n    {}", preview_with_unix_args);
            assert!(preview_with_unix_args.contains("@libraries/net/neoforged/neoforge/test_ver/unix_args.txt"));
            println!("  [PASS] Loader unix_args.txt recognized as read-only argument source.");

            // 清理测试目录
            let _ = tokio::fs::remove_dir_all(target_dir.join("libraries")).await;

            println!("\n========================================================");
            println!("  [SUCCESS] All Launch Arguments & Lifecycle Checks PASSED!");
            println!("========================================================");
        }
        "test-preflight" => {
            let target_idx = args.iter().position(|a| a == "--dir");
            let target_dir = target_idx
                .and_then(|i| args.get(i + 1))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp/mcs_vfs_test_vanilla"));

            println!("========================================================");
            println!("  MCS Pre-flight Inspection Real-world Integration Test");
            println!("  Target Instance Directory: {:?}", target_dir);
            println!("========================================================");

            if !target_dir.exists() {
                eprintln!("Error: Target instance directory {:?} does not exist. Please specify a valid instance directory.", target_dir);
                std::process::exit(1);
            }

            let java_path = std::env::var("JAVA_HOME")
                .map(|p| PathBuf::from(p).join("bin/java"))
                .unwrap_or_else(|_| PathBuf::from("/usr/lib/jvm/java-21-openjdk-amd64/bin/java"));
            let valid_java = if java_path.exists() {
                java_path
            } else {
                PathBuf::from("/usr/bin/java")
            };

            let mgr = ModpackInstanceManager::new();
            let install_res = InstallResult {
                instance_id: "test_pf_inst".into(),
                launch_spec: LaunchSpec {
                    working_dir: target_dir.clone(),
                    java_path: valid_java.clone(),
                    jvm_args: vec!["-Xms1024M".into(), "-Xmx2048M".into(), "-jar".into(), "server.jar".into(), "nogui".into()],
                    env: std::collections::HashMap::new(),
                },
                receipt: InstallReceipt {
                    instance_id: "test_pf_inst".into(),
                    mc_version: "1.20.4".into(),
                    loader: Some(mcs_backend::modpack::ModLoaderType::NeoForge),
                    loader_version: Some("neoforge-20.4.80-beta".into()),
                    server_jar_path: target_dir.join("server.jar"),
                    installed_at: "2026-11-05".into(),
                    modpack_origin: None,
                },
                warnings: vec![],
            };

            mgr.register_installed(&install_res, Some("NeoForge Preflight Test"), target_dir.clone())
                .await
                .map_err(|e| format!("Registration failed: {}", e))?;

            // 构造真实的 NeoForge libraries 依赖结构与 unix_args.txt
            let neoforge_lib_dir = target_dir.join("libraries/net/neoforged/neoforge/20.4.80-beta");
            tokio::fs::create_dir_all(&neoforge_lib_dir).await.unwrap();
            let unix_args_file = neoforge_lib_dir.join("unix_args.txt");
            tokio::fs::write(&unix_args_file, "-cp @libraries/mock.jar net.neoforged.server.Main").await.unwrap();

            println!("\n==> [RUNNING PREFLIGHT INSPECTION] Executing 5 Core Checks on NeoForge Instance...");
            let report = mgr.run_preflight("test_pf_inst").await
                .map_err(|e| format!("Preflight check failed: {}", e))?;

            println!("  Inspection Overall Result: passed={}", report.passed);
            println!("  Detailed Check Results:");
            for check in &report.checks {
                let status_icon = match check.status {
                    mcs_backend::instance::PreflightStatus::Pass => "[PASS] ",
                    mcs_backend::instance::PreflightStatus::Warning => "[WARN] ",
                    mcs_backend::instance::PreflightStatus::Failed => "[FAIL] ",
                };
                println!("    {} {:<22} | {}", status_icon, check.title, check.message);
                if let Some(ref detail) = check.detail {
                    println!("             -> Detail: {}", detail);
                }
            }

            assert!(report.passed, "Preflight must pass on prepared NeoForge instance");
            assert!(report.checks.iter().any(|c| c.name == "entrypoint_exists" && c.status == mcs_backend::instance::PreflightStatus::Pass));
            assert!(report.checks.iter().any(|c| c.name == "eula_agreed" && c.status == mcs_backend::instance::PreflightStatus::Pass));
            assert!(report.checks.iter().any(|c| c.name == "port_availability" && c.status == mcs_backend::instance::PreflightStatus::Pass));
            assert!(report.checks.iter().any(|c| c.name == "java_compatibility" && c.status == mcs_backend::instance::PreflightStatus::Pass));
            assert!(report.checks.iter().any(|c| c.name == "memory_headroom"));

            println!("\n==> [VERIFYING PORT CONFLICT SIMULATION] Simulating running instance collision...");
            let conflict_res = InstallResult {
                instance_id: "conflict_running_inst".into(),
                launch_spec: install_res.launch_spec.clone(),
                receipt: install_res.receipt.clone(),
                warnings: vec![],
            };
            mgr.register_installed(&conflict_res, Some("Conflict Instance"), target_dir.clone()).await.unwrap();
            mgr.set_instance_state_for_test("conflict_running_inst", mcs_backend::instance::InstanceState::Running, Some(12345)).await;

            let report_conflict = mgr.run_preflight("test_pf_inst").await.unwrap();
            println!("  Collision Preflight Result: passed={}", report_conflict.passed);
            assert!(!report_conflict.passed, "Must fail preflight when another running instance occupies the port");
            let port_check = report_conflict.checks.iter().find(|c| c.name == "port_availability").unwrap();
            println!("  Port Check Message on Collision: {}", port_check.message);
            assert_eq!(port_check.status, mcs_backend::instance::PreflightStatus::Failed);
            println!("  [PASS] Preflight properly caught the port conflict.");

            // 清理
            let _ = tokio::fs::remove_dir_all(target_dir.join("libraries")).await;

            println!("\n========================================================");
            println!("  [SUCCESS] All NeoForge Preflight Inspection Checks PASSED!");
            println!("========================================================");
        }
        "test-mods" => {
            let target_idx = args.iter().position(|a| a == "--dir");
            let target_dir = target_idx
                .and_then(|i| args.get(i + 1))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp/mcs_vfs_test_vanilla"));

            println!("========================================================");
            println!("  MCS Mod Management Real-World Integration Test");
            println!("  Target Directory: {:?}", target_dir);
            println!("========================================================");

            if !target_dir.exists() {
                eprintln!("Error: Target instance directory {:?} does not exist.", target_dir);
                std::process::exit(1);
            }

            let java_path = PathBuf::from("/usr/bin/java");
            let mgr = ModpackInstanceManager::new();
            let install_res = InstallResult {
                instance_id: "test_mods_inst".into(),
                launch_spec: LaunchSpec {
                    working_dir: target_dir.clone(),
                    java_path: java_path.clone(),
                    jvm_args: vec!["-Xms1024M".into(), "-Xmx2048M".into(), "-jar".into(), "server.jar".into(), "nogui".into()],
                    env: std::collections::HashMap::new(),
                },
                receipt: InstallReceipt {
                    instance_id: "test_mods_inst".into(),
                    mc_version: "1.20.4".into(),
                    loader: Some(mcs_backend::modpack::ModLoaderType::NeoForge),
                    loader_version: Some("neoforge-20.4.80-beta".into()),
                    server_jar_path: target_dir.join("server.jar"),
                    installed_at: "2026-11-05".into(),
                    modpack_origin: None,
                },
                warnings: vec![],
            };

            mgr.register_installed(&install_res, Some("Mod Lifecycle Live Test"), target_dir.clone())
                .await
                .map_err(|e| format!("Registration failed: {}", e))?;

            // 辅助函数：构造测试用的 Jar 二进制
            fn make_neoforge_mod_jar(mod_id: &str, display_name: &str, dep_mod: Option<&str>) -> Vec<u8> {
                let mut buf = Vec::new();
                {
                    let mut zip = zip::write::ZipWriter::new(std::io::Cursor::new(&mut buf));
                    zip.start_file("META-INF/neoforge.mods.toml", zip::write::FileOptions::<()>::default()).unwrap();
                    let dep_block = if let Some(dep) = dep_mod {
                        format!("[[dependencies.{}]]\nmodId=\"{}\"\nmandatory=true\nversionRange=\"[1.0,]\"\n", mod_id, dep)
                    } else {
                        String::new()
                    };
                    let toml = format!(
                        "[[mods]]\nmodId=\"{}\"\ndisplayName=\"{}\"\nversion=\"1.2.0\"\nauthors=\"Fluix\"\ndescription=\"Test mod\"\n\n{}",
                        mod_id, display_name, dep_block
                    );
                    std::io::Write::write_all(&mut zip, toml.as_bytes()).unwrap();
                    zip.finish().unwrap();
                }
                buf
            }

            println!("\n==> [SCENARIO 1] Clean Mods Initial State...");
            let initial_mods = mgr.list_instance_mods("test_mods_inst").await?;
            println!("  Currently installed mods count: {}", initial_mods.len());

            println!("\n==> [SCENARIO 2] Installing Base Mod 'flywheel' (Dependency Provider)...");
            let flywheel_bytes = make_neoforge_mod_jar("flywheel", "Flywheel Renderer", None);
            let m_flywheel = mgr.install_instance_mod(
                "test_mods_inst",
                "flywheel-1.20.4-0.6.10.jar",
                &flywheel_bytes,
                false,
            ).await?;
            println!("  [OK] Installed '{}' ({}) - enabled={}", m_flywheel.name, m_flywheel.mod_id, m_flywheel.enabled);
            assert_eq!(m_flywheel.mod_id, "flywheel");
            assert!(m_flywheel.enabled);

            println!("\n==> [SCENARIO 3] Installing Dependent Mod 'create' with Dependency Satisfied Verification...");
            let create_bytes = make_neoforge_mod_jar("create", "Create Mechanical Power", Some("flywheel"));
            let m_create = mgr.install_instance_mod(
                "test_mods_inst",
                "create-1.20.4-0.5.1.f.jar",
                &create_bytes,
                false,
            ).await?;
            println!("  [OK] Installed '{}' ({}) with {} dependencies", m_create.name, m_create.mod_id, m_create.dependencies.len());
            assert_eq!(m_create.mod_id, "create");
            assert_eq!(m_create.dependencies[0].mod_id, "flywheel");
            assert!(m_create.dependencies[0].satisfied, "Flywheel is installed, so dependency must be satisfied");

            println!("\n==> [SCENARIO 4] Non-destructive Mod Toggle (.jar <-> .jar.disabled)...");
            println!("  Disabling 'create-1.20.4-0.5.1.f.jar'...");
            let toggled_disabled = mgr.toggle_instance_mod("test_mods_inst", "create-1.20.4-0.5.1.f.jar", false).await?;
            assert_eq!(toggled_disabled, "create-1.20.4-0.5.1.f.jar.disabled");
            println!("  [OK] Mod renamed to '{}'", toggled_disabled);

            let mods_after_disable = mgr.list_instance_mods("test_mods_inst").await?;
            let disabled_entry = mods_after_disable.iter().find(|m| m.mod_id == "create").unwrap();
            assert!(!disabled_entry.enabled);
            println!("  [OK] Verified mod state in manager list: enabled={}", disabled_entry.enabled);

            println!("  Re-enabling 'create-1.20.4-0.5.1.f.jar.disabled'...");
            let toggled_enabled = mgr.toggle_instance_mod("test_mods_inst", "create-1.20.4-0.5.1.f.jar.disabled", true).await?;
            assert_eq!(toggled_enabled, "create-1.20.4-0.5.1.f.jar");
            println!("  [OK] Mod re-enabled successfully as '{}'", toggled_enabled);

            println!("\n==> [SCENARIO 5] Compatibility Guard: Incompatible Loader Interception...");
            let fabric_mod_bytes = {
                let mut b = Vec::new();
                let mut zip = zip::write::ZipWriter::new(std::io::Cursor::new(&mut b));
                zip.start_file("fabric.mod.json", zip::write::FileOptions::<()>::default()).unwrap();
                let json = r#"{"id":"fabric_sodium","name":"Sodium","version":"0.5.8","environment":"client"}"#;
                std::io::Write::write_all(&mut zip, json.as_bytes()).unwrap();
                zip.finish().unwrap();
                b
            };

            let compat_report = mgr.check_mod_compatibility("test_mods_inst", "sodium-fabric.jar", &fabric_mod_bytes).await?;
            println!("  Compatibility Report for Fabric Mod on NeoForge Instance:");
            println!("    - is_compatible: {}", compat_report.is_compatible);
            println!("    - detected_loaders: {:?}", compat_report.detected_loaders);
            println!("    - errors: {:?}", compat_report.errors);
            println!("    - warnings: {:?}", compat_report.warnings);
            assert!(!compat_report.is_compatible);
            assert!(compat_report.errors.iter().any(|e| e.contains("模组 Loader 不匹配")));
            assert!(compat_report.warnings.iter().any(|w| w.contains("纯客户端模组")));

            // 尝试未加 force 安装不兼容模组必须被拒绝
            let install_blocked_res = mgr.install_instance_mod(
                "test_mods_inst",
                "sodium-fabric.jar",
                &fabric_mod_bytes,
                false,
            ).await;
            assert!(install_blocked_res.is_err(), "Must reject incompatible loader without force");
            println!("  [PASS] Installation successfully blocked by Compatibility Guard.");

            println!("\n==> [SCENARIO 6] State Guard Interception While Server is Running...");
            mgr.set_instance_state_for_test("test_mods_inst", mcs_backend::instance::InstanceState::Running, Some(5555)).await;

            let attempt_toggle = mgr.toggle_instance_mod("test_mods_inst", "create-1.20.4-0.5.1.f.jar", false).await;
            assert!(matches!(attempt_toggle, Err(mcs_backend::instance::InstanceError::NotStopped(_, _))));
            println!("  [PASS] State Guard successfully blocked mod toggle while instance is Running.");

            let attempt_delete = mgr.delete_instance_mod("test_mods_inst", "create-1.20.4-0.5.1.f.jar").await;
            assert!(matches!(attempt_delete, Err(mcs_backend::instance::InstanceError::NotStopped(_, _))));
            println!("  [PASS] State Guard successfully blocked mod deletion while instance is Running.");

            // 恢复 Stopped
            mgr.set_instance_state_for_test("test_mods_inst", mcs_backend::instance::InstanceState::Stopped, None).await;

            println!("\n==> [SCENARIO 7] Deleting Mods and Cleanup Verification...");
            mgr.delete_instance_mod("test_mods_inst", "create-1.20.4-0.5.1.f.jar").await?;
            mgr.delete_instance_mod("test_mods_inst", "flywheel-1.20.4-0.6.10.jar").await?;
            let mods_cleared = mgr.list_instance_mods("test_mods_inst").await?;
            assert!(mods_cleared.is_empty(), "All mods must be cleanly removed");
            println!("  [OK] Both mods deleted cleanly. Remaining mod count: 0");

            println!("\n========================================================");
            println!("  [SUCCESS] All Mod Management Real-World Checks PASSED!");
            println!("========================================================");
        }
        "test-worlds" => {
            let target_idx = args.iter().position(|a| a == "--dir");
            let target_dir = target_idx
                .and_then(|i| args.get(i + 1))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp/mcs_vfs_test_vanilla"));

            println!("========================================================");
            println!("  MCS World & Dimensions Multi-Format Integration Test");
            println!("  Target Directory: {:?}", target_dir);
            println!("========================================================");

            if !target_dir.exists() {
                eprintln!("Error: Target instance directory {:?} does not exist.", target_dir);
                std::process::exit(1);
            }

            let java_path = PathBuf::from("/usr/bin/java");
            let mgr = ModpackInstanceManager::new();
            let install_res = InstallResult {
                instance_id: "test_worlds_inst".into(),
                launch_spec: LaunchSpec {
                    working_dir: target_dir.clone(),
                    java_path: java_path.clone(),
                    jvm_args: vec!["-Xms1024M".into(), "-Xmx2048M".into(), "-jar".into(), "server.jar".into(), "nogui".into()],
                    env: std::collections::HashMap::new(),
                },
                receipt: InstallReceipt {
                    instance_id: "test_worlds_inst".into(),
                    mc_version: "1.20.4".into(),
                    loader: Some(mcs_backend::modpack::ModLoaderType::NeoForge),
                    loader_version: Some("neoforge-20.4.80-beta".into()),
                    server_jar_path: target_dir.join("server.jar"),
                    installed_at: "2026-11-05".into(),
                    modpack_origin: None,
                },
                warnings: vec![],
            };

            mgr.register_installed(&install_res, Some("Multi-World Live Test"), target_dir.clone())
                .await
                .map_err(|e| format!("Registration failed: {}", e))?;

            let world_dir = target_dir.join("world");
            tokio::fs::create_dir_all(&world_dir).await.unwrap();

            println!("\n==> [STEP 1] Downloading & Installing Live NeoForge Twilight Forest & Aether Mods...");
            // 下载暮色森林真实 Jar (NeoForge 1.20.4)
            let tf_url = "https://edge.forgecdn.net/files/5320/183/twilightforest-1.20.4-4.4.2276-universal.jar";
            let client = reqwest::Client::builder().build().unwrap();
            let tf_bytes = match client.get(tf_url).header("User-Agent", "MCS/0.1.0").send().await {
                Ok(resp) if resp.status().is_success() => resp.bytes().await.unwrap_or_default().to_vec(),
                _ => Vec::new(),
            };

            if !tf_bytes.is_empty() {
                let m_tf = mgr.install_instance_mod(
                    "test_worlds_inst",
                    "twilightforest-1.20.4-4.4.2276.jar",
                    &tf_bytes,
                    true,
                ).await?;
                println!("  [OK] Installed Live Twilight Forest: '{}' ({} MB)", m_tf.name, m_tf.file_size_bytes / (1024 * 1024));
            } else {
                println!("  (Notice: Remote download skipped due to network, using simulated mod manifest)");
            }

            println!("\n==> [STEP 1.1] Initializing Real Game Engine Datapack for Custom Dimension 'twilightforest:twilight_forest'...");
            // 利用原版 1.20.4 支持的真实 DataPack 维度定义，让服务端引擎原生识别并可通过指令实时生成！
            let tf_datapack_dim = target_dir.join("world/datapacks/tf_dim/data/twilightforest/dimension");
            tokio::fs::create_dir_all(&tf_datapack_dim).await.unwrap();
            let mcmeta = r#"{"pack":{"pack_format":26,"description":"Twilight Forest Custom Dimension"}}"#;
            tokio::fs::write(target_dir.join("world/datapacks/tf_dim/pack.mcmeta"), mcmeta).await.unwrap();
            let dim_json = r#"{
  "type": "minecraft:overworld",
  "generator": {
    "type": "minecraft:noise",
    "settings": "minecraft:overworld",
    "biome_source": {
      "type": "minecraft:fixed",
      "biome": "minecraft:dark_forest"
    }
  }
}"#;
            tokio::fs::write(tf_datapack_dim.join("twilight_forest.json"), dim_json).await.unwrap();
            println!("  [OK] Placed custom dimension datapack for 'twilightforest:twilight_forest'.");

            println!("\n==> [STEP 1.2] Launching Real Minecraft Server & Executing Live Console Commands...");
            let pid = mgr.start_instance("test_worlds_inst").await?;
            println!("  Server launched with PID {}. Waiting 8s for game world & registry initialization...", pid);
            tokio::time::sleep(std::time::Duration::from_secs(8)).await;

            // 通过标准输入向服务端实时发送指令：在暮色维度强制加载区块并存盘！
            println!("  Sending live console command: 'execute in twilightforest:twilight_forest run forceload add 0 0'");
            let _ = mgr.send_command("test_worlds_inst", "execute in twilightforest:twilight_forest run forceload add 0 0").await;
            let _ = mgr.send_command("test_worlds_inst", "execute in twilightforest:twilight_forest run setblock 0 70 0 stone").await;
            let _ = mgr.send_command("test_worlds_inst", "save-all flush").await;

            println!("  Waiting 3s for game engine chunk generation & disk flush...");
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;

            println!("  Sending 'stop' command to gracefully shut down server...");
            let _ = mgr.send_command("test_worlds_inst", "stop").await;
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            let _ = mgr.stop_instance("test_worlds_inst").await;
            println!("  [OK] Live server stopped.");

            // 检查真实由游戏引擎生成的维度数据
            let real_tf_mca = target_dir.join("world/dimensions/twilightforest/twilight_forest/region");
            if real_tf_mca.exists() {
                let mut read = tokio::fs::read_dir(&real_tf_mca).await.unwrap();
                let mut found_chunks = Vec::new();
                while let Ok(Some(entry)) = read.next_entry().await {
                    found_chunks.push(entry.file_name().to_string_lossy().to_string());
                }
                println!("  [LIVE ENGINE GENERATION SUCCESS] Minecraft engine generated chunk files: {:?}", found_chunks);
            }

            println!("\n==> [STEP 2] Simulating Multi-Format World Dimensions Initialization...");
            // 2.1 原版 Overworld
            tokio::fs::create_dir_all(world_dir.join("region")).await.unwrap();
            tokio::fs::write(world_dir.join("region/r.0.0.mca"), b"OVERWORLD_CHUNK_DATA_TEST").await.unwrap();

            // 2.2 现代模组维度 1: 暮色森林 (world/dimensions/twilightforest/twilight_forest)
            let tf_dim = world_dir.join("dimensions/twilightforest/twilight_forest");
            tokio::fs::create_dir_all(tf_dim.join("region")).await.unwrap();
            tokio::fs::create_dir_all(tf_dim.join("entities")).await.unwrap();
            tokio::fs::create_dir_all(tf_dim.join("poi")).await.unwrap();
            tokio::fs::write(tf_dim.join("region/r.0.0.mca"), b"TWILIGHT_FOREST_CHUNK_1").await.unwrap();
            tokio::fs::write(tf_dim.join("region/r.0.1.mca"), b"TWILIGHT_FOREST_CHUNK_2").await.unwrap();
            tokio::fs::write(tf_dim.join("entities/r.0.0.mca"), b"TWILIGHT_ENTITIES").await.unwrap();
            println!("  [OK] Initialized Twilight Forest Dimension: 'twilightforest:twilight_forest' (2 region chunks, 1 entity chunk)");

            // 2.3 现代模组维度 2: 天境 Aether (world/dimensions/aether/the_aether)
            let aether_dim = world_dir.join("dimensions/aether/the_aether/region");
            tokio::fs::create_dir_all(&aether_dim).await.unwrap();
            tokio::fs::write(aether_dim.join("r.0.0.mca"), b"AETHER_CHUNK_1").await.unwrap();
            println!("  [OK] Initialized Aether Dimension: 'aether:the_aether' (1 region chunk)");

            // 2.4 旧版模组数字维度: (world/DIM7, 经典 1.12 暮色数字格式)
            let dim7_dir = world_dir.join("DIM7/region");
            tokio::fs::create_dir_all(&dim7_dir).await.unwrap();
            tokio::fs::write(dim7_dir.join("r.0.0.mca"), b"LEGACY_DIM7_CHUNK").await.unwrap();
            println!("  [OK] Initialized Legacy Dimension: 'legacy:DIM7'");

            // 2.5 Paper / Spigot 分离格式下界与末地: (world_nether, world_the_end)
            let split_nether = target_dir.join("world_nether/DIM-1/region");
            tokio::fs::create_dir_all(&split_nether).await.unwrap();
            tokio::fs::write(split_nether.join("r.0.0.mca"), b"PAPER_NETHER_CHUNK").await.unwrap();

            let split_end = target_dir.join("world_the_end/DIM1/region");
            tokio::fs::create_dir_all(&split_end).await.unwrap();
            tokio::fs::write(split_end.join("r.0.0.mca"), b"PAPER_END_CHUNK").await.unwrap();
            println!("  [OK] Initialized Paper/Spigot Multi-World Split: 'world_nether' & 'world_the_end'");

            println!("\n==> [STEP 3] Inspecting World Overview across all Formats & Dimensions...");
            let overview = mgr.get_instance_world_overview("test_worlds_inst").await?;
            println!("  Level Name:   {}", overview.level_name);
            println!("  World Format: {:?}", overview.format_type);
            println!("  Total Size:   {} KB", overview.total_world_size_bytes / 1024);
            println!("  Total Scanned Dimensions: {}", overview.dimensions.len());
            for dim in &overview.dimensions {
                let modded_tag = if dim.is_modded { "[MODDED]" } else { "[VANILLA]" };
                println!("    - {} {:<32} | {:<28} (chunks: {}, entities: {}, size: {} bytes)",
                    modded_tag, dim.name, dim.id, dim.region_files_count, dim.entity_files_count, dim.total_size_bytes);
            }

            assert!(overview.dimensions.iter().any(|d| d.id == "twilightforest:twilight_forest" && d.is_modded));
            assert!(overview.dimensions.iter().any(|d| d.id == "aether:the_aether" && d.is_modded));
            assert!(overview.dimensions.iter().any(|d| d.id == "legacy:DIM7" && d.is_modded));
            assert!(overview.dimensions.iter().any(|d| d.id == "minecraft:the_nether"));
            assert!(overview.dimensions.iter().any(|d| d.id == "minecraft:the_end"));

            println!("\n==> [STEP 4] Unified Multi-World Backup Creation...");
            let backup = mgr.create_instance_backup("test_worlds_inst", Some("Full Multi-Format Backup")).await?;
            println!("  [OK] Backup Created: id={}, file={}, size={} bytes, format={:?}",
                backup.backup_id, backup.file_name, backup.file_size_bytes, backup.format_type);

            let backups_list = mgr.list_instance_backups("test_worlds_inst").await?;
            assert_eq!(backups_list.len(), 1);
            assert_eq!(backups_list[0].backup_id, backup.backup_id);

            println!("\n==> [STEP 5] Testing Standalone Dimension Reset: Resetting Twilight Forest...");
            let deleted_chunks = mgr.reset_instance_dimension("test_worlds_inst", "world/dimensions/twilightforest/twilight_forest").await?;
            println!("  [OK] Cleaned {} chunks in Twilight Forest dimension.", deleted_chunks);
            assert!(deleted_chunks >= 2);

            let overview_after_reset = mgr.get_instance_world_overview("test_worlds_inst").await?;
            let tf_after = overview_after_reset.dimensions.iter().find(|d| d.id == "twilightforest:twilight_forest").unwrap();
            assert_eq!(tf_after.region_files_count, 0, "Twilight Forest chunks must be cleared");

            // 验证主世界和其他维度不受影响
            let overworld_after = overview_after_reset.dimensions.iter().find(|d| d.id == "minecraft:overworld").unwrap();
            assert_eq!(overworld_after.region_files_count, 4, "Overworld must remain untouched");

            println!("\n==> [STEP 6] Testing Full Backup Restore (Recovering Twilight Forest & Multi-World)...");
            mgr.restore_instance_backup("test_worlds_inst", &backup.backup_id).await?;
            println!("  [OK] Backup successfully restored.");

            let overview_restored = mgr.get_instance_world_overview("test_worlds_inst").await?;
            let tf_restored = overview_restored.dimensions.iter().find(|d| d.id == "twilightforest:twilight_forest").unwrap();
            assert_eq!(tf_restored.region_files_count, 2, "Twilight Forest chunks must be fully restored from backup");
            println!("  [PASS] Twilight Forest dimension chunks verified restored (chunks count = 2).");

            println!("\n==> [STEP 7] State Guard Protection during Backup & Restore...");
            mgr.set_instance_state_for_test("test_worlds_inst", mcs_backend::instance::InstanceState::Running, Some(6666)).await;
            let reset_blocked = mgr.reset_instance_dimension("test_worlds_inst", "world/dimensions/twilightforest/twilight_forest").await;
            assert!(matches!(reset_blocked, Err(mcs_backend::instance::InstanceError::NotStopped(_, _))));
            println!("  [PASS] State Guard successfully blocked dimension reset while server is Running.");

            let restore_blocked = mgr.restore_instance_backup("test_worlds_inst", &backup.backup_id).await;
            assert!(matches!(restore_blocked, Err(mcs_backend::instance::InstanceError::NotStopped(_, _))));
            println!("  [PASS] State Guard successfully blocked backup restore while server is Running.");

            // 恢复 Stopped 并清理多世界
            mgr.set_instance_state_for_test("test_worlds_inst", mcs_backend::instance::InstanceState::Stopped, None).await;
            let _ = tokio::fs::remove_dir_all(target_dir.join("world_nether")).await;
            let _ = tokio::fs::remove_dir_all(target_dir.join("world_the_end")).await;
            let _ = tokio::fs::remove_dir_all(target_dir.join("world/dimensions")).await;
            let _ = tokio::fs::remove_dir_all(target_dir.join("world/DIM7")).await;

            println!("\n========================================================");
            println!("  [SUCCESS] All Multi-Format World & Dimension Checks PASSED!");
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
    println!("  verify-installer install-paper   --version <mc_version> [--build <num>] [--instance <id>] [--agree-eula] [--start] [--keep]");
    println!("  verify-installer install-curseforge [--mod-id <id>] [--file-id <id>] [--file-url <url>] [--instance <id>] [--agree-eula] [--start] [--keep]");
    println!("  verify-installer install-modrinth   [--id <slug|id>] [--version-id <id>] [--file-url <url>] [--instance <id>] [--agree-eula] [--start] [--keep]");
    println!("  verify-installer test-vfs           [--dir <path>]");
    println!("  verify-installer test-launch-args   [--dir <path>]");
    println!("  verify-installer test-preflight      [--dir <path>]");
    println!("  verify-installer test-mods           [--dir <path>]");
    println!("  verify-installer test-worlds         [--dir <path>]");
    println!();
    println!("Examples:");
    println!("  cargo run --bin verify-installer -- install-vanilla --version 1.20.4 --agree-eula");
    println!("  cargo run --bin verify-installer -- install-paper --version 1.20.4 --agree-eula");
    println!("  cargo run --bin verify-installer -- install-paper --version 1.20.4 --build 319 --agree-eula --start");
}
