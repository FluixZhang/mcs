//! Read-only network/archive verification. Never executes an uploaded script or
//! registers/starts an instance. DEST must point into a disposable test directory.
use mcs_backend::{fetcher::{ArtifactFetcher, ArtifactDownloadOptions, UnifiedArtifactFetcher}, config::InMemoryConfigStore};
use std::{path::PathBuf, sync::{Arc, Mutex}, time::{Instant, Duration}};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 4 { return Err("usage: verify_archive_download URL SHA1 DEST (disposable test directory)".into()) }
    let started = Instant::now();
    let dest = PathBuf::from(&args[3]);
    let fetcher = UnifiedArtifactFetcher::new(Arc::new(InMemoryConfigStore::new()), None);
    let last = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(10)));
    fetcher.fetch_artifact_with_options(&args[1], Some(("sha1", &args[2])), "verification.zip", &dest,
        Some(Box::new(move |current, total| {
            let mut last = last.lock().unwrap();
            if last.elapsed() >= Duration::from_secs(10) || (total > 0 && current >= total) {
                println!("download {:.2} / {:.2} MB", current as f64 / 1048576.0, total as f64 / 1048576.0);
                *last = Instant::now();
            }
        })), ArtifactDownloadOptions { max_bytes: 2048 * 1024 * 1024, log: Some(Arc::new(|m| println!("{m}"))), cancelled: None, ..Default::default() }
    ).await?;
    println!("download_verified bytes={} elapsed_secs={:.2}", std::fs::metadata(&dest)?.len(), started.elapsed().as_secs_f64());
    // Read all ZIP entries to verify CRC/stream integrity, without materializing
    // or executing any archive content. Production extraction has its own guards.
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&dest)?)?;
    let entries = zip.len();
    if entries > 20_000 { return Err("archive has too many entries".into()) }
    let mut bytes = 0u64;
    for i in 0..entries {
        let mut entry = zip.by_index(i)?;
        if entry.enclosed_name().is_none() { return Err("unsafe archive path".into()) }
        if entry.size() > 512 * 1024 * 1024 { return Err("archive entry exceeds per-file bound".into()) }
        let read = std::io::copy(&mut entry, &mut std::io::sink())?;
        bytes = bytes.checked_add(read).ok_or("archive size overflow")?;
        if bytes > 2 * 1024 * 1024 * 1024 { return Err("archive exceeds aggregate extraction bound".into()) }
    }
    println!("zip_full_read_ok entries={entries} bytes={bytes} elapsed_secs={:.2}", started.elapsed().as_secs_f64());
    Ok(())
}
