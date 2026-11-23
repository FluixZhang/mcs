//! Explicitly invoked, key-free CDN transport probe. No API, instance, extraction,
//! or game launch. Run only with the owner's cargo/network verification approval.
//! Creates a new direct child under /data/srv/build/mcs/.test-data/verification/mod-management.
use mcs_backend::{
    config::InMemoryConfigStore,
    fetcher::{types::OfficialArtifactOrigin, ArtifactDownloadOptions, ArtifactFetcher, FetcherError, UnifiedArtifactFetcher},
};
use sha2::{Digest, Sha256};
use std::{io::Read, path::Path, sync::{Arc, Mutex}, time::Duration};

const LIMIT: u64 = 256 * 1024 * 1024;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let id = args.next().ok_or("usage: verify_official_cdn NEW_RUN_ID PUBLIC_CF_EDGE_ARCHIVE_URL")?;
    let url = args.next().ok_or("supply a current, published public CF edge archive URL; no guessed default is used")?;
    if args.next().is_some() { return Err("unexpected extra argument".into()); }
    let parsed = reqwest::Url::parse(&url)?;
    if parsed.scheme() != "https" || parsed.host_str() != Some("edge.forgecdn.net")
        || parsed.port_or_known_default() != Some(443) || !parsed.username().is_empty()
        || parsed.password().is_some() || parsed.query().is_some() || parsed.fragment().is_some()
        || !parsed.path().starts_with("/files/") {
        return Err("probe requires a public HTTPS/443 CF edge /files/ URL without credentials, query or fragment".into());
    }
    if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err("run ID must contain only ASCII letters, digits, and hyphens".into());
    }
    let root = Path::new("/data/srv/build/mcs/.test-data/verification/mod-management");
    if root.canonicalize()?.as_path() != root {
        return Err("verification base must exist without a symlink alias".into());
    }
    let dir = root.join(format!("official-cdn-{id}"));
    std::fs::create_dir(&dir)?; // Refuse to reuse or overwrite an earlier run.
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured = logs.clone();
    let options = ArtifactDownloadOptions {
        max_bytes: LIMIT,
        official_origin: Some(OfficialArtifactOrigin::CurseForge),
        log: Some(Arc::new(move |message| { println!("{message}"); captured.lock().unwrap().push(message); })),
        ..Default::default()
    };
    let fetcher = UnifiedArtifactFetcher::new(Arc::new(InMemoryConfigStore::new()), None);
    let denied = dir.join("reject-redirects.zip");
    let result = tokio::time::timeout(Duration::from_secs(60), fetcher.fetch_artifact_with_options(
        &url, None, "reject-redirects.zip", &denied, None,
        ArtifactDownloadOptions { reject_redirects: true, ..options.clone() },
    )).await?;
    let rejected_status = match result {
        Err(FetcherError::HttpStatusError { status, .. }) if (300..400).contains(&status) => status,
        other => return Err(format!("expected an explicit redirect rejection, got {other:?}").into()),
    };
    assert!(!denied.exists());
    println!("explicit_reject_redirects=true rejected HTTP {rejected_status}");

    let archive = dir.join("archive.zip");
    // No API hash is known for this public fixture: this first pass proves transport,
    // NOT CurseForge metadata authenticity. The replay below exercises checksum enforcement.
    tokio::time::timeout(Duration::from_secs(180), fetcher.fetch_artifact_with_options(
        &url, None, "archive.zip", &archive, None, options.clone(),
    )).await??;
    let bytes = std::fs::read(&archive)?;
    let sha1 = format!("{:x}", sha1::Sha1::digest(&bytes));
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&archive)?)?;
    if zip.len() > 10000 { return Err("fixture exceeds ZIP entry budget".into()); }
    let entries = zip.len();
    let mut expanded = 0u64;
    for i in 0..entries {
        let entry = zip.by_index(i)?;
        let count = std::io::copy(&mut entry.take(512 * 1024 * 1024 - expanded + 1), &mut std::io::sink())?;
        expanded += count;
        if expanded > 512 * 1024 * 1024 { return Err("fixture exceeds ZIP expansion budget".into()); }
    }
    let replay = dir.join("checksum-replay.zip");
    tokio::time::timeout(Duration::from_secs(180), fetcher.fetch_artifact_with_options(
        &url, Some(("sha1", &sha1)), "checksum-replay.zip", &replay, None,
        ArtifactDownloadOptions { max_bytes: bytes.len() as u64, ..options },
    )).await??;
    assert_eq!(std::fs::read(&replay)?, bytes);
    let logs = logs.lock().unwrap();
    if !logs.iter().any(|line| line.contains("edge.forgecdn.net -> mediafilez.forgecdn.net")) {
        return Err("fixture no longer exercised the reported official cross-host hop".into());
    }
    let evidence = serde_json::json!({
        "url": url, "explicit_reject_status": rejected_status,
        "bytes": bytes.len(), "sha1": sha1, "sha256": sha256,
        "zip_crc_read_entries": entries, "zip_expanded_bytes": expanded,
        "official_cross_host_transfer": "passed", "checksum_replay": "passed",
        "trusted_provider_hash": "not_available", "curseforge_api_live": "not_run",
        "logs": &*logs,
    });
    std::fs::write(dir.join("result.json"), serde_json::to_vec_pretty(&evidence)?)?;
    println!("{}", serde_json::to_string_pretty(&evidence)?);
    Ok(())
}
