use mcs_backend::jvm::{
    AdoptiumReleaseProvider, ArchiveDownloader, DefaultJvmRuleEngine, DownloadProgress,
    InMemoryJvmStore, JvmManager, SystemProcessProbe,
};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();

    if args.len() < 2 || args.contains(&"--help".to_string()) || args.contains(&"-h".to_string()) {
        print_usage();
        return Ok(());
    }

    let mode = args[1].as_str();

    match mode {
        "--probe" => {
            if args.len() < 3 {
                eprintln!("Error: Missing java binary path to probe.");
                eprintln!("Usage: verify-jvm --probe <path_to_java>");
                std::process::exit(1);
            }
            let path = PathBuf::from(&args[2]);
            println!("==> Probing Java binary at: {:?}", path);
            let probe = SystemProcessProbe::new();
            use mcs_backend::jvm::JvmProbe;
            match probe.probe(&path).await {
                Ok(runtime) => {
                    println!("[SUCCESS] Detected JVM Runtime:");
                    println!("{}", serde_json::to_string_pretty(&runtime)?);
                }
                Err(e) => {
                    eprintln!("[FAILED] Probe failed: {}", e);
                    std::process::exit(1);
                }
            }
        }
        "--query" => {
            let major: u32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(17);
            let os = if cfg!(target_os = "windows") { "windows" } else if cfg!(target_os = "macos") { "mac" } else { "linux" };
            let arch = std::env::consts::ARCH;

            println!("==> Querying Adoptium API for Java {} ({}/{})", major, os, arch);
            let provider = AdoptiumReleaseProvider::default();
            use mcs_backend::jvm::JvmReleaseProvider;
            match provider.query_release(major, os, arch).await {
                Ok(asset) => {
                    println!("[SUCCESS] Remote Asset Found:");
                    println!("  Vendor:          {}", asset.vendor);
                    println!("  Version:         {}", asset.full_version);
                    println!("  Download URL:    {}", asset.download_url);
                    println!("  SHA256 Checksum: {}", asset.checksum_sha256);
                    println!("  File Size:       {:.2} MB ({} bytes)", asset.file_size as f64 / 1024.0 / 1024.0, asset.file_size);
                }
                Err(e) => {
                    eprintln!("[FAILED] Query failed: {}", e);
                    std::process::exit(1);
                }
            }
        }
        "--download" => {
            let major: u32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(17);
            let keep = args.contains(&"--keep".to_string());
            
            // 是否有指定路径
            let custom_dir_idx = args.iter().position(|a| a == "--dir");
            let target_parent_dir = if let Some(idx) = custom_dir_idx {
                args.get(idx + 1).map(PathBuf::from).expect("Missing path after --dir")
            } else {
                std::env::temp_dir().join(format!("mcs_verify_runtimes_{}", std::process::id()))
            };

            let os = if cfg!(target_os = "windows") { "windows" } else if cfg!(target_os = "macos") { "mac" } else { "linux" };
            let arch = std::env::consts::ARCH;

            println!("========================================================");
            println!("  MCS JVM End-to-End Real Verification Pipeline");
            println!("  Target: Java {} | OS: {} | Arch: {}", major, os, arch);
            println!("  Runtimes Root Dir: {:?}", target_parent_dir);
            println!("  Keep files:        {}", keep);
            println!("========================================================");

            let store = Arc::new(InMemoryJvmStore::new());
            let probe = Arc::new(SystemProcessProbe::new());
            let rule_engine = Arc::new(DefaultJvmRuleEngine::new());
            let release_provider = Arc::new(AdoptiumReleaseProvider::default());
            let downloader = Arc::new(ArchiveDownloader::new());

            let manager = JvmManager::new(
                store.clone(),
                probe.clone(),
                rule_engine.clone(),
                release_provider.clone(),
                downloader.clone(),
                target_parent_dir.clone(),
            );

            let (tx, mut rx) = mpsc::channel::<DownloadProgress>(20);

            // 异步打印流式进度条
            let progress_task = tokio::spawn(async move {
                let mut last_pct = 0.0;
                while let Some(prog) = rx.recv().await {
                    if prog.percent - last_pct >= 5.0 || prog.percent >= 99.9 {
                        print!(
                            "\r  [Downloading & Verifying] [{:<20}] {:.1}% ({:.1}/{:.1} MB)",
                            "=".repeat((prog.percent / 5.0).min(20.0) as usize),
                            prog.percent,
                            prog.downloaded_bytes as f64 / 1024.0 / 1024.0,
                            prog.total_bytes as f64 / 1024.0 / 1024.0
                        );
                        use std::io::Write;
                        let _ = std::io::stdout().flush();
                        last_pct = prog.percent;
                    }
                }
                println!();
            });

            let start_time = std::time::Instant::now();
            println!("\n==> Initiating JvmManager::ensure_version({})...", major);
            let result = manager.ensure_version(major, Some(tx)).await;
            let _ = progress_task.await;

            let runtime = match result {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("\n[ERROR] Pipeline failed: {}", e);
                    if !keep {
                        let _ = tokio::fs::remove_dir_all(&target_parent_dir).await;
                    }
                    std::process::exit(1);
                }
            };

            let elapsed = start_time.elapsed().as_secs_f64();
            println!("  Pipeline completed in {:.2}s", elapsed);

            println!("\n==> Verification Output (from JvmManager & JvmProbe):");
            println!("  Display Name:           {}", runtime.display_name);
            println!("  ID:                     {}", runtime.id);
            println!("  Source:                 {:?}", runtime.source);
            println!("  Detected Major Version: {}", runtime.major_version);
            println!("  Full Version String:    {}", runtime.full_version);
            println!("  Vendor:                 {}", runtime.vendor);
            println!("  Architecture:           {}", runtime.architecture);
            println!("  Is JDK:                 {}", runtime.is_jdk);
            println!("  Java Binary Path:       {:?}", runtime.java_path);
            println!("  Home Directory:         {:?}", runtime.home_path);

            assert_eq!(runtime.major_version, major, "Installed major version does not match requested!");
            assert!(runtime.java_path.exists(), "Target java binary must exist on disk!");

            // 再次验证 store 中是否已登记
            let list = manager.list_runtimes().await?;
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].id, runtime.id);
            println!("  Registered in JvmStore: YES");

            if keep {
                println!("\n  Kept installed JVM files at: {:?}", target_parent_dir);
            } else {
                tokio::fs::remove_dir_all(&target_parent_dir).await?;
                println!("\n  Temporary directory automatically cleaned up: {:?}", target_parent_dir);
            }

            println!("\n========================================================");
            println!("  [SUCCESS] Real JVM Pipeline Verification PASSED!");
            println!("========================================================");
        }
        _ => {
            eprintln!("Unknown command: {}", mode);
            print_usage();
            std::process::exit(1);
        }
    }

    Ok(())
}

fn print_usage() {
    println!("MCS JVM Runtime Verification CLI");
    println!("Usage:");
    println!("  verify-jvm --query <major>             Query Adoptium API for metadata (e.g. 17, 21)");
    println!("  verify-jvm --probe <path_to_java>      Probe and parse an existing java executable");
    println!("  verify-jvm --download <major> [--keep] Real download, sha256 check, extract & self-check");
    println!();
    println!("Examples:");
    println!("  cargo run --bin verify-jvm -- --query 17");
    println!("  cargo run --bin verify-jvm -- --probe /data/runtimes/java/jdk/bin/java");
    println!("  cargo run --bin verify-jvm -- --download 17");
    println!("  cargo run --bin verify-jvm -- --download 21 --keep --dir /tmp/mcs-verification/runtimes/java");
}
