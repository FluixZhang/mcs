use mcs_backend::config::{ConfigStore, InMemoryConfigStore};
use mcs_backend::fetcher::{
    ArtifactCacheStore, DiskCasArtifactCache, ArtifactFetcher, ModpackFetcherConfigDef,
    ReqwestModpackFetcher,
};
use mcs_backend::config::traits::ConfigurableComponent;
use mcs_backend::modpack::{ModLoaderType, ModpackProvider, ModpackSearchQuery};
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

    let config_store = Arc::new(InMemoryConfigStore::new());
    let fetcher_def = ModpackFetcherConfigDef;
    config_store
        .register_schema(fetcher_def.namespace(), fetcher_def.config_schema())
        .await?;

    match command {
        "search" => {
            let kw_idx = args.iter().position(|a| a == "--keyword" || a == "-k");
            let keyword = kw_idx.and_then(|i| args.get(i + 1)).map(|s| s.as_str());

            let loader_idx = args.iter().position(|a| a == "--loader" || a == "-l");
            let loader = loader_idx.and_then(|i| args.get(i + 1)).and_then(|s| match s.to_lowercase().as_str() {
                "neoforge" => Some(ModLoaderType::NeoForge),
                "forge" => Some(ModLoaderType::Forge),
                "fabric" => Some(ModLoaderType::Fabric),
                "quilt" => Some(ModLoaderType::Quilt),
                _ => None,
            });

            let ver_idx = args.iter().position(|a| a == "--version" || a == "-v");
            let game_version = ver_idx.and_then(|i| args.get(i + 1)).map(|s| s.clone());

            let query = ModpackSearchQuery {
                keyword: keyword.map(|s| s.to_string()),
                provider: Some(ModpackProvider::Modrinth),
                game_version,
                loader,
                sort_by: Default::default(),
                category: None,
                offset: 0,
                limit: 5,
            };

            println!("========================================================");
            println!("  Modpack Search Scenario (Modrinth API)");
            println!("  Keyword:      {:?}", query.keyword);
            println!("  Loader:       {:?}", query.loader);
            println!("  MC Version:   {:?}", query.game_version);
            println!("========================================================");

            let fetcher = ReqwestModpackFetcher::new(config_store, None);
            let start = std::time::Instant::now();
            let result = fetcher.search_modpacks(&query).await?;
            let elapsed = start.elapsed().as_secs_f64();

            println!("\n[SUCCESS] Found {} total hits (returned {} in {:.2}s):", result.total, result.hits.len(), elapsed);
            for (idx, hit) in result.hits.iter().enumerate() {
                println!(
                    "  [{}] {} (ID: {})",
                    idx + 1,
                    hit.name,
                    hit.id
                );
                println!("      Slug:        {}", hit.slug);
                println!("      Downloads:   {}", hit.download_count);
                println!("      Loaders:     {:?}", hit.loaders);
                println!("      MC Versions: {:?}", &hit.game_versions[0..hit.game_versions.len().min(4)]);
                println!("      Summary:     {}", hit.summary);
                println!();
            }
        }
        "detail" => {
            let id_idx = args.iter().position(|a| a == "--id");
            let raw_id = id_idx.and_then(|i| args.get(i + 1)).expect("Missing --id <slug_or_id>");

            println!("========================================================");
            println!("  Modpack Detail Scenario (Modrinth API)");
            println!("  Target ID: {}", raw_id);
            println!("========================================================");

            let fetcher = ReqwestModpackFetcher::new(config_store, None);
            let start = std::time::Instant::now();
            let detail = fetcher.get_modpack_detail(ModpackProvider::Modrinth, raw_id).await?;
            let elapsed = start.elapsed().as_secs_f64();

            println!("\n[SUCCESS] Detail retrieved in {:.2}s:", elapsed);
            println!("  Title:       {}", detail.summary.name);
            println!("  Slug:        {}", detail.summary.slug);
            println!("  Downloads:   {}", detail.summary.download_count);
            println!("  Versions:    {} available versions", detail.versions.len());
            if let Some(first_v) = detail.versions.first() {
                println!("  Latest Ver:  {} ({})", first_v.version_name, first_v.version_number);
                println!("  Primary File:{} (Size: {:.2} MB)", first_v.primary_file.filename, first_v.primary_file.size_bytes as f64 / 1024.0 / 1024.0);
                println!("  Download URL:{}", first_v.primary_file.download_url.as_deref().unwrap_or("None"));
                println!("  Hashes:      {:?}", first_v.primary_file.hashes);
            }
        }
        "download" => {
            let url_idx = args.iter().position(|a| a == "--url");
            let url = url_idx.and_then(|i| args.get(i + 1)).expect("Missing --url <url>");

            let hash_idx = args.iter().position(|a| a == "--hash");
            let hash_raw = hash_idx.and_then(|i| args.get(i + 1)).expect("Missing --hash <algo:value>");
            let hash_parts: Vec<&str> = hash_raw.splitn(2, ':').collect();
            if hash_parts.len() != 2 {
                eprintln!("Invalid hash format. Use <algo:hex> e.g. sha1:7849... or sha256:8b9b...");
                std::process::exit(1);
            }
            let expected_hash = (hash_parts[0], hash_parts[1]);

            let dest_idx = args.iter().position(|a| a == "--dest");
            let dest_path = dest_idx.and_then(|i| args.get(i + 1)).map(PathBuf::from).expect("Missing --dest <file_path>");

            let cache_dir_idx = args.iter().position(|a| a == "--cache-dir");
            let cache_dir = cache_dir_idx.and_then(|i| args.get(i + 1)).map(PathBuf::from).unwrap_or_else(|| {
                std::env::temp_dir().join(format!("mcs_verify_cache_{}", std::process::id()))
            });

            println!("========================================================");
            println!("  CAS Content-Addressable Cache Download Scenario");
            println!("  URL:         {}", url);
            println!("  Hash:        {}:{}", expected_hash.0, expected_hash.1);
            println!("  Destination: {:?}", dest_path);
            println!("  Cache Pool:  {:?}", cache_dir);
            println!("========================================================");

            let cache = Arc::new(DiskCasArtifactCache::new(cache_dir.clone()));
            let fetcher = ReqwestModpackFetcher::new(config_store.clone(), Some(cache.clone()));

            // 第 1 次调用：应该 Cache MISS 并从网络下载，存入 CAS 缓存
            println!("\n[Pass 1] First Request (expecting CAS Cache MISS)...");
            let t1 = std::time::Instant::now();
            let p1 = fetcher.fetch_artifact(url, Some(expected_hash), "artifact.bin", &dest_path).await?;
            let d1 = t1.elapsed().as_secs_f64();
            println!("  Pass 1 Finished in {:.3}s (delivered to {:?})", d1, p1);
            println!("  File size on disk: {} bytes", tokio::fs::metadata(&dest_path).await?.len());
            println!("  CAS Cache pool total size: {} bytes", cache.current_size().await?);

            // 清理目标文件，准备测试第 2 次直接从本地缓存秒级提取
            tokio::fs::remove_file(&dest_path).await?;

            // 第 2 次调用：应该 Cache HIT，零网络请求，瞬间完成！
            println!("\n[Pass 2] Second Request with identical hash (expecting CAS Cache HIT)...");
            let t2 = std::time::Instant::now();
            let p2 = fetcher.fetch_artifact(url, Some(expected_hash), "artifact.bin", &dest_path).await?;
            let d2 = t2.elapsed().as_secs_f64();
            println!("  Pass 2 Finished in {:.4}s (delivered to {:?})", d2, p2);
            assert!(dest_path.exists());
            println!("  Speedup ratio: {:.1}x faster!", (d1 / d2.max(0.0001)));

            // 清理临时缓存池
            if !args.contains(&"--keep".to_string()) {
                let _ = tokio::fs::remove_dir_all(&cache_dir).await;
                let _ = tokio::fs::remove_file(&dest_path).await;
                println!("\n  Temporary cache pool cleaned: {:?}", cache_dir);
            }

            println!("\n========================================================");
            println!("  [SUCCESS] CAS Cache Verification Passed!");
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
    println!("MCS ModpackFetcher & CAS Cache Verification CLI");
    println!("Usage:");
    println!("  verify-fetcher search --keyword <kw> [--loader <loader>] [--version <ver>]");
    println!("  verify-fetcher detail --id <slug_or_id>");
    println!("  verify-fetcher download --url <url> --hash <algo:hex> --dest <path> [--cache-dir <dir>] [--keep]");
    println!();
    println!("Examples:");
    println!("  cargo run --bin verify-fetcher -- search --keyword create --loader neoforge --version 1.20.1");
    println!("  cargo run --bin verify-fetcher -- detail --id create_plus");
}
