//! PrismLauncher/meta-launcher commit check, streaming tar.gz ingestion,
//! order-independent two-pass SHA-256 verification, and component extraction.

use super::config::UpstreamEndpoints;
use super::store::{CatalogStore, StagedAsset, StagedRelease};
use super::types::*;
use futures_util::StreamExt;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};

/// Safety ceilings for streaming archive ingestion (configurable for tests).
#[derive(Debug, Clone, Copy)]
pub struct ArchiveLimits {
    pub max_compressed_bytes: u64,
    pub max_uncompressed_bytes: u64,
    pub max_entry_bytes: u64,
    pub max_entries: u64,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_compressed_bytes: 256 * 1024 * 1024,
            max_uncompressed_bytes: 2 * 1024 * 1024 * 1024,
            max_entry_bytes: 16 * 1024 * 1024,
            max_entries: 200_000,
        }
    }
}

#[derive(Debug, Clone)]
pub enum CommitCheckResult {
    NotModified {
        etag: Option<String>,
        commit_sha: String,
    },
    Updated {
        etag: Option<String>,
        commit_sha: String,
    },
}

#[derive(Debug, Clone)]
pub struct PrismIngestSummary {
    pub compressed_bytes: u64,
    pub entries_read: u64,
    pub prism_java_majors: HashMap<String, Vec<u32>>,
    pub releases: Vec<StagedRelease>,
}

/// Build an HTTP client that NEVER forwards `Authorization` across origins.
pub fn build_safe_http_client(user_agent: &str) -> Result<reqwest::Client, MetadataError> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("too many redirects");
        }
        if let Some(first) = attempt.previous().first() {
            // Never follow cross-origin redirects from api.github.com so bearer
            // tokens cannot leak to codeload or third-party hosts.
            if first.host_str() == Some("api.github.com")
                && first.origin() != attempt.url().origin()
            {
                return attempt.stop();
            }
        }
        if !matches!(attempt.url().scheme(), "http" | "https") {
            return attempt.stop();
        }
        attempt.follow()
    });

    reqwest::Client::builder()
        .redirect(policy)
        .user_agent(user_agent)
        .build()
        .map_err(|e| MetadataError::Upstream {
            source_name: SOURCE_PRISM.into(),
            message: format!("failed to build HTTP client: {e}"),
        })
}

/// True only for the official GitHub API HTTPS origin (or explicit localhost test mock).
fn can_attach_github_token(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str() == Some("api.github.com")
            && u.port_or_known_default() == Some(443)
    })
}

fn parse_retry_after_secs(headers: &reqwest::header::HeaderMap, now: i64) -> Option<u64> {
    if let Some(val) = headers.get(reqwest::header::RETRY_AFTER).and_then(|v| v.to_str().ok()) {
        if let Ok(secs) = val.trim().parse::<u64>() {
            return Some(secs.max(1));
        }
        if let Ok(time) = httpdate::parse_http_date(val.trim()) {
            let target = time
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            return Some((target - now).max(1) as u64);
        }
    }
    if let Some(val) = headers.get("x-ratelimit-reset").and_then(|v| v.to_str().ok()) {
        if let Ok(reset) = val.trim().parse::<i64>() {
            return Some((reset - now).max(1) as u64);
        }
    }
    None
}

/// Check the latest commit SHA of `PrismLauncher/meta-launcher@master`.
pub async fn check_commit(
    client: &reqwest::Client,
    endpoints: &UpstreamEndpoints,
    prev_state: Option<&SourceStateRecord>,
    has_active_generation: bool,
) -> Result<CommitCheckResult, MetadataError> {
    let mut use_etag = has_active_generation
        && prev_state
            .and_then(|s| s.etag.as_deref())
            .is_some()
        && prev_state
            .and_then(|s| s.commit_sha.as_deref())
            .is_some();

    for attempt in 0..2 {
        let mut req = client
            .get(&endpoints.prism_commits_url)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .header(reqwest::header::USER_AGENT, &endpoints.user_agent)
            .timeout(endpoints.request_timeout);

        if use_etag {
            if let Some(etag) = prev_state.and_then(|s| s.etag.as_deref()) {
                req = req.header(reqwest::header::IF_NONE_MATCH, etag);
            }
        }
        if let Some(token) = endpoints.github_token.as_deref() {
            if can_attach_github_token(&endpoints.prism_commits_url) {
                req = req.bearer_auth(token);
            }
        }

        let resp = req.send().await.map_err(|e| MetadataError::Upstream {
            source_name: SOURCE_PRISM.into(),
            message: format!("commit check request failed: {e}"),
        })?;

        let status = resp.status();
        let headers = resp.headers().clone();

        if status == reqwest::StatusCode::NOT_MODIFIED {
            if !has_active_generation && attempt == 0 {
                // Local catalog missing despite 304: retry once unconditionally.
                use_etag = false;
                continue;
            }
            let sha = prev_state
                .and_then(|s| s.commit_sha.clone())
                .ok_or_else(|| MetadataError::Upstream {
                    source_name: SOURCE_PRISM.into(),
                    message: "received 304 without previous commit SHA".into(),
                })?;
            let etag = headers
                .get(reqwest::header::ETAG)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
                .or_else(|| prev_state.and_then(|s| s.etag.clone()));
            return Ok(CommitCheckResult::NotModified {
                etag,
                commit_sha: sha,
            });
        }

        let is_rate_limited = status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || (status == reqwest::StatusCode::FORBIDDEN
                && headers
                    .get("x-ratelimit-remaining")
                    .and_then(|v| v.to_str().ok())
                    == Some("0"));
        if is_rate_limited {
            let retry_after_secs = parse_retry_after_secs(&headers, now_unix_secs()).unwrap_or(60);
            return Err(MetadataError::RateLimited {
                source_name: SOURCE_PRISM.into(),
                retry_after_secs,
            });
        }

        if !status.is_success() {
            return Err(MetadataError::Upstream {
                source_name: SOURCE_PRISM.into(),
                message: format!("commit API returned HTTP {}", status.as_u16()),
            });
        }

        let etag = headers
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body: Value = resp.json().await.map_err(|e| MetadataError::Upstream {
            source_name: SOURCE_PRISM.into(),
            message: format!("invalid commit JSON: {e}"),
        })?;
        let sha = body
            .get("sha")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| s.len() >= 7 && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| MetadataError::Upstream {
                source_name: SOURCE_PRISM.into(),
                message: "commit response missing valid sha".into(),
            })?
            .to_string();

        if has_active_generation
            && prev_state
                .and_then(|s| s.commit_sha.as_deref())
                .is_some_and(|prev| prev.eq_ignore_ascii_case(&sha))
        {
            return Ok(CommitCheckResult::NotModified {
                etag: etag.or_else(|| prev_state.and_then(|s| s.etag.clone())),
                commit_sha: sha,
            });
        }

        return Ok(CommitCheckResult::Updated {
            etag,
            commit_sha: sha,
        });
    }

    Err(MetadataError::Upstream {
        source_name: SOURCE_PRISM.into(),
        message: "commit check exhausted retries".into(),
    })
}

/// Bounded channel reader feeding `flate2::read::GzDecoder` + `tar::Archive`
/// on a blocking thread with natural end-to-end backpressure.
struct ChannelReader {
    rx: mpsc::Receiver<Result<Vec<u8>, String>>,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl ChannelReader {
    fn new(rx: mpsc::Receiver<Result<Vec<u8>, String>>) -> Self {
        Self {
            rx,
            buf: Vec::new(),
            pos: 0,
            eof: false,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while self.pos >= self.buf.len() {
            if self.eof {
                return Ok(0);
            }
            match self.rx.recv() {
                Ok(Ok(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    self.buf = chunk;
                    self.pos = 0;
                }
                Ok(Err(msg)) => {
                    return Err(io::Error::other(msg));
                }
                Err(_) => {
                    self.eof = true;
                    return Ok(0);
                }
            }
        }
        let avail = self.buf.len() - self.pos;
        let n = avail.min(out.len());
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// Normalize and validate one tar entry path, stripping exactly one top-level
/// repository root folder (without hardcoding the folder name).
fn normalize_tar_rel_path(raw: &str) -> Result<Option<String>, MetadataError> {
    if raw.is_empty() || raw.starts_with('/') || raw.contains('\\') || raw.contains('\0') {
        return Err(MetadataError::Integrity(format!(
            "rejected unsafe archive path: {raw}"
        )));
    }
    let parts: Vec<&str> = raw.split('/').filter(|p| !p.is_empty()).collect();
    for p in &parts {
        if *p == "." || *p == ".." {
            return Err(MetadataError::Integrity(format!(
                "rejected traversal archive path: {raw}"
            )));
        }
    }
    if parts.len() <= 1 {
        // Top-level directory entry itself or stray root file outside repo root.
        return Ok(None);
    }
    Ok(Some(parts[1..].join("/")))
}

fn is_selected_prism_entry(rel_path: &str) -> bool {
    if rel_path == "index.json" {
        return true;
    }
    let Some((uid, rest)) = rel_path.split_once('/') else {
        return false;
    };
    if rest.contains('/') || !rest.ends_with(".json") {
        return false;
    }
    PRISM_COMPONENT_UIDS.contains(&uid)
}

/// Stream `codeload` tar.gz for a pinned commit SHA into `staging_gen_id`,
/// then run order-independent two-pass SHA-256 verification and extract releases.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_and_ingest_tarball(
    client: &reqwest::Client,
    endpoints: &UpstreamEndpoints,
    commit_sha: &str,
    store: &CatalogStore,
    staging_gen_id: i64,
    limits: ArchiveLimits,
    cancelled: Arc<AtomicBool>,
    bytes_counter: Arc<AtomicU64>,
    entries_counter: Arc<AtomicU64>,
) -> Result<PrismIngestSummary, MetadataError> {
    let url = format!("{}/{commit_sha}", endpoints.prism_tarball_base_url);
    // Deliberately NEVER attach GitHub API credentials to the tarball download host.
    let resp = client
        .get(&url)
        .header(reqwest::header::USER_AGENT, &endpoints.user_agent)
        .send()
        .await
        .map_err(|e| MetadataError::Upstream {
            source_name: SOURCE_PRISM.into(),
            message: format!("tarball request failed: {e}"),
        })?;

    let status = resp.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let retry_after_secs = parse_retry_after_secs(resp.headers(), now_unix_secs()).unwrap_or(60);
        return Err(MetadataError::RateLimited {
            source_name: SOURCE_PRISM.into(),
            retry_after_secs,
        });
    }
    if !status.is_success() {
        return Err(MetadataError::Upstream {
            source_name: SOURCE_PRISM.into(),
            message: format!("tarball download returned HTTP {}", status.as_u16()),
        });
    }
    if resp
        .content_length()
        .is_some_and(|n| n > limits.max_compressed_bytes)
    {
        return Err(MetadataError::Integrity(format!(
            "archive content-length exceeds limit {}",
            limits.max_compressed_bytes
        )));
    }

    let (tx, rx) = mpsc::sync_channel::<Result<Vec<u8>, String>>(16);

    let store_clone = store.clone();
    let cancel_blocking = cancelled.clone();
    let entries_blocking = entries_counter.clone();
    let blocking = tokio::task::spawn_blocking(move || {
        ingest_stream_blocking(
            rx,
            &store_clone,
            staging_gen_id,
            limits,
            cancel_blocking,
            entries_blocking,
        )
    });

    let mut stream = resp.bytes_stream();
    let mut compressed: u64 = 0;
    let mut stream_err: Option<MetadataError> = None;

    while let Some(item) = stream.next().await {
        if cancelled.load(Ordering::Acquire) {
            let _ = tx.send(Err("cancelled".into()));
            stream_err = Some(MetadataError::Cancelled);
            break;
        }
        match item {
            Ok(bytes) => {
                compressed = compressed.saturating_add(bytes.len() as u64);
                bytes_counter.store(compressed, Ordering::Release);
                if compressed > limits.max_compressed_bytes {
                    let msg = format!(
                        "compressed stream exceeded limit {}",
                        crate::foundation_cache::format_bytes(limits.max_compressed_bytes)
                    );
                    let _ = tx.send(Err(msg.clone()));
                    stream_err = Some(MetadataError::Integrity(msg));
                    break;
                }
                if tx.send(Ok(bytes.to_vec())).is_err() {
                    // Blocking consumer already stopped due to integrity/cancel error.
                    break;
                }
            }
            Err(e) => {
                let msg = format!("tarball stream interrupted: {e}");
                let _ = tx.send(Err(msg.clone()));
                stream_err = Some(MetadataError::Upstream {
                    source_name: SOURCE_PRISM.into(),
                    message: msg,
                });
                break;
            }
        }
    }
    drop(tx);

    let blocking_res = blocking
        .await
        .map_err(|e| MetadataError::Storage(format!("archive worker panicked: {e}")))?;

    if let Some(err) = stream_err {
        return Err(err);
    }
    let entries_read = blocking_res?;

    if cancelled.load(Ordering::Acquire) {
        return Err(MetadataError::Cancelled);
    }

    // Two-pass order-independent SHA-256 verification and structured extraction.
    let store_verify = store.clone();
    let cancel_verify = cancelled.clone();
    let (releases, prism_java_majors) = tokio::task::spawn_blocking(move || {
        verify_and_extract_prism(&store_verify, staging_gen_id, cancel_verify)
    })
    .await
    .map_err(|e| MetadataError::Storage(format!("verify worker panicked: {e}")))??;

    Ok(PrismIngestSummary {
        compressed_bytes: compressed,
        entries_read,
        prism_java_majors,
        releases,
    })
}

fn ingest_stream_blocking(
    rx: mpsc::Receiver<Result<Vec<u8>, String>>,
    store: &CatalogStore,
    staging_gen_id: i64,
    limits: ArchiveLimits,
    cancelled: Arc<AtomicBool>,
    entries_counter: Arc<AtomicU64>,
) -> Result<u64, MetadataError> {
    let reader = ChannelReader::new(rx);
    let gz = flate2::read::GzDecoder::new(reader);
    let mut archive = tar::Archive::new(gz);

    let mut total_entries: u64 = 0;
    let mut total_uncompressed: u64 = 0;
    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut batch: Vec<(String, String, Vec<u8>)> = Vec::with_capacity(256);
    let mut batch_bytes: usize = 0;
    let mut buf = [0u8; 32 * 1024];

    let entries = archive
        .entries()
        .map_err(|e| MetadataError::Integrity(format!("corrupt tar archive: {e}")))?;

    for entry_res in entries {
        if cancelled.load(Ordering::Acquire) {
            return Err(MetadataError::Cancelled);
        }
        let mut entry =
            entry_res.map_err(|e| MetadataError::Integrity(format!("corrupt tar entry: {e}")))?;
        total_entries += 1;
        entries_counter.store(total_entries, Ordering::Release);
        if total_entries > limits.max_entries {
            return Err(MetadataError::Integrity(format!(
                "archive entry count exceeded {}",
                limits.max_entries
            )));
        }

        let entry_type = entry.header().entry_type();
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            return Err(MetadataError::Integrity(
                "archive contains forbidden symlink or hardlink".into(),
            ));
        }
        if entry_type.is_pax_global_extensions()
            || entry_type.is_pax_local_extensions()
            || entry_type.is_gnu_longname()
            || entry_type.is_gnu_longlink()
        {
            continue;
        }
        let raw_path = entry
            .path()
            .map_err(|e| MetadataError::Integrity(format!("invalid tar path: {e}")))?
            .to_string_lossy()
            .into_owned();

        let rel_opt = normalize_tar_rel_path(&raw_path)?;
        if entry_type.is_dir() {
            continue;
        }
        if !entry_type.is_file() {
            return Err(MetadataError::Integrity(format!(
                "archive contains unsupported special entry: {raw_path}"
            )));
        }

        let Some(rel_path) = rel_opt else {
            // Drain any file directly at archive root (e.g. pax/meta), still counting bytes.
            loop {
                let n = entry
                    .read(&mut buf)
                    .map_err(|e| MetadataError::Integrity(format!("corrupt entry stream: {e}")))?;
                if n == 0 {
                    break;
                }
                total_uncompressed = total_uncompressed.saturating_add(n as u64);
                if total_uncompressed > limits.max_uncompressed_bytes {
                    return Err(MetadataError::Integrity(
                        "uncompressed archive size exceeded limit".into(),
                    ));
                }
            }
            continue;
        };

        if !seen_paths.insert(rel_path.clone()) {
            return Err(MetadataError::Integrity(format!(
                "duplicate archive entry: {rel_path}"
            )));
        }

        let declared_size = entry.header().size().unwrap_or(0);
        if declared_size > limits.max_entry_bytes {
            return Err(MetadataError::Integrity(format!(
                "entry {rel_path} size {declared_size} exceeds per-entry limit {}",
                limits.max_entry_bytes
            )));
        }

        let selected = is_selected_prism_entry(&rel_path);
        let mut content = if selected {
            Vec::with_capacity(declared_size.min(256 * 1024) as usize)
        } else {
            Vec::new()
        };
        let mut entry_bytes: u64 = 0;

        loop {
            let n = entry
                .read(&mut buf)
                .map_err(|e| MetadataError::Integrity(format!("corrupt/truncated entry {rel_path}: {e}")))?;
            if n == 0 {
                break;
            }
            entry_bytes = entry_bytes.saturating_add(n as u64);
            if entry_bytes > limits.max_entry_bytes {
                return Err(MetadataError::Integrity(format!(
                    "entry {rel_path} exceeded per-entry limit {}",
                    limits.max_entry_bytes
                )));
            }
            total_uncompressed = total_uncompressed.saturating_add(n as u64);
            if total_uncompressed > limits.max_uncompressed_bytes {
                return Err(MetadataError::Integrity(format!(
                    "uncompressed archive exceeded limit {}",
                    limits.max_uncompressed_bytes
                )));
            }
            if selected {
                content.extend_from_slice(&buf[..n]);
            }
        }

        if selected {
            let sha256 = format!("{:x}", Sha256::digest(&content));
            batch_bytes += content.len();
            batch.push((format!("prism:{rel_path}"), sha256, content));
            if batch.len() >= 250 || batch_bytes >= 4 * 1024 * 1024 {
                store.stage_raw_entries(staging_gen_id, &batch)?;
                batch.clear();
                batch_bytes = 0;
            }
        }
    }

    // Drain any remaining gzip trailer bytes to detect truncated/corrupted gzip CRC!
    let mut gz = archive.into_inner();
    let mut tail = [0u8; 4096];
    loop {
        match gz.read(&mut tail) {
            Ok(0) => break,
            Ok(n) => {
                total_uncompressed = total_uncompressed.saturating_add(n as u64);
                if total_uncompressed > limits.max_uncompressed_bytes {
                    return Err(MetadataError::Integrity(
                        "uncompressed archive exceeded limit".into(),
                    ));
                }
            }
            Err(e) => {
                return Err(MetadataError::Integrity(format!(
                    "truncated or corrupt gzip stream: {e}"
                )));
            }
        }
    }

    if !batch.is_empty() {
        store.stage_raw_entries(staging_gen_id, &batch)?;
    }

    Ok(total_entries)
}

/// Pass 2: verify root `index.json` -> `<uid>/index.json` -> `<uid>/<version>.json`
/// SHA-256 checksums on raw JSON bytes and extract factual releases.
fn verify_and_extract_prism(
    store: &CatalogStore,
    staging_gen_id: i64,
    cancelled: Arc<AtomicBool>,
) -> Result<(Vec<StagedRelease>, HashMap<String, Vec<u32>>), MetadataError> {
    let (_, root_bytes) = store
        .read_entry_blob(staging_gen_id, "prism:index.json")?
        .ok_or_else(|| MetadataError::Integrity("missing Prism root index.json".into()))?;
    let root_json: Value = serde_json::from_slice(&root_bytes)
        .map_err(|e| MetadataError::Integrity(format!("invalid Prism root index.json: {e}")))?;

    let format_ver = root_json.get("formatVersion").and_then(Value::as_u64);
    if format_ver != Some(1) {
        return Err(MetadataError::Integrity(format!(
            "unsupported Prism root formatVersion: {format_ver:?}"
        )));
    }

    let packages = root_json
        .get("packages")
        .and_then(Value::as_array)
        .ok_or_else(|| MetadataError::Integrity("Prism root index.json missing packages".into()))?;

    let mut expected_pkg_sha: HashMap<String, String> = HashMap::new();
    for pkg in packages {
        if let (Some(uid), Some(sha)) = (
            pkg.get("uid").and_then(Value::as_str),
            pkg.get("sha256").and_then(Value::as_str),
        ) {
            if PRISM_COMPONENT_UIDS.contains(&uid) {
                expected_pkg_sha.insert(uid.to_string(), sha.to_ascii_lowercase());
            }
        }
    }

    let mut releases = Vec::new();
    let mut prism_java_majors: HashMap<String, Vec<u32>> = HashMap::new();

    for &uid in PRISM_COMPONENT_UIDS {
        if cancelled.load(Ordering::Acquire) {
            return Err(MetadataError::Cancelled);
        }
        let expected_sha = expected_pkg_sha.get(uid).ok_or_else(|| {
            MetadataError::Integrity(format!("missing required component {uid} in root index.json"))
        })?;
        let idx_key = format!("prism:{uid}/index.json");
        let (actual_sha, idx_bytes) = store
            .read_entry_blob(staging_gen_id, &idx_key)?
            .ok_or_else(|| MetadataError::Integrity(format!("missing {uid}/index.json")))?;
        if actual_sha != *expected_sha {
            return Err(MetadataError::Integrity(format!(
                "SHA-256 mismatch for {uid}/index.json: expected {expected_sha}, got {actual_sha}"
            )));
        }

        let idx_json: Value = serde_json::from_slice(&idx_bytes)
            .map_err(|e| MetadataError::Integrity(format!("invalid {uid}/index.json: {e}")))?;
        if idx_json.get("formatVersion").and_then(Value::as_u64) != Some(1) {
            return Err(MetadataError::Integrity(format!(
                "unsupported formatVersion in {uid}/index.json"
            )));
        }
        if idx_json.get("uid").and_then(Value::as_str) != Some(uid) {
            return Err(MetadataError::Integrity(format!(
                "uid mismatch inside {uid}/index.json"
            )));
        }
        let versions = idx_json
            .get("versions")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                MetadataError::Integrity(format!("{uid}/index.json missing versions array"))
            })?;

        for ver_entry in versions {
            if cancelled.load(Ordering::Acquire) {
                return Err(MetadataError::Cancelled);
            }
            let version = ver_entry
                .get("version")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    MetadataError::Integrity(format!("version entry missing version in {uid}"))
                })?;
            let ver_expected_sha = ver_entry
                .get("sha256")
                .and_then(Value::as_str)
                .map(str::to_ascii_lowercase)
                .ok_or_else(|| {
                    MetadataError::Integrity(format!(
                        "version entry {uid}/{version} missing sha256"
                    ))
                })?;

            let detail_key = format!("prism:{uid}/{version}.json");
            let (detail_sha, detail_bytes) = store
                .read_entry_blob(staging_gen_id, &detail_key)?
                .ok_or_else(|| {
                    MetadataError::Integrity(format!("missing detail JSON {uid}/{version}.json"))
                })?;
            if detail_sha != ver_expected_sha {
                return Err(MetadataError::Integrity(format!(
                    "SHA-256 mismatch for {uid}/{version}.json: expected {ver_expected_sha}, got {detail_sha}"
                )));
            }

            let detail_json: Value = serde_json::from_slice(&detail_bytes).map_err(|e| {
                MetadataError::Integrity(format!("invalid JSON {uid}/{version}.json: {e}"))
            })?;
            if detail_json.get("formatVersion").and_then(Value::as_u64) != Some(1) {
                return Err(MetadataError::Integrity(format!(
                    "unsupported formatVersion in {uid}/{version}.json"
                )));
            }
            if detail_json.get("uid").and_then(Value::as_str) != Some(uid)
                || detail_json.get("version").and_then(Value::as_str) != Some(version)
            {
                return Err(MetadataError::Integrity(format!(
                    "uid/version mismatch inside {uid}/{version}.json"
                )));
            }

            let raw_type = detail_json
                .get("type")
                .and_then(Value::as_str)
                .or_else(|| ver_entry.get("type").and_then(Value::as_str))
                .map(str::to_owned);
            let recommended = ver_entry.get("recommended").and_then(Value::as_bool);
            let release_time_raw = detail_json
                .get("releaseTime")
                .and_then(Value::as_str)
                .or_else(|| ver_entry.get("releaseTime").and_then(Value::as_str))
                .map(str::to_owned);
            let release_time_utc = release_time_raw
                .as_deref()
                .and_then(parse_rfc3339_utc_secs);

            // Extract ordered requirements from detail JSON (fall back to index entry).
            let req_array = detail_json
                .get("requires")
                .and_then(Value::as_array)
                .or_else(|| ver_entry.get("requires").and_then(Value::as_array));
            let mut requirements = Vec::new();
            if let Some(arr) = req_array {
                for (idx, item) in arr.iter().enumerate() {
                    let Some(target_uid) = item.get("uid").and_then(Value::as_str) else {
                        continue;
                    };
                    let (constraint_kind, target_version) =
                        if let Some(eq) = item.get("equals").and_then(Value::as_str) {
                            ("equals".to_string(), Some(eq.to_string()))
                        } else if let Some(sug) = item.get("suggests").and_then(Value::as_str) {
                            ("suggests".to_string(), Some(sug.to_string()))
                        } else {
                            ("present_only".to_string(), None)
                        };
                    requirements.push(RequirementRecord {
                        ordinal: idx as i64,
                        target_uid: target_uid.to_string(),
                        constraint_kind,
                        target_version,
                        evidence: Some(item.to_string()),
                    });
                }
            }

            if uid == UID_MINECRAFT {
                if let Some(majors) = detail_json
                    .get("compatibleJavaMajors")
                    .and_then(Value::as_array)
                {
                    let parsed: Vec<u32> = majors
                        .iter()
                        .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
                        .collect();
                    if !parsed.is_empty() {
                        prism_java_majors.insert(version.to_string(), parsed);
                    }
                }
            }

            // Extract server-relevant assets ONLY from `mavenFiles` (for Forge / NeoForge installers).
            // Never treat Prism's client `libraries` or `mainJar` as server artifacts.
            let mut assets = Vec::new();
            if matches!(uid, UID_FORGE | UID_NEOFORGE) {
                if let Some(maven_files) = detail_json.get("mavenFiles").and_then(Value::as_array) {
                    for mf in maven_files {
                        if let Some(asset) = extract_prism_maven_installer(uid, mf) {
                            assets.push(asset);
                        }
                    }
                }
            }

            releases.push(StagedRelease {
                component_uid: uid.to_string(),
                version: version.to_string(),
                raw_type,
                official_stable: None,
                recommended,
                release_time_raw,
                release_time_utc,
                sources_json: serde_json::json!(["prism"]).to_string(),
                conflicts_json: None,
                entry_key: Some(detail_key),
                requirements,
                assets,
            });
        }
    }

    Ok((releases, prism_java_majors))
}

/// Parse a Maven coordinate `group:artifact:version[:classifier][@ext]` into components
/// and canonical relative repository path.
pub fn parse_maven_coordinate(
    coord: &str,
) -> Option<(String, String, String, Option<String>, String)> {
    let (main, ext) = match coord.split_once('@') {
        Some((m, e)) if !e.is_empty() => (m, e),
        Some(_) => return None,
        None => (coord, "jar"),
    };
    let parts: Vec<&str> = main.split(':').collect();
    if parts.len() < 3 || parts.len() > 4 {
        return None;
    }
    let (group, artifact, version) = (parts[0], parts[1], parts[2]);
    let classifier = parts.get(3).copied().filter(|s| !s.is_empty());
    if group.is_empty() || artifact.is_empty() || version.is_empty() {
        return None;
    }
    let group_path = group.replace('.', "/");
    let filename = match classifier {
        Some(cls) => format!("{artifact}-{version}-{cls}.{ext}"),
        None => format!("{artifact}-{version}.{ext}"),
    };
    let rel_path = format!("{group_path}/{artifact}/{version}/{filename}");
    Some((
        group.to_string(),
        artifact.to_string(),
        version.to_string(),
        classifier.map(str::to_string),
        rel_path,
    ))
}

fn extract_prism_maven_installer(uid: &str, item: &Value) -> Option<StagedAsset> {
    let name = item.get("name").and_then(Value::as_str)?;
    let (group_id, artifact_id, version, classifier, derived_path) = parse_maven_coordinate(name)?;
    let is_installer = classifier.as_deref() == Some("installer");
    if !is_installer {
        return None;
    }

    let artifact_obj = item.pointer("/downloads/artifact");
    let mut url = artifact_obj
        .and_then(|a| a.get("url"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let maven_path = artifact_obj
        .and_then(|a| a.get("path"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| derived_path.clone());

    if url.is_none() {
        if let Some(base) = item.get("url").and_then(Value::as_str) {
            url = Some(format!("{}/{}", base.trim_end_matches('/'), maven_path));
        } else {
            let default_base = if uid == UID_NEOFORGE {
                "https://maven.neoforged.net/releases"
            } else {
                "https://maven.minecraftforge.net"
            };
            url = Some(format!("{default_base}/{maven_path}"));
        }
    }

    let (hash_algo, hash_value) = if let Some(sha256) = artifact_obj
        .and_then(|a| a.get("sha256"))
        .and_then(Value::as_str)
    {
        (Some("sha256".to_string()), Some(sha256.to_ascii_lowercase()))
    } else if let Some(sha1) = artifact_obj
        .and_then(|a| a.get("sha1"))
        .and_then(Value::as_str)
    {
        (Some("sha1".to_string()), Some(sha1.to_ascii_lowercase()))
    } else {
        (None, None)
    };
    let size_bytes = artifact_obj
        .and_then(|a| a.get("size"))
        .and_then(Value::as_u64);

    Some(StagedAsset {
        purpose: "installer".into(),
        group_id: Some(group_id),
        artifact_id: Some(artifact_id),
        version: Some(version),
        classifier,
        maven_path: Some(maven_path),
        url,
        hash_algo,
        hash_value,
        size_bytes,
        source_name: SOURCE_PRISM.into(),
    })
}
