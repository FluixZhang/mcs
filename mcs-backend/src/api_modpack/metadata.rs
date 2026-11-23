//! Per-file metadata, read from the selected archive, never project relations.
use super::ModpackApiState;
use crate::installer::{curseforge::CurseForgeManifest, modrinth::ModrinthIndex};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{Cursor, Read},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const MAX_ARCHIVE: usize = 128 * 1024 * 1024;
const MAX_MANIFEST: u64 = 8 * 1024 * 1024;
const MAX_ENTRIES: usize = 16384;
#[cfg(test)]
use crate::fetcher::sources::{CF, MR};
type Result<T> = std::result::Result<T, String>;

#[derive(Debug, Clone, Serialize)]
pub(super) struct Metadata {
    game_versions: Vec<String>,
    loaders: Vec<Loader>,
    dependencies: Vec<Dependency>,
}
#[derive(Debug, Clone, Serialize)]
struct Loader {
    id: String,
    version: String,
}
#[derive(Debug, Clone, Serialize)]
struct Dependency {
    project_id: Option<String>,
    name: String,
    file_id: Option<String>,
    filename: Option<String>,
    dependency_type: String,
    resolved: bool,
    icon_url: Option<String>,
    authors: Vec<String>,
    website_url: Option<String>,
    #[serde(skip)]
    hashes: HashMap<String, String>,
}

const CACHE_CAPACITY: usize = 16;
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
type CacheKey = (String, String, String, String);

#[derive(Default)]
struct MetadataCache {
    entries: HashMap<CacheKey, (Instant, Metadata)>,
}
impl MetadataCache {
    fn prune(&mut self, now: Instant) {
        self.entries
            .retain(|_, (created, _)| now.saturating_duration_since(*created) < CACHE_TTL);
    }

    fn get(&mut self, key: &CacheKey, now: Instant) -> Option<Metadata> {
        self.prune(now);
        self.entries.get(key).map(|(_, metadata)| metadata.clone())
    }

    fn insert(&mut self, key: CacheKey, metadata: Metadata, now: Instant) {
        self.prune(now);
        if !self.entries.contains_key(&key) && self.entries.len() >= CACHE_CAPACITY {
            if let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (created, _))| *created)
                .map(|(key, _)| key.clone())
            {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(key, (now, metadata));
    }
}

async fn cached_load(
    state: &ModpackApiState,
    provider: &str,
    id: &str,
    version: &str,
) -> Result<Metadata> {
    // Shared by metadata and dependencies routes. Only successful, parsed metadata
    // is retained; archive bytes and failures are never cached. Locks protect only
    // in-memory operations, not downloads, parsing, or name-resolution awaits.
    static CACHE: OnceLock<Mutex<MetadataCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(MetadataCache::default()));
    let provider = provider.to_lowercase().replace('_', "");
    let id = id.strip_prefix(&format!("{provider}:")).unwrap_or(id);
    let cf = state.base(super::sources::CF).await;
    let mr = state.base(super::sources::MR).await;
    let source = if provider == "curseforge" { &cf } else { &mr };
    let key = (provider.clone(), source.clone(), id.to_string(), version.to_string());
    let cached = {
        let mut cache = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.get(&key, Instant::now())
    };
    if let Some(metadata) = cached {
        return Ok(metadata);
    }
    let metadata = load(state, &provider, id, version, &cf, &mr).await?;
    {
        let mut cache = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.insert(key, metadata.clone(), Instant::now());
    }
    Ok(metadata)
}

pub(super) async fn handler(
    State(state): State<ModpackApiState>,
    Path((provider, id, version)): Path<(String, String, String)>,
) -> Response {
    respond(cached_load(&state, &provider, &id, &version).await, false)
}
pub(super) async fn dependencies_handler(
    State(state): State<ModpackApiState>,
    Path((provider, id, version)): Path<(String, String, String)>,
) -> Response {
    respond(cached_load(&state, &provider, &id, &version).await, true)
}
fn respond(result: Result<Metadata>, deps_only: bool) -> Response {
    match result {
        Ok(m) if deps_only => Json(m.dependencies).into_response(),
        Ok(m) => Json(m).into_response(),
        Err(message) => {
            let status = if message.starts_with("invalid_") {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::BAD_GATEWAY
            };
            (
                status,
                Json(json!({"error":"pack_metadata_unavailable", "message":message})),
            )
                .into_response()
        }
    }
}
async fn bytes(request: reqwest::RequestBuilder, max: usize) -> Result<Vec<u8>> {
    let response = request
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "Upstream request failed: {} (download may be restricted)",
            response.status()
        ));
    }
    response_bytes(response, max).await
}

async fn response_bytes(mut response: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    if response.content_length().is_some_and(|n| n > max as u64) {
        return Err("Upstream response exceeds size limit".into());
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if chunk.len() > max.saturating_sub(data.len()) {
            return Err("Upstream response exceeds size limit".into());
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

const ZIP_TAIL: usize = 65535 + 22;
const MAX_DIRECTORY: usize = 8 * 1024 * 1024;
const MAX_COMPRESSED_MANIFEST: usize = MAX_MANIFEST as usize + 65536;

enum RangeData {
    Full(Vec<u8>),
    Partial {
        bytes: Vec<u8>,
        start: u64,
        total: u64,
        validator: Option<String>,
    },
}

async fn zip_range(
    client: &reqwest::Client,
    url: &str,
    range: &str,
    max: usize,
    validator: Option<&str>,
) -> Result<RangeData> {
    let mut request = client
        .get(url)
        .header("Range", range)
        .header("Accept-Encoding", "identity")
        .timeout(Duration::from_secs(60));
    if let Some(validator) = validator {
        request = request.header("If-Range", validator);
    }
    let response = request.send().await.map_err(|e| e.to_string())?;
    if response.status() == reqwest::StatusCode::OK {
        // Range-ignorant servers use the original bounded full-download path.
        return Ok(RangeData::Full(
            response_bytes(response, MAX_ARCHIVE).await?,
        ));
    }
    if matches!(
        response.status(),
        reqwest::StatusCode::NOT_IMPLEMENTED
            | reqwest::StatusCode::METHOD_NOT_ALLOWED
            | reqwest::StatusCode::RANGE_NOT_SATISFIABLE
    ) {
        // Some CDNs reject Range rather than ignoring it. Retry a plain GET
        // under the same full-download bound; never retry auth/restriction errors.
        drop(response);
        return Ok(RangeData::Full(
            bytes(
                client.get(url).header("Accept-Encoding", "identity"),
                MAX_ARCHIVE,
            )
            .await?,
        ));
    }
    if response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(format!(
            "Archive range request failed: {} (download may be restricted)",
            response.status()
        ));
    }
    let header = response
        .headers()
        .get("content-range")
        .and_then(|h| h.to_str().ok())
        .ok_or("Missing Content-Range")?;
    let (span, total) = header
        .strip_prefix("bytes ")
        .and_then(|s| s.split_once('/'))
        .ok_or("Invalid Content-Range")?;
    let (start, end) = span.split_once('-').ok_or("Invalid Content-Range")?;
    let start = start.parse::<u64>().map_err(|_| "Invalid range start")?;
    let end = end.parse::<u64>().map_err(|_| "Invalid range end")?;
    let total = total.parse::<u64>().map_err(|_| "Invalid range total")?;
    if start > end || end >= total || end - start >= max as u64 {
        return Err("Invalid or oversized archive range".into());
    }
    if let Some(suffix) = range.strip_prefix("bytes=-") {
        let suffix = suffix
            .parse::<u64>()
            .map_err(|_| "Invalid requested suffix")?;
        if end + 1 != total || start != total.saturating_sub(suffix) {
            return Err("Unexpected archive suffix range".into());
        }
    } else {
        let (expected_start, expected_end) = range
            .strip_prefix("bytes=")
            .and_then(|s| s.split_once('-'))
            .ok_or("Invalid requested range")?;
        if expected_start.parse::<u64>().ok() != Some(start)
            || expected_end.parse::<u64>().ok() != Some(end)
        {
            return Err("Unexpected archive range".into());
        }
    }
    let current_validator = response
        .headers()
        .get("etag")
        .and_then(|h| h.to_str().ok())
        .filter(|s| !s.starts_with("W/"))
        .or_else(|| {
            response
                .headers()
                .get("last-modified")
                .and_then(|h| h.to_str().ok())
        })
        .map(str::to_string);
    if validator.is_some() && current_validator.as_deref() != validator {
        return Err("Archive changed while reading metadata".into());
    }
    let data = response_bytes(response, max).await?;
    if data.len() as u64 != end - start + 1 {
        return Err("Truncated archive range".into());
    }
    Ok(RangeData::Partial {
        bytes: data,
        start,
        total,
        validator: current_validator,
    })
}
fn zip_u16(data: &[u8], offset: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(
        data.get(offset..offset + 2)
            .ok_or("Truncated ZIP metadata")?
            .try_into()
            .unwrap(),
    ))
}
fn zip_u32(data: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        data.get(offset..offset + 4)
            .ok_or("Truncated ZIP metadata")?
            .try_into()
            .unwrap(),
    ))
}

/// Fetch only the directory and selected manifest, then build a tiny ZIP so the
/// existing zip parser still handles compression, CRC, and manifest validation.
/// No allocation or transfer depends on the size of unrelated overrides.
async fn remote_manifest_archive(client: &reqwest::Client, url: &str, cf: bool) -> Result<Vec<u8>> {
    let (tail, tail_start, total, validator) =
        match zip_range(client, url, &format!("bytes=-{ZIP_TAIL}"), ZIP_TAIL, None).await? {
            RangeData::Full(data) => return Ok(data),
            RangeData::Partial {
                bytes,
                start,
                total,
                validator,
            } => (bytes, start, total, validator),
        };
    let end = (0..tail.len().saturating_sub(21))
        .rev()
        .find(|&i| {
            tail[i..].starts_with(b"PK\x05\x06")
                && zip_u16(&tail, i + 20)
                    .ok()
                    .is_some_and(|n| i + 22 + n as usize == tail.len())
        })
        .ok_or("ZIP end-of-directory not found")?;
    if zip_u16(&tail, end + 4)? != 0 || zip_u16(&tail, end + 6)? != 0 {
        return Err("Multi-disk ZIP is unsupported".into());
    }
    let count = zip_u16(&tail, end + 10)? as usize;
    let size = zip_u32(&tail, end + 12)? as u64;
    let offset = zip_u32(&tail, end + 16)? as u64;
    if count == u16::MAX as usize || size == u32::MAX as u64 || offset == u32::MAX as u64 {
        return Err("ZIP64 pack metadata is unsupported".into());
    }
    if count > MAX_ENTRIES
        || zip_u16(&tail, end + 8)? as usize != count
        || size == 0
        || size > MAX_DIRECTORY as u64
        || offset + size != tail_start + end as u64
    {
        return Err("Invalid or oversized ZIP central directory".into());
    }
    macro_rules! span {
        ($start:expr, $len:expr, $max:expr) => {{
            let start: u64 = $start;
            let len: u64 = $len;
            if len == 0 || start.checked_add(len).is_none_or(|end| end > total) {
                return Err("ZIP entry range is outside archive".into());
            }
            match zip_range(
                client,
                url,
                &format!("bytes={}-{}", start, start + len - 1),
                $max,
                validator.as_deref(),
            )
            .await?
            {
                RangeData::Full(data) => return Ok(data),
                RangeData::Partial {
                    bytes,
                    total: current_total,
                    ..
                } => {
                    if current_total != total {
                        return Err("Archive size changed while reading metadata".into());
                    }
                    bytes
                }
            }
        }};
    }
    let directory = if offset >= tail_start {
        tail[(offset - tail_start) as usize..(offset + size - tail_start) as usize].to_vec()
    } else {
        span!(offset, size, MAX_DIRECTORY)
    };
    let wanted = if cf {
        b"manifest.json".as_slice()
    } else {
        b"modrinth.index.json".as_slice()
    };
    let mut selected = None;
    let mut pos = 0;
    for _ in 0..count {
        if directory.get(pos..pos + 4) != Some(b"PK\x01\x02") {
            return Err("Invalid ZIP directory entry".into());
        }
        let name_len = zip_u16(&directory, pos + 28)? as usize;
        let extra_len = zip_u16(&directory, pos + 30)? as usize;
        let comment_len = zip_u16(&directory, pos + 32)? as usize;
        let next = pos + 46 + name_len + extra_len + comment_len;
        let entry = directory
            .get(pos..next)
            .ok_or("Truncated ZIP directory entry")?;
        if &entry[46..46 + name_len] == wanted {
            if selected.is_some() {
                return Err("Duplicate pack manifest".into());
            }
            selected = Some(entry.to_vec());
        }
        pos = next;
    }
    if pos != directory.len() {
        return Err("Unexpected ZIP directory trailing data".into());
    }
    let mut entry =
        selected.ok_or("Archive has no pack manifest; cannot determine exact pack metadata")?;
    let compressed = zip_u32(&entry, 20)? as u64;
    let uncompressed = zip_u32(&entry, 24)? as u64;
    let local_offset = zip_u32(&entry, 42)? as u64;
    let flags = zip_u16(&entry, 8)?;
    let method = zip_u16(&entry, 10)?;
    if compressed == 0
        || compressed > MAX_COMPRESSED_MANIFEST as u64
        || uncompressed > MAX_MANIFEST
        || flags & 1 != 0
        || !matches!(method, 0 | 8)
        || zip_u16(&entry, 34)? != 0
    {
        return Err("Unsupported or oversized compressed pack manifest".into());
    }
    let header = span!(local_offset, 30, 30);
    if !header.starts_with(b"PK\x03\x04")
        || zip_u16(&header, 6)? != flags
        || zip_u16(&header, 8)? != method
    {
        return Err("Inconsistent ZIP local header".into());
    }
    let name_len = zip_u16(&header, 26)? as u64;
    let extra_len = zip_u16(&header, 28)? as u64;
    let local_len = 30 + name_len + extra_len + compressed;
    if local_offset + local_len > offset {
        return Err("ZIP manifest overlaps central directory".into());
    }
    let mut archive = span!(local_offset, local_len, MAX_COMPRESSED_MANIFEST + 131100);
    if archive.get(30..30 + name_len as usize) != Some(wanted) {
        return Err("Inconsistent ZIP manifest name".into());
    }
    let directory_offset = archive.len() as u32;
    entry[42..46].copy_from_slice(&0u32.to_le_bytes());
    archive.extend_from_slice(&entry);
    archive.extend_from_slice(b"PK\x05\x06\0\0\0\0\x01\0\x01\0");
    archive.extend_from_slice(&(entry.len() as u32).to_le_bytes());
    archive.extend_from_slice(&directory_offset.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    Ok(archive)
}

async fn request_json(request: reqwest::RequestBuilder) -> Result<Value> {
    serde_json::from_slice(&bytes(request, MAX_MANIFEST as usize).await?).map_err(|e| e.to_string())
}
fn cf_request(request: reqwest::RequestBuilder, key: &str) -> reqwest::RequestBuilder {
    if key.is_empty() {
        request
    } else {
        request.header("x-api-key", key)
    }
}
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("Missing upstream {key}"))
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

async fn load(
    state: &ModpackApiState,
    provider: &str,
    id: &str,
    version: &str,
    cf: &str,
    mr: &str,
) -> Result<Metadata> {
    load_with_archive_transport(state, provider, id, version, cf, mr, str::to_owned).await
}

async fn load_with_archive_transport(
    state: &ModpackApiState, provider: &str, id: &str, version: &str, cf: &str, mr: &str,
    archive_transport_url: impl FnOnce(&str) -> String,
) -> Result<Metadata> {
    let provider = provider.to_lowercase().replace('_', "");
    let id = id.strip_prefix(&format!("{provider}:")).unwrap_or(id);
    if !valid_id(id) || !valid_id(version) {
        return Err("invalid_project_or_version_id".into());
    }
    let client = &state.http_client;
    let key = if provider == "curseforge" { state.fetcher.cf_key_for(cf).await.unwrap_or_default() } else { String::new() };
    let url = match provider.as_str() {
        "curseforge" => {
            if id.parse::<u64>().ok().filter(|v| *v > 0).is_none()
                || version.parse::<u64>().ok().filter(|v| *v > 0).is_none()
            {
                return Err("invalid_project_or_version_id".into());
            }
            let v = request_json(cf_request(
                client.get(format!("{cf}/mods/{id}/files/{version}")), &key,
            ))
            .await?;
            let file = &v["data"];
            if file["modId"].as_u64().map(|n| n.to_string()).as_deref() != Some(id)
                || file["id"].as_u64().map(|n| n.to_string()).as_deref() != Some(version)
            {
                return Err("Selected file does not belong to this project".into());
            }
            text(file, "downloadUrl")
                .map_err(|_| {
                    "Selected CurseForge file has no permitted download URL; download is restricted"
                        .to_string()
                })?
                .to_string()
        }
        "modrinth" => {
            let project = request_json(client.get(format!("{mr}/project/{id}"))).await?;
            let v = request_json(client.get(format!("{mr}/version/{version}"))).await?;
            if text(&v, "project_id")? != text(&project, "id")? || text(&v, "id")? != version {
                return Err("Selected version does not belong to this project".into());
            }
            let files = v["files"].as_array().ok_or("Missing version files")?;
            let file = files
                .iter()
                .filter(|f| {
                    f["filename"]
                        .as_str()
                        .is_some_and(|n| n.ends_with(".mrpack"))
                })
                .max_by_key(|f| f["primary"].as_bool().unwrap_or(false))
                .ok_or("Selected version has no .mrpack file")?;
            text(file, "url")?.to_string()
        }
        _ => return Err("invalid_provider".into()),
    };
    let origin = if provider == "curseforge" { crate::catalog::Provider::Cf } else { crate::catalog::Provider::Mr };
    if !crate::api_mods::additions::resolver::is_trusted_cdn_url(origin, &url) {
        return Err("Untrusted archive download URL".into());
    }
    let url = archive_transport_url(&url);
    let archive = match remote_manifest_archive(client, &url, provider == "curseforge").await {
        Ok(archive) => archive,
        Err(error)
            if provider == "curseforge"
                && error.starts_with("Archive range request failed: 404 ")
                && url.starts_with("https://edge.forgecdn.net/") =>
        {
            // CF sometimes publishes an edge URL before that CDN serves the file.
            // Retry the identical permitted path on CF's other official CDN; do
            // not synthesize paths or bypass missing/restricted download URLs.
            let alternate = url.replacen(
                "https://edge.forgecdn.net/",
                "https://mediafilez.forgecdn.net/",
                1,
            );
            remote_manifest_archive(client, &alternate, true).await?
        }
        Err(error) => return Err(error),
    };
    let is_cf = provider == "curseforge";
    let mut metadata = tokio::task::spawn_blocking(move || parse_archive(&archive, is_cf))
        .await
        .map_err(|e| e.to_string())??;
    if is_cf {
        resolve_cf(client, cf, &key, &mut metadata.dependencies).await?;
    } else {
        resolve_mr(client, mr, &mut metadata.dependencies).await?;
    }
    Ok(metadata)
}

fn parse_archive(bytes: &[u8], cf: bool) -> Result<Metadata> {
    // Reuse zip and the installer's manifest models, but never extract pack files.
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    if archive.len() > MAX_ENTRIES {
        return Err("Too many archive entries".into());
    }
    let name = if cf {
        "manifest.json"
    } else {
        "modrinth.index.json"
    };
    let mut manifest = None;
    for i in 0..archive.len() {
        let file = archive.by_index(i).map_err(|e| e.to_string())?;
        if file.name() != name {
            continue;
        }
        if manifest.is_some() {
            return Err("Duplicate pack manifest".into());
        }
        if file.size() > MAX_MANIFEST {
            return Err("Pack manifest exceeds size limit".into());
        }
        let mut data = Vec::new();
        file.take(MAX_MANIFEST + 1)
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        if data.len() as u64 > MAX_MANIFEST {
            return Err("Pack manifest exceeds size limit".into());
        }
        manifest = Some(data);
    }
    let data = manifest
        .ok_or_else(|| format!("Archive has no {name}; cannot determine exact pack metadata"))?;
    let mut result = Metadata {
        game_versions: vec![],
        loaders: vec![],
        dependencies: vec![],
    };
    if cf {
        let m: CurseForgeManifest = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
        if m.minecraft.version.trim().is_empty() {
            return Err("Missing Minecraft version".into());
        }
        result.game_versions.push(m.minecraft.version);
        for loader in m.minecraft.mod_loaders {
            let (id, version) = loader
                .id
                .split_once('-')
                .ok_or("Malformed loader version")?;
            if id.is_empty() || version.is_empty() {
                return Err("Missing exact loader version".into());
            }
            result.loaders.push(Loader {
                id: id.to_lowercase(),
                version: version.into(),
            });
        }
        for f in m.files {
            if f.project_id == 0 || f.file_id == 0 {
                return Err("Invalid manifest file identity".into());
            }
            result.dependencies.push(Dependency {
                project_id: Some(f.project_id.to_string()),
                file_id: Some(f.file_id.to_string()),
                name: format!("CurseForge project {}", f.project_id),
                filename: None,
                dependency_type: if f.required { "required" } else { "optional" }.into(),
                resolved: false,
                icon_url: None,
                authors: Vec::new(),
                website_url: None,
                hashes: HashMap::new(),
            });
        }
    } else {
        let m: ModrinthIndex = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
        if m.game != "minecraft" {
            return Err("Unsupported pack game".into());
        }
        let mc = m
            .dependencies
            .get("minecraft")
            .filter(|s| !s.trim().is_empty())
            .ok_or("Missing Minecraft version")?;
        result.game_versions.push(mc.clone());
        for (key, id) in [
            ("forge", "forge"),
            ("neoforge", "neoforge"),
            ("fabric-loader", "fabric"),
            ("quilt-loader", "quilt"),
        ] {
            if let Some(version) = m.dependencies.get(key) {
                if version.trim().is_empty() {
                    return Err("Missing exact loader version".into());
                }
                result.loaders.push(Loader {
                    id: id.into(),
                    version: version.clone(),
                });
            }
        }
        for f in m.files.into_iter().filter(|f| {
            f.path.starts_with("mods/") && f.path.to_ascii_lowercase().ends_with(".jar")
        }) {
            let name = f.path.rsplit('/').next().unwrap_or(&f.path).to_string();
            result.dependencies.push(Dependency {
                project_id: None,
                file_id: None,
                name: name.clone(),
                filename: Some(f.path),
                dependency_type: if f
                    .env
                    .as_ref()
                    .is_some_and(|e| e.client == "optional" || e.server == "optional")
                {
                    "optional"
                } else {
                    "required"
                }
                .into(),
                resolved: false,
                icon_url: None,
                authors: Vec::new(),
                website_url: None,
                hashes: f.hashes,
            });
        }
    }
    Ok(result)
}

#[derive(Default)]
struct ProjectPresentation {
    name: String,
    icon_url: Option<String>,
    authors: Vec<String>,
    website_url: Option<String>,
}
fn nonempty_string(value: &Value) -> Option<String> {
    value.as_str().filter(|s| !s.trim().is_empty()).map(str::to_string)
}
fn apply_presentation(deps: &mut [Dependency], projects: &HashMap<String, ProjectPresentation>) {
    for dependency in deps {
        if let Some(project) = dependency.project_id.as_ref().and_then(|id| projects.get(id)) {
            dependency.name = project.name.clone();
            dependency.icon_url = project.icon_url.clone();
            dependency.authors = project.authors.clone();
            dependency.website_url = project.website_url.clone();
            dependency.resolved = true;
        }
    }
}
async fn resolve_cf(client: &reqwest::Client, base: &str, key: &str, deps: &mut [Dependency]) -> Result<()> {
    let mut ids: Vec<u64> = deps.iter().filter_map(|d| d.project_id.as_ref()?.parse().ok()).collect();
    ids.sort_unstable();
    ids.dedup();
    let mut projects = HashMap::new();
    for chunk in ids.chunks(50) {
        let value = request_json(cf_request(client.post(format!("{base}/mods")).json(&json!({"modIds":chunk})), key)).await?;
        for item in value["data"].as_array().ok_or("Invalid CurseForge project batch response")? {
            if let (Some(id), Some(name)) = (item["id"].as_u64(), nonempty_string(&item["name"])) {
                let mut authors = Vec::new();
                if let Some(items) = item["authors"].as_array() {
                    for author in items {
                        if let Some(name) = nonempty_string(&author["name"]) {
                            if !authors.contains(&name) { authors.push(name); }
                        }
                    }
                }
                projects.insert(id.to_string(), ProjectPresentation {
                    name,
                    icon_url: nonempty_string(&item["logo"]["thumbnailUrl"]),
                    authors,
                    website_url: nonempty_string(&item["links"]["websiteUrl"]),
                });
            }
        }
    }
    apply_presentation(deps, &projects);
    Ok(())
}
async fn resolve_mr(client: &reqwest::Client, base: &str, deps: &mut [Dependency]) -> Result<()> {
    for algorithm in ["sha512", "sha1"] {
        let hashes: Vec<String> = deps.iter().filter(|d| d.project_id.is_none()).filter_map(|d| d.hashes.get(algorithm).cloned()).collect();
        let mut versions = HashMap::new();
        for chunk in hashes.chunks(100) {
            let value = request_json(client.post(format!("{base}/version_files")).json(&json!({"hashes":chunk,"algorithm":algorithm}))).await?;
            for (hash, version) in value.as_object().ok_or("Invalid Modrinth hash response")? {
                versions.insert(hash.clone(), version.clone());
            }
        }
        for dependency in deps.iter_mut().filter(|d| d.project_id.is_none()) {
            if let Some(value) = dependency.hashes.get(algorithm).and_then(|hash| versions.get(hash)) {
                dependency.project_id = value["project_id"].as_str().map(str::to_string);
                dependency.file_id = value["id"].as_str().map(str::to_string);
            }
        }
    }
    let mut ids: Vec<String> = deps.iter().filter_map(|d| d.project_id.clone()).collect();
    ids.sort();
    ids.dedup();
    let mut projects = HashMap::new();
    let mut project_teams = HashMap::new();
    for chunk in ids.chunks(100) {
        let ids = serde_json::to_string(chunk).map_err(|e| e.to_string())?;
        let value = request_json(client.get(format!("{base}/projects")).query(&[("ids", ids)])).await?;
        for project in value.as_array().ok_or("Invalid Modrinth projects response")? {
            if let (Some(id), Some(name)) = (project["id"].as_str(), nonempty_string(&project["title"])) {
                projects.insert(id.to_string(), ProjectPresentation { name, icon_url: nonempty_string(&project["icon_url"]), authors: vec![], website_url: nonempty_string(&project["source_url"]) });
                if let Some(team) = nonempty_string(&project["team"]) { project_teams.insert(id.to_string(), team); }
            }
        }
    }
    let mut teams: Vec<String> = project_teams.values().cloned().collect();
    teams.sort();
    teams.dedup();
    let mut team_authors: HashMap<String, Vec<String>> = HashMap::new();
    for chunk in teams.chunks(100) {
        let ids = serde_json::to_string(chunk).map_err(|e| e.to_string())?;
        // Attribution is optional enrichment. Failed/private team lookups leave
        // authors empty rather than discarding verified pack contents or guessing.
        let Ok(value) = request_json(client.get(format!("{base}/teams")).query(&[("ids", ids)])).await else { continue; };
        let Some(groups) = value.as_array() else { continue; };
        for members in groups.iter().filter_map(Value::as_array) {
            let mut by_team: HashMap<String, Vec<(String, bool)>> = HashMap::new();
            for member in members.iter().filter(|member| member["accepted"].as_bool() != Some(false)) {
                if let (Some(team), Some(username)) = (nonempty_string(&member["team_id"]), nonempty_string(&member["user"]["username"])) {
                    let owner = member["role"].as_str().is_some_and(|role| role.eq_ignore_ascii_case("owner")) || member["is_owner"].as_bool() == Some(true);
                    by_team.entry(team).or_default().push((username, owner));
                }
            }
            for (team, members) in by_team {
                let has_owner = members.iter().any(|(_, owner)| *owner);
                let authors = team_authors.entry(team).or_default();
                for (username, owner) in members {
                    if (!has_owner || owner) && !authors.contains(&username) { authors.push(username); }
                }
            }
        }
    }
    for (id, team) in project_teams {
        if let (Some(project), Some(authors)) = (projects.get_mut(&id), team_authors.get(&team)) { project.authors = authors.clone(); }
    }
    apply_presentation(deps, &projects);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::Query,
        routing::{get, post},
        Router,
    };
    use std::{
        io::Write,
        sync::{Arc, Mutex},
    };

    fn zip(name: &str, data: &[u8]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(
                name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
        writer.write_all(data).unwrap();
        writer.finish().unwrap().into_inner()
    }
    fn cf_pack(count: usize) -> Vec<u8> {
        zip("manifest.json", json!({"minecraft":{"version":"1.20.1","modLoaders":[{"id":"forge-47.2.0-beta-1"}]},"files":(1..=count).map(|id| json!({"projectID":id,"fileID":id+1000,"required":true})).collect::<Vec<_>>()}).to_string().as_bytes())
    }
    fn mr_pack(count: usize) -> Vec<u8> {
        zip("modrinth.index.json", json!({"formatVersion":1,"game":"minecraft","versionId":"pack-v1","name":"Pack","dependencies":{"minecraft":"1.21.1","neoforge":"21.1.72"},"files":(0..count).map(|i| json!({"path":format!("mods/mod-{i}.jar"),"hashes":{"sha512":format!("{i:0128x}")},"downloads":[]})).chain([json!({"path":"resourcepacks/not-a-mod.zip","hashes":{},"downloads":[]})]).collect::<Vec<_>>()}).to_string().as_bytes())
    }
    async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (url, task)
    }
    #[test]
    fn parses_exact_versions_and_contents_not_relations() {
        let m = parse_archive(&cf_pack(3), true).unwrap();
        let v = serde_json::to_value(m).unwrap();
        assert_eq!(v["game_versions"], json!(["1.20.1"]));
        assert_eq!(
            v["loaders"],
            json!([{"id":"forge","version":"47.2.0-beta-1"}])
        );
        assert_eq!(v["dependencies"][2]["file_id"], "1003");
        assert_eq!(v["dependencies"][2]["project_id"], "3");
        let m = parse_archive(&mr_pack(3), false).unwrap();
        assert_eq!(m.loaders[0].version, "21.1.72");
        assert_eq!(m.loaders[0].id, "neoforge");
        assert_eq!(m.dependencies.len(), 3);
        assert_eq!(m.dependencies[0].name, "mod-0.jar");
        assert!(m.dependencies[0].project_id.is_none());
        assert!(!m.dependencies[0].resolved);
    }
    #[test]
    fn missing_manifest_and_unknown_versions_are_not_fabricated() {
        assert!(parse_archive(&zip("README", b"server pack"), true)
            .unwrap_err()
            .contains("no manifest"));
        let m = zip("manifest.json", br#"{"minecraft":{"version":"1.20.1"}}"#);
        assert!(parse_archive(&m, true).unwrap().loaders.is_empty());
        let m = zip(
            "manifest.json",
            br#"{"minecraft":{"version":"1.20.1","modLoaders":[{"id":"forge-"}]}}"#,
        );
        assert!(parse_archive(&m, true).is_err());
        let m = zip(
            "modrinth.index.json",
            br#"{"game":"minecraft","versionId":"a","name":"a","dependencies":{}}"#,
        );
        assert!(parse_archive(&m, false).is_err());
    }
    #[test]
    fn bounds_decompressed_manifest_and_rejects_invalid_zip() {
        let m = zip("manifest.json", &vec![b' '; MAX_MANIFEST as usize + 1]);
        assert!(parse_archive(&m, true).unwrap_err().contains("size limit"));
        assert!(parse_archive(b"not zip", true).is_err());
    }
    #[tokio::test]
    async fn cf_resolves_every_batch_without_truncation() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_handler = seen.clone();
        let app = Router::new().route("/mods", post(move |Json(v): Json<Value>| {
            let seen = seen_handler.clone();
            async move {
                let ids = v["modIds"].as_array().unwrap();
                seen.lock().unwrap().push(ids.len());
                Json(json!({"data": ids.iter().map(|id| json!({
                    "id":id,"name":format!("Mod {id}"),
                    "logo":{"thumbnailUrl":format!("https://example.test/{id}.png")},
                    "links":{"websiteUrl":format!("https://example.test/{id}/site")},
                    "authors":[{"name":format!("Author {id}")},{"name":"Coauthor"},{"name":"Coauthor"},{"name":""}]
                })).collect::<Vec<_>>()}))
            }
        }));
        let (base, task) = serve(app).await;
        let mut m = parse_archive(&cf_pack(123), true).unwrap();
        resolve_cf(&reqwest::Client::new(), &base, "", &mut m.dependencies).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), vec![50, 50, 23]);
        for (index, dependency) in m.dependencies.iter().enumerate() {
            let id = index + 1;
            assert!(dependency.resolved);
            assert_eq!(dependency.name, format!("Mod {id}"));
            assert_eq!(dependency.icon_url, Some(format!("https://example.test/{id}.png")));
            assert_eq!(dependency.authors, [format!("Author {id}"), "Coauthor".into()]);
            assert_eq!(dependency.website_url, Some(format!("https://example.test/{id}/site")));
        }
        let value = serde_json::to_value(&m).unwrap();
        assert_eq!(value["dependencies"][122]["icon_url"], "https://example.test/123.png");
        assert_eq!(value["dependencies"][122]["authors"], json!(["Author 123", "Coauthor"]));
        assert_eq!(value["dependencies"][122]["website_url"], "https://example.test/123/site");
        task.abort();
    }
    #[tokio::test]
    async fn mr_resolves_all_hashes_and_project_chunks() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_handler = seen.clone();
        let team_seen = Arc::new(Mutex::new(Vec::new()));
        let team_seen_handler = team_seen.clone();
        let app = Router::new()
            .route("/version_files", post(|Json(v): Json<Value>| async move {
                let mut result = serde_json::Map::new();
                for hash in v["hashes"].as_array().unwrap() {
                    let hash = hash.as_str().unwrap();
                    result.insert(hash.into(), json!({"project_id":hash,"id":format!("v{hash}")}));
                }
                Json(Value::Object(result))
            }))
            .route("/projects", get(move |Query(q): Query<HashMap<String, String>>| {
                let seen = seen_handler.clone();
                async move {
                    let ids: Vec<String> = serde_json::from_str(&q["ids"]).unwrap();
                    seen.lock().unwrap().push(ids.len());
                    Json(json!(ids.iter().map(|id| json!({"id":id,"title":format!("Title {id}"),"icon_url":format!("https://example.test/{id}.png"),"source_url":format!("https://example.test/{id}/source"),"team":format!("team{id}")})).collect::<Vec<_>>()))
                }
            }))
            .route("/teams", get(move |Query(q): Query<HashMap<String,String>>| {
                let seen = team_seen_handler.clone();
                async move {
                    let ids: Vec<String> = serde_json::from_str(&q["ids"]).unwrap();
                    seen.lock().unwrap().push(ids.len());
                    Json(json!(ids.iter().map(|id| vec![
                        json!({"team_id":id,"role":"Member","accepted":true,"user":{"username":"Contributor"}}),
                        json!({"team_id":id,"role":"Owner","accepted":false,"user":{"username":"InvitedOwner"}}),
                        json!({"team_id":id,"role":"Owner","accepted":true,"user":{"username":format!("Owner {id}")}})
                    ]).collect::<Vec<_>>()))
                }
            }));
        let (base, task) = serve(app).await;
        let mut m = parse_archive(&mr_pack(205), false).unwrap();
        resolve_mr(&reqwest::Client::new(), &base, &mut m.dependencies).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), vec![100, 100, 5]);
        assert_eq!(*team_seen.lock().unwrap(), vec![100, 100, 5]);
        for dependency in &m.dependencies {
            let id = dependency.project_id.as_ref().unwrap();
            assert!(dependency.resolved && dependency.name.starts_with("Title "));
            assert_eq!(dependency.icon_url, Some(format!("https://example.test/{id}.png")));
            assert_eq!(dependency.authors, [format!("Owner team{id}")]);
            assert_eq!(dependency.website_url, Some(format!("https://example.test/{id}/source")));
        }
        let value = serde_json::to_value(&m).unwrap();
        assert!(value["dependencies"][204]["icon_url"].as_str().unwrap().ends_with(".png"));
        assert_eq!(value["dependencies"][204]["authors"].as_array().unwrap().len(), 1);
        assert!(value["dependencies"][204]["website_url"].as_str().unwrap().ends_with("/source"));
        task.abort();
    }
    #[tokio::test]
    async fn restricted_download_and_wrong_project_are_honest_errors() {
        let app = Router::new()
            .route("/mods/1/files/2", get(|| async { Json(json!({"data":{"modId":1,"id":2,"downloadUrl":null,"dependencies":[{"modId":999}]}})) }))
            .route("/project/pack", get(|| async { Json(json!({"id":"pack"})) }))
            .route("/version/badcdn", get(|| async { Json(json!({"id":"badcdn","project_id":"pack","files":[{"filename":"pack.mrpack","url":"http://127.0.0.1/no-fetch"}]})) }))
            .route("/version/ver", get(|| async { Json(json!({"id":"ver","project_id":"other"})) }));
        let (base, task) = serve(app).await;
        let state = ModpackApiState::default();
        let error = load(&state, "curseforge", "1", "2", &base, &base)
            .await
            .unwrap_err();
        assert!(error.contains("restricted"));
        let error = load(&state, "modrinth", "pack", "ver", &base, &base)
            .await
            .unwrap_err();
        assert!(error.contains("does not belong"));
        let error = load(&state, "modrinth", "pack", "badcdn", &base, &base).await.unwrap_err();
        assert_eq!(error, "Untrusted archive download URL");
        let error = load(&state, "local", "pack", "ver", &base, &base)
            .await
            .unwrap_err();
        assert_eq!(respond(Err(error), false).status(), StatusCode::BAD_REQUEST);
        task.abort();
    }
    #[tokio::test]
    async fn rejects_streams_over_limit_and_http_denials() {
        let (base, task) = serve(
            Router::new()
                .route("/large", get(|| async { "123456789" }))
                .route("/denied", get(|| async { StatusCode::FORBIDDEN })),
        )
        .await;
        let client = reqwest::Client::new();
        assert!(bytes(client.get(format!("{base}/large")), 8)
            .await
            .unwrap_err()
            .contains("size limit"));
        assert!(bytes(client.get(format!("{base}/denied")), 100)
            .await
            .unwrap_err()
            .contains("403"));
        task.abort();
    }
    #[tokio::test]
    async fn selected_cf_archive_is_downloaded_and_parsed_end_to_end() {
        let app = Router::new().route("/mods/1/files/2", get(|| async {
            Json(json!({"data":{"modId":1,"id":2,"downloadUrl":"https://edge.forgecdn.net/files/0/2/pack.zip","dependencies":[{"modId":999}]}}))
        })).route("/pack", get(|| async { cf_pack(2) }))
          .route("/mods", post(|| async { Json(json!({"data":[{"id":1,"name":"First"},{"id":2,"name":"Second"}]})) }));
        let (base, task) = serve(app).await;
        let m = load_with_archive_transport(
            &ModpackApiState::default(),
            "curseforge",
            "curseforge:1",
            "2",
            &base,
            &base,
            |_| format!("{base}/pack"),
        )
        .await
        .unwrap();
        assert_eq!(m.game_versions, ["1.20.1"]);
        assert_eq!(m.dependencies.len(), 2);
        assert_eq!(m.dependencies[1].name, "Second");
        assert_eq!(m.dependencies[1].file_id.as_deref(), Some("1002"));
        task.abort();
    }
    #[tokio::test]
    async fn selected_mrpack_hash_misses_keep_honest_filenames() {
        let app = Router::new().route("/project/pack", get(|| async { Json(json!({"id":"pack"})) }))
            .route("/version/ver", get(|| async {
                Json(json!({"id":"ver","project_id":"pack","dependencies":[{"project_id":"wrong"}],"files":[{"filename":"pack.mrpack","primary":true,"url":"https://cdn.modrinth.com/data/test/pack.mrpack"}]}))
            })).route("/pack", get(|| async { mr_pack(1) }))
            .route("/version_files", post(|| async { Json(json!({})) }));
        let (base, task) = serve(app).await;
        let m = load_with_archive_transport(
            &ModpackApiState::default(),
            "modrinth",
            "pack",
            "ver",
            &base,
            &base,
            |_| format!("{base}/pack"),
        )
        .await
        .unwrap();
        assert_eq!(m.game_versions, ["1.21.1"]);
        assert_eq!(m.dependencies.len(), 1);
        assert_eq!(m.dependencies[0].name, "mod-0.jar");
        assert!(m.dependencies[0].project_id.is_none());
        assert!(!m.dependencies[0].resolved);
        task.abort();
    }
    #[test]
    fn successful_metadata_cache_is_bounded_and_expires_without_sliding_ttl() {
        let mut cache = MetadataCache::default();
        let start = Instant::now();
        let key = |i: usize| ("curseforge".to_string(), "origin".to_string(), i.to_string(), "1".to_string());
        for i in 0..=CACHE_CAPACITY {
            cache.insert(
                key(i),
                parse_archive(&cf_pack(1), true).unwrap(),
                start + Duration::from_millis(i as u64),
            );
            assert!(cache.entries.len() <= CACHE_CAPACITY);
        }
        assert_eq!(cache.entries.len(), CACHE_CAPACITY);
        assert!(cache.get(&key(0), start + Duration::from_secs(1)).is_none());
        let mut hit = cache
            .get(&key(1), start + Duration::from_secs(299))
            .unwrap();
        hit.game_versions.clear();
        assert_eq!(
            cache
                .get(&key(1), start + Duration::from_secs(299))
                .unwrap()
                .game_versions,
            ["1.20.1"]
        );
        assert!(cache
            .get(&key(1), start + CACHE_TTL + Duration::from_millis(1))
            .is_none());
        cache.prune(start + CACHE_TTL + Duration::from_secs(1));
        assert!(cache.entries.is_empty());
    }
    fn range_app(mut data: Vec<u8>, padding: u64, transferred: Arc<Mutex<Vec<usize>>>) -> Router {
        let end = data.len() - 22;
        let directory = zip_u32(&data, end + 16).unwrap() as u64;
        data[end + 16..end + 20].copy_from_slice(&((directory + padding) as u32).to_le_bytes());
        let total = data.len() as u64 + padding;
        let data = Arc::new(data);
        Router::new().route(
            "/pack",
            get(move |headers: axum::http::HeaderMap| {
                let data = data.clone();
                let transferred = transferred.clone();
                async move {
                    let range = headers["range"]
                        .to_str()
                        .unwrap()
                        .strip_prefix("bytes=")
                        .unwrap();
                    let (start, end) = if let Some(suffix) = range.strip_prefix('-') {
                        (
                            total.saturating_sub(suffix.parse::<u64>().unwrap()),
                            total - 1,
                        )
                    } else {
                        let (start, end) = range.split_once('-').unwrap();
                        (start.parse::<u64>().unwrap(), end.parse::<u64>().unwrap())
                    };
                    assert!(end < total);
                    let body: Vec<u8> = (start..=end)
                        .map(|i| {
                            if i < directory {
                                data[i as usize]
                            } else if i < directory + padding {
                                0
                            } else {
                                data[(i - padding) as usize]
                            }
                        })
                        .collect();
                    transferred.lock().unwrap().push(body.len());
                    (
                        StatusCode::PARTIAL_CONTENT,
                        [
                            ("content-range", format!("bytes {start}-{end}/{total}")),
                            ("etag", "\"stable-pack\"".into()),
                        ],
                        body,
                    )
                }
            }),
        )
    }
    #[tokio::test]
    async fn ranged_large_pack_reads_only_directory_and_deflated_manifest() {
        let manifest_archive = cf_pack(12);
        let manifest = {
            let mut archive = zip::ZipArchive::new(Cursor::new(manifest_archive)).unwrap();
            let mut text = String::new();
            archive
                .by_name("manifest.json")
                .unwrap()
                .read_to_string(&mut text)
                .unwrap();
            text
        };
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("manifest.json", options).unwrap();
        writer.write_all(manifest.as_bytes()).unwrap();
        // Force a separate bounded central-directory request (larger than suffix).
        for i in 0..1500 {
            writer
                .start_file(format!("overrides/{i:04}-{}.txt", "a".repeat(60)), options)
                .unwrap();
        }
        let archive = writer.finish().unwrap().into_inner();
        let transferred = Arc::new(Mutex::new(Vec::new()));
        let (base, task) = serve(range_app(archive, 300 * 1024 * 1024, transferred.clone())).await;
        let data = remote_manifest_archive(&reqwest::Client::new(), &format!("{base}/pack"), true)
            .await
            .unwrap();
        let m = parse_archive(&data, true).unwrap();
        assert_eq!(m.dependencies.len(), 12);
        assert_eq!(m.loaders[0].version, "47.2.0-beta-1");
        assert!(data.len() < 10000);
        let requests = transferred.lock().unwrap();
        assert_eq!(requests.len(), 4); // suffix, directory, local header, manifest
        assert!(requests.iter().sum::<usize>() < 512 * 1024);
        task.abort();
    }
    #[tokio::test]
    async fn ranged_stored_manifest_and_ignored_range_fallback() {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(
                "manifest.json",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer
            .write_all(br#"{"minecraft":{"version":"1.21.1"},"files":[]}"#)
            .unwrap();
        let archive = writer.finish().unwrap().into_inner();
        let transferred = Arc::new(Mutex::new(Vec::new()));
        let (base, task) = serve(range_app(archive, 0, transferred.clone())).await;
        let data = remote_manifest_archive(&reqwest::Client::new(), &format!("{base}/pack"), true)
            .await
            .unwrap();
        assert_eq!(
            parse_archive(&data, true).unwrap().game_versions,
            ["1.21.1"]
        );
        assert_eq!(transferred.lock().unwrap().len(), 3);
        task.abort();
        let (base, task) = serve(Router::new().route("/pack", get(|| async { cf_pack(2) }))).await;
        let data = remote_manifest_archive(&reqwest::Client::new(), &format!("{base}/pack"), true)
            .await
            .unwrap();
        assert_eq!(parse_archive(&data, true).unwrap().dependencies.len(), 2);
        task.abort();
    }
    #[tokio::test]
    async fn ranged_bounds_and_header_validation_are_enforced() {
        let mut data = cf_pack(1);
        let end = data.len() - 22;
        data[end + 12..end + 16].copy_from_slice(&((MAX_DIRECTORY + 1) as u32).to_le_bytes());
        let (base, task) = serve(range_app(data, 0, Arc::default())).await;
        assert!(
            remote_manifest_archive(&reqwest::Client::new(), &format!("{base}/pack"), true)
                .await
                .unwrap_err()
                .contains("directory")
        );
        task.abort();
        let app = Router::new().route(
            "/pack",
            get(|| async {
                (
                    StatusCode::PARTIAL_CONTENT,
                    [("content-range", "bytes 0-4/5")],
                    "bad",
                )
            }),
        );
        let (base, task) = serve(app).await;
        assert!(
            remote_manifest_archive(&reqwest::Client::new(), &format!("{base}/pack"), true)
                .await
                .unwrap_err()
                .contains("Truncated archive range")
        );
        task.abort();
        let data = zip("manifest.json", &vec![b' '; MAX_MANIFEST as usize + 1]);
        let (base, task) = serve(range_app(data, 0, Arc::default())).await;
        assert!(
            remote_manifest_archive(&reqwest::Client::new(), &format!("{base}/pack"), true)
                .await
                .unwrap_err()
                .contains("oversized")
        );
        task.abort();
    }
    #[tokio::test]
    #[ignore = "explicit live upstream verification; optional CF API key must be supplied via environment"]
    async fn live_selected_pack_metadata() {
        let state = ModpackApiState::default();
        let m = if let Ok(version) = std::env::var("MCS_METADATA_LIVE_VERSION") {
            load(&state, "curseforge", "925200", &version, CF.1, MR.1)
                .await
                .unwrap()
        } else {
            let url = std::env::var("MCS_METADATA_LIVE_ARCHIVE_URL")
                .expect("supply a live archive URL or selected ATM10 version ID");
            let data = remote_manifest_archive(&state.http_client, &url, true)
                .await
                .unwrap();
            assert!(data.len() < MAX_MANIFEST as usize + 131100);
            parse_archive(&data, true).unwrap()
        };
        assert!(!m.game_versions.is_empty());
        assert!(!m.dependencies.is_empty());
        println!(
            "Live pack: game_versions={:?}, loaders={:?}, contained_mods={}, resolved_names={}",
            m.game_versions,
            m.loaders,
            m.dependencies.len(),
            m.dependencies.iter().filter(|d| d.resolved).count()
        );
    }
    #[tokio::test]
    async fn ranged_modrinth_index_and_crc_validation() {
        let (base, task) = serve(range_app(mr_pack(3), 0, Arc::default())).await;
        let data = remote_manifest_archive(&reqwest::Client::new(), &format!("{base}/pack"), false)
            .await
            .unwrap();
        let m = parse_archive(&data, false).unwrap();
        assert_eq!(m.dependencies.len(), 3);
        assert_eq!(m.loaders[0].version, "21.1.72");
        task.abort();
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(
                "manifest.json",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer
            .write_all(br#"{"minecraft":{"version":"1.21.1"}}"#)
            .unwrap();
        let mut data = writer.finish().unwrap().into_inner();
        let pos = data.windows(6).position(|s| s == b"1.21.1").unwrap();
        data[pos + 5] = b'2'; // Valid JSON but wrong CRC: must not accept it.
        let (base, task) = serve(range_app(data, 0, Arc::default())).await;
        let data = remote_manifest_archive(&reqwest::Client::new(), &format!("{base}/pack"), true)
            .await
            .unwrap();
        assert!(parse_archive(&data, true).is_err());
        task.abort();
    }
    #[tokio::test]
    async fn unsupported_range_statuses_retry_bounded_plain_get_but_not_denials() {
        for status in [
            StatusCode::NOT_IMPLEMENTED,
            StatusCode::METHOD_NOT_ALLOWED,
            StatusCode::RANGE_NOT_SATISFIABLE,
            StatusCode::FORBIDDEN,
            StatusCode::UNAUTHORIZED,
        ] {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let seen_handler = seen.clone();
            let app = Router::new().route(
                "/pack",
                get(move |headers: axum::http::HeaderMap| {
                    let seen = seen_handler.clone();
                    async move {
                        let ranged = headers.contains_key("range");
                        seen.lock().unwrap().push(ranged);
                        if ranged {
                            (status, Vec::new())
                        } else {
                            assert!(!headers.contains_key("if-range"));
                            (StatusCode::OK, mr_pack(3))
                        }
                    }
                }),
            );
            let (base, task) = serve(app).await;
            let result =
                remote_manifest_archive(&reqwest::Client::new(), &format!("{base}/pack"), false)
                    .await;
            if matches!(status, StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED) {
                assert!(result.is_err());
                assert_eq!(*seen.lock().unwrap(), vec![true]);
            } else {
                assert_eq!(
                    parse_archive(&result.unwrap(), false)
                        .unwrap()
                        .dependencies
                        .len(),
                    3
                );
                assert_eq!(*seen.lock().unwrap(), vec![true, false]);
            }
            task.abort();
        }
    }
    #[tokio::test]
    async fn unsupported_range_plain_get_still_enforces_archive_bound() {
        let app = Router::new().route(
            "/pack",
            get(|headers: axum::http::HeaderMap| async move {
                if headers.contains_key("range") {
                    StatusCode::NOT_IMPLEMENTED.into_response()
                } else {
                    let body = axum::body::Body::from_stream(futures_util::stream::pending::<
                        std::result::Result<axum::body::Bytes, std::io::Error>,
                    >());
                    ([("content-length", (MAX_ARCHIVE + 1).to_string())], body).into_response()
                }
            }),
        );
        let (base, task) = serve(app).await;
        let error =
            remote_manifest_archive(&reqwest::Client::new(), &format!("{base}/pack"), false)
                .await
                .unwrap_err();
        assert!(error.contains("size limit"));
        task.abort();
    }
    #[tokio::test]
    #[ignore = "explicit live Modrinth upstream verification"]
    async fn live_modrinth_fabulously_optimized_metadata() {
        let m = load(
            &ModpackApiState::default(),
            "modrinth",
            "fabulously-optimized",
            "FLkaba1E",
            CF.1,
            MR.1,
        )
        .await
        .unwrap();
        assert!(!m.dependencies.is_empty());
        assert!(m.dependencies.iter().any(|d| d.resolved));
        println!(
            "Live Modrinth: game_versions={:?}, loaders={:?}, contained_mods={}, resolved_names={}",
            m.game_versions,
            m.loaders,
            m.dependencies.len(),
            m.dependencies.iter().filter(|d| d.resolved).count()
        );
    }
}
