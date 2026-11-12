//! Remote provider imports: strict request validation and trusted CDN downloads.
//!
//! Only the provider's own metadata API is queried for the selected version, and
//! only its CDN hosts are downloaded from. Author-restricted files produce an
//! explicit error instead of a guessed URL. CurseForge's `edge.forgecdn.net`
//! sometimes returns 404 for a valid path, so the identical path on the permitted
//! `mediafilez.forgecdn.net` mirror is retried once.
use super::RemoteRequest;
use crate::fetcher::{ArtifactDownloadOptions, ArtifactFetcher, CurseForgeFileMeta, FetcherError};
use crate::instance::ModpackOriginInfo;
use crate::modpack::ModpackProvider;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Transport safety ceiling; actual archive/cache allowance comes from Config Store MB.
pub const MAX_REMOTE_ARCHIVE: u64 = 8192 * 1024 * 1024; // Hard ceiling; caller passes Config Store MB budget.
/// Redirect hops we will follow manually, validating every target host.
pub const MAX_REDIRECTS: usize = 5;

/// Identity of a concrete provider file (a "resource").
#[derive(Clone, Debug)]
pub struct FileRef {
    pub file_id: String,
    pub filename: String,
    pub sha1: Option<String>,
    pub server_pack: bool,
    pub download_url: Option<String>,
}

pub struct Resolved {
    /// URL of the archive that will actually be installed.
    pub url: String,
    pub sha1: Option<String>,
    pub filename: String,
    /// The provider release version the user selected (e.g. `v40`), distinct from
    /// any version id the archive itself declares internally.
    pub version_number: Option<String>,
    pub origin: ModpackOriginInfo,
    /// The release the user selected.
    pub selected: FileRef,
    /// The concrete archive preferred for installation (server pack when linked).
    pub installed: FileRef,
    /// Why the installed file was chosen (server pack vs default/client).
    pub selection_reason: String,
    /// Non-fatal selection warnings (for example a restricted server pack).
    pub warnings: Vec<String>,
    /// Selected client file URL, used to confirm metadata when the server
    /// archive carries no manifest.
    pub client_manifest_url: Option<String>,
}

/// Canonical provider id. Clients have sent both `curseforge` and `curse_forge`;
/// normalize casing and separators so either spelling selects the same provider.
pub fn normalize_provider(value: &str) -> String {
    value.trim().to_ascii_lowercase().replace('_', "")
}

pub fn validate(req: &RemoteRequest) -> Result<(), String> {
    match req.provider.as_str() {
        "curseforge" | "modrinth" => {}
        _ => return Err("provider must be 'curseforge' or 'modrinth'".into()),
    }
    let ok_id = |value: &str| {
        !value.is_empty()
            && value.len() <= 128
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !ok_id(&req.project_id) {
        return Err("project_id must be 1..128 ASCII letters/digits/-/_/.".into());
    }
    if !ok_id(&req.version_id) {
        return Err("version_id must be 1..128 ASCII letters/digits/-/_/.".into());
    }
    if let Some(name) = &req.name {
        if name.trim().is_empty() || name.len() > 200 || name.chars().any(char::is_control) {
            return Err("name must be 1..200 characters without control characters".into());
        }
    }
    Ok(())
}

/// Resolve the selected provider version into a concrete, trusted download.
pub async fn resolve(
    fetcher: &dyn ArtifactFetcher,
    req: &RemoteRequest,
) -> Result<Resolved, String> {
    match req.provider.as_str() {
        "curseforge" => resolve_curseforge(fetcher, req).await,
        "modrinth" => resolve_modrinth(fetcher, req).await,
        _ => Err("unsupported provider".into()),
    }
}

async fn resolve_curseforge(
    fetcher: &dyn ArtifactFetcher,
    req: &RemoteRequest,
) -> Result<Resolved, String> {
    let mod_id: u64 = req
        .project_id
        .parse()
        .map_err(|_| "CurseForge project_id must be numeric".to_string())?;
    let file_id: u64 = req
        .version_id
        .parse()
        .map_err(|_| "CurseForge version_id must be numeric".to_string())?;
    let files = fetcher
        .resolve_curseforge_files(&[file_id])
        .await
        .map_err(|error| format!("CurseForge metadata lookup failed: {error}"))?;
    let selected_file = files
        .into_iter()
        .find(|file| file.id == file_id && file.mod_id == mod_id)
        .ok_or("CurseForge file not found for the given project and version")?;

    // Server-first policy: prefer an explicit server pack when it is actually
    // downloadable. If the linked server file is restricted or missing we fall
    // back to the selected default file with a clear reason/warning; we never
    // bypass restrictions and never silently claim there was no server file.
    let (installed_file, server_pack, selection_reason, warnings, client_manifest_url) =
        if selected_file.is_server_pack {
            (
                selected_file.clone(),
                true,
                "standalone_server_pack".to_string(),
                Vec::new(),
                None,
            )
        } else if let Some(companion_id) = selected_file.server_pack_file_id {
            let companions = fetcher
                .resolve_curseforge_files(&[companion_id])
                .await
                .unwrap_or_default();
            match companions
                .into_iter()
                .find(|file| file.id == companion_id && file.mod_id == mod_id)
            {
                Some(companion) if companion.download_url.is_some() => (
                    companion,
                    true,
                    "linked_server_pack".to_string(),
                    Vec::new(),
                    selected_file.download_url.clone(),
                ),
                Some(_) => (
                    selected_file.clone(),
                    false,
                    "linked_server_pack_restricted".to_string(),
                    vec!["服务端文件不可用，使用默认包构建".to_string()],
                    None,
                ),
                None => (
                    selected_file.clone(),
                    false,
                    "linked_server_pack_missing".to_string(),
                    vec!["服务端文件不可用，使用默认包构建".to_string()],
                    None,
                ),
            }
        } else {
            (
                selected_file.clone(),
                false,
                "client_manifest".to_string(),
                Vec::new(),
                None,
            )
        };
    let url = installed_file.download_url.clone().ok_or(
        "The selected CurseForge file is author-restricted. Download it from CurseForge and upload the archive instead.",
    )?;
    let version_name = if selected_file.display_name.trim().is_empty() {
        selected_file.file_name.clone()
    } else {
        selected_file.display_name.clone()
    };
    let (project_name, project_slug, icon_url, summary) =
        match fetcher.get_modpack_detail(ModpackProvider::CurseForge, &mod_id.to_string()).await {
            Ok(detail) => (
                detail.summary.name,
                Some(detail.summary.slug),
                detail.summary.icon_url,
                Some(detail.summary.summary),
            ),
            Err(_) => (format!("CurseForge Modpack {mod_id}"), None, None, None),
        };
    let mut file_hashes = HashMap::new();
    if let Some(sha1) = &installed_file.sha1 {
        file_hashes.insert("sha1".to_string(), sha1.clone());
    }
    Ok(Resolved {
        url,
        sha1: installed_file.sha1.clone(),
        filename: installed_file.file_name.clone(),
        version_number: Some(version_name.clone()),
        origin: ModpackOriginInfo {
            provider: ModpackProvider::CurseForge,
            project_id: mod_id.to_string(),
            project_name,
            project_slug,
            version_id: file_id.to_string(),
            version_name,
            icon_url,
            summary,
            website_url: Some(format!(
                "https://www.curseforge.com/minecraft/modpacks/{mod_id}"
            )),
            file_hashes,
            disabled: false,
        },
        selected: cf_file_ref(&selected_file, selected_file.is_server_pack),
        installed: cf_file_ref(&installed_file, server_pack),
        selection_reason,
        warnings,
        client_manifest_url,
    })
}

fn cf_file_ref(file: &CurseForgeFileMeta, server_pack: bool) -> FileRef {
    FileRef {
        file_id: file.id.to_string(),
        filename: file.file_name.clone(),
        sha1: file.sha1.clone(),
        server_pack,
        download_url: file.download_url.clone(),
    }
}

async fn resolve_modrinth(
    fetcher: &dyn ArtifactFetcher,
    req: &RemoteRequest,
) -> Result<Resolved, String> {
    let detail = fetcher
        .get_modpack_detail(ModpackProvider::Modrinth, &req.project_id)
        .await
        .map_err(|error| format!("Modrinth metadata lookup failed: {error}"))?;
    let version = detail
        .versions
        .iter()
        .find(|version| version.version_id == req.version_id || version.version_number == req.version_id)
        .ok_or("Modrinth version not found for the given project")?;
    let url = version.primary_file.download_url.clone().ok_or(
        "This Modrinth file is download-restricted. Download it manually and upload the archive instead.",
    )?;
    // Modrinth has no native server-pack marker; the primary file is used for
    // both the selected release and the installed archive.
    let file_ref = FileRef {
        file_id: version.version_id.clone(),
        filename: version.primary_file.filename.clone(),
        sha1: version.primary_file.hashes.get("sha1").cloned(),
        server_pack: false,
        download_url: version.primary_file.download_url.clone(),
    };
    Ok(Resolved {
        url,
        sha1: file_ref.sha1.clone(),
        filename: file_ref.filename.clone(),
        version_number: Some(if version.version_number.trim().is_empty() {
            version.version_name.clone()
        } else {
            version.version_number.clone()
        }),
        origin: ModpackOriginInfo {
            provider: ModpackProvider::Modrinth,
            project_id: detail.summary.raw_id.clone(),
            project_name: detail.summary.name.clone(),
            project_slug: Some(detail.summary.slug.clone()),
            version_id: version.version_id.clone(),
            version_name: version.version_name.clone(),
            icon_url: detail.summary.icon_url.clone(),
            summary: Some(detail.summary.summary.clone()),
            website_url: Some(format!(
                "https://modrinth.com/modpack/{}",
                detail.summary.slug
            )),
            file_hashes: version.primary_file.hashes.clone(),
            disabled: false,
        },
        selected: file_ref.clone(),
        installed: file_ref,
        selection_reason: "client_manifest".to_string(),
        warnings: Vec::new(),
        client_manifest_url: None,
    })
}

/// Resolve and download the selected archive into `dest` using trusted CDNs only.
/// `budget` is the smaller of remaining retained storage and Config Store's
/// archive limit; it is enforced both on network streaming and CAS delivery.
/// with `(bytes_written, content_length)` as chunks arrive; the caller decides
/// how often that reaches the job snapshot.
///
/// When the resolved provider file carries a sha1 the archive is fetched through
/// the shared [`ArtifactFetcher`], which serves it from (and populates) the CAS
/// cache keyed by `sha1:<hash>` and verifies the hash. Repeated imports of the
/// same file therefore never re-download the pack. Only the no-hash fallback uses
/// the bounded manual stream with per-hop SSRF validation.
#[cfg(test)]
pub async fn download(
    http: &reqwest::Client, fetcher: &dyn ArtifactFetcher, req: &RemoteRequest,
    dest: &Path, budget: u64, on_progress: impl FnMut(u64, Option<u64>) + Send + 'static,
) -> Result<Resolved, String> {
    download_with_options(http, fetcher, req, dest, budget, ArtifactDownloadOptions::default(), on_progress).await
}

pub async fn download_with_options(
    http: &reqwest::Client,
    fetcher: &dyn ArtifactFetcher,
    req: &RemoteRequest,
    dest: &Path,
    budget: u64,
    mut options: ArtifactDownloadOptions,
    mut on_progress: impl FnMut(u64, Option<u64>) + Send + 'static,
) -> Result<Resolved, String> {
    let limit = budget.min(MAX_REMOTE_ARCHIVE);
    options.max_bytes = options.max_bytes.min(limit);
    if limit == 0 {
        return Err("Retained import archive quota reached".into());
    }
    let resolved = resolve(fetcher, req).await?;
    let url = trusted_url(&resolved.url)?;
    if let Some(log) = &options.log {
        log(format!("已选择平台文件 {}；本次下载上限 {} MB", resolved.filename, options.max_bytes / 1024 / 1024));
    }

    // Provider archives with a published sha1 go through the shared fetcher so
    // they are cached (and verified) instead of re-downloaded on every import.
    if let Some(sha1) = resolved.sha1.clone() {
        let name = resolved.filename.clone();
        let shared = Arc::new(Mutex::new(on_progress));
        let first = fetcher
            .fetch_artifact_with_options(
                url.as_str(),
                Some(("sha1", &sha1)),
                &name,
                dest,
                Some(boxed_progress(Arc::clone(&shared))),
                options.clone(),
            )
            .await;
        return match first {
            Ok(_) => Ok(resolved),
            Err(error) if is_forgecdn_edge(&url) && is_not_found(&error) => {
                let mut mirror = url.clone();
                mirror
                    .set_host(Some("mediafilez.forgecdn.net"))
                    .map_err(|_| "Cannot derive CurseForge mirror URL".to_string())?;
                fetcher
                    .fetch_artifact_with_options(
                        mirror.as_str(),
                        Some(("sha1", &sha1)),
                        &name,
                        dest,
                        Some(boxed_progress(Arc::clone(&shared))),
                        options.clone(),
                    )
                    .await
                    .map_err(|error| format!("CurseForge CDN mirror download failed: {error}"))?;
                Ok(resolved)
            }
            Err(error) => Err(error.to_string()),
        };
    }

    // No published hash: fall back to the bounded manual stream that validates
    // every redirect hop before following it.
    match fetch_with_redirects(http, &url, dest, limit, &mut on_progress).await {
        Ok(()) => Ok(resolved),
        Err(DlError::NotFound) if is_forgecdn_edge(&url) => {
            let mut mirror = url.clone();
            mirror
                .set_host(Some("mediafilez.forgecdn.net"))
                .map_err(|_| "Cannot derive CurseForge mirror URL".to_string())?;
            fetch_with_redirects(http, &mirror, dest, limit, &mut on_progress)
                .await
                .map_err(|error| format!("CurseForge CDN mirror download failed: {error}"))?;
            Ok(resolved)
        }
        Err(error) => Err(error.to_string()),
    }
}

/// Bridges an owned `FnMut(u64, Option<u64>)` progress sink into the shared
/// fetcher's `Fn(u64, u64)` callback (interior mutability; `total == 0` means an
/// unknown Content-Length).
fn boxed_progress<F>(shared: Arc<Mutex<F>>) -> Box<dyn Fn(u64, u64) + Send + Sync>
where
    F: FnMut(u64, Option<u64>) + Send + 'static,
{
    Box::new(move |current: u64, total: u64| {
        if let Ok(mut callback) = shared.lock() {
            callback(current, (total > 0).then_some(total));
        }
    })
}

/// True when a fetcher failure is a plain 404 (so the CurseForge edge URL can be
/// retried against the permitted `mediafilez` mirror).
fn is_not_found(error: &FetcherError) -> bool {
    match error {
        FetcherError::NotFound(_) => true,
        FetcherError::HttpStatusError { status, .. } => *status == 404,
        _ => false,
    }
}

/// Extra archives with an authoritative hash use the same bounded/retrying
/// file transfer as the primary download, not the metadata HTTP client.
pub async fn download_extra_with_fetcher(
    http: &reqwest::Client, fetcher: &dyn ArtifactFetcher, url: &str, dest: &Path,
    limit: u64, sha1: Option<&str>,
) -> Result<(), String> {
    let Some(sha1) = sha1 else { return download_extra(http, url, dest, limit, None).await };
    let url = trusted_url(url)?;
    let options = ArtifactDownloadOptions { max_bytes: limit.min(MAX_REMOTE_ARCHIVE), ..Default::default() };
    match fetcher.fetch_artifact_with_options(url.as_str(), Some(("sha1", sha1)), "additional-archive.zip", dest, None, options.clone()).await {
        Ok(_) => Ok(()),
        Err(e) if is_forgecdn_edge(&url) && is_not_found(&e) => {
            let mut mirror = url.clone();
            mirror.set_host(Some("mediafilez.forgecdn.net")).map_err(|_| "Invalid CDN mirror".to_string())?;
            fetcher.fetch_artifact_with_options(mirror.as_str(), Some(("sha1", sha1)), "additional-archive.zip", dest, None, options).await.map(|_| ()).map_err(|e| e.to_string())
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Download an additional trusted archive (for example the selected client pack
/// used only to confirm metadata, or a preferred server pack) into `dest`. Same
/// host allowlist and redirect policy as the primary archive. When `expected_sha1`
/// is provided the downloaded bytes are verified before being kept.
pub async fn download_extra(
    http: &reqwest::Client,
    url: &str,
    dest: &Path,
    limit: u64,
    expected_sha1: Option<&str>,
) -> Result<(), String> {
    let limit = limit.min(MAX_REMOTE_ARCHIVE);
    if limit == 0 {
        return Err("Retained import archive quota reached".into());
    }
    let url = trusted_url(url)?;
    fetch_with_redirects(http, &url, dest, limit, &mut |_current: u64, _total: Option<u64>| {})
        .await
        .map_err(|error| error.to_string())?;
    if let Some(expected) = expected_sha1 {
        let path = dest.to_path_buf();
        let actual = tokio::task::spawn_blocking(move || {
            super::archive::sha_hex(&path, super::archive::ShaAlgo::Sha1)
        })
        .await
        .map_err(|_| "server archive hashing task failed".to_string())??;
        if !actual.eq_ignore_ascii_case(expected) {
            let _ = tokio::fs::remove_file(dest).await;
            return Err(format!(
                "server archive checksum mismatch (expected {expected}, got {actual})"
            ));
        }
    }
    Ok(())
}

fn is_forgecdn_edge(url: &reqwest::Url) -> bool {
    url.host_str()
        .is_some_and(|host| host.ends_with("forgecdn.net") && host != "mediafilez.forgecdn.net")
}

/// Public HTTPS only, on a small set of provider/CDN hosts.
fn trusted_url(value: &str) -> Result<reqwest::Url, String> {
    let url = crate::installer::staging::validate_download_url(value)
        .map_err(|error| format!("Rejected download URL: {error}"))?;
    let host = url.host_str().unwrap_or_default();
    let permitted = host == "cdn.modrinth.com"
        || host == "forgecdn.net"
        || host.ends_with(".forgecdn.net");
    if !permitted {
        return Err(format!(
            "Download host '{host}' is not a trusted provider/CDN host"
        ));
    }
    Ok(url)
}

#[derive(Debug)]
enum DlError {
    NotFound,
    Other(String),
}

impl std::fmt::Display for DlError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DlError::NotFound => write!(formatter, "remote archive not found (404)"),
            DlError::Other(message) => write!(formatter, "{message}"),
        }
    }
}

/// Follow up to [`MAX_REDIRECTS`] redirects manually, validating every hop as a
/// trusted provider/CDN URL before requesting it. This is required because the
/// client intentionally does not follow redirects automatically.
async fn fetch_with_redirects(
    http: &reqwest::Client,
    url: &reqwest::Url,
    dest: &Path,
    limit: u64,
    on_progress: &mut (impl FnMut(u64, Option<u64>) + ?Sized),
) -> Result<(), DlError> {
    let mut current = url.clone();
    let mut redirects = 0usize;
    loop {
        let response = http
            .get(current.clone())
            .send()
            .await
            .map_err(|error| DlError::Other(format!("download request failed: {error}")))?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok());
            match next_hop(&current, location, redirects)? {
                Some(next) => {
                    current = next;
                    redirects += 1;
                    continue;
                }
                None => return Err(DlError::Other("redirect response without a usable Location".into())),
            }
        }
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(DlError::NotFound);
        }
        if !status.is_success() {
            return Err(DlError::Other(format!("download rejected with status {status}")));
        }
        return stream_to_file(response, dest, limit, on_progress).await;
    }
}

/// Decide the next trusted hop. `Ok(None)` means the response was not a
/// redirect and no hop is needed; `Err` means the target is missing, unsafe, or
/// the redirect budget is exhausted.
fn next_hop(
    current: &reqwest::Url,
    location: Option<&str>,
    redirects: usize,
) -> Result<Option<reqwest::Url>, DlError> {
    if redirects >= MAX_REDIRECTS {
        return Err(DlError::Other(format!(
            "too many redirects (maximum {MAX_REDIRECTS})"
        )));
    }
    let Some(location) = location else {
        return Ok(None);
    };
    let joined = current
        .join(location)
        .map_err(|_| DlError::Other("invalid redirect Location".into()))?;
    let next = trusted_url(joined.as_str()).map_err(DlError::Other)?;
    Ok(Some(next))
}

async fn stream_to_file(
    response: reqwest::Response,
    dest: &Path,
    limit: u64,
    on_progress: &mut (impl FnMut(u64, Option<u64>) + ?Sized),
) -> Result<(), DlError> {
    if response.content_length().is_some_and(|length| length > limit) {
        return Err(DlError::Other("remote archive exceeds the allowed size".into()));
    }
    // Content-Length is the download total when the CDN provides it; otherwise
    // progress is reported as an open-ended byte count.
    let total = response.content_length();
    let parent = dest.parent().ok_or_else(|| DlError::Other("no destination parent".into()))?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|error| DlError::Other(format!("cannot prepare destination: {error}")))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| DlError::Other(format!("cannot create temp file: {error}")))?;
    let mut size = 0u64;
    let mut response = response;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| DlError::Other(format!("download stream failed: {error}")))?
    {
        size = size
            .checked_add(chunk.len() as u64)
            .ok_or_else(|| DlError::Other("remote archive too large".into()))?;
        if size > limit {
            return Err(DlError::Other("remote archive exceeds the allowed size".into()));
        }
        std::io::Write::write_all(&mut temp, &chunk)
            .map_err(|error| DlError::Other(format!("cannot write archive: {error}")))?;
        // Byte progress is streamed to the caller; the worker throttles how
        // often it reaches the job snapshot, so this is not a per-chunk log.
        on_progress(size, total);
    }
    if size == 0 {
        return Err(DlError::Other("remote archive is empty".into()));
    }
    temp.as_file()
        .sync_all()
        .map_err(|error| DlError::Other(format!("cannot sync archive: {error}")))?;
    temp.persist(dest)
        .map_err(|error| DlError::Other(format!("cannot commit archive: {}", error.error)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetcher::MockModpackFetcher;

    fn request(provider: &str, project: &str, version: &str) -> RemoteRequest {
        RemoteRequest {
            provider: provider.into(),
            project_id: project.into(),
            version_id: version.into(),
            name: None,
        }
    }

    #[test]
    fn validates_provider_and_identifier_shape() {
        assert!(validate(&request("curseforge", "447101", "4423112")).is_ok());
        assert!(validate(&request("modrinth", "t1tOiUHZ", "abc123")).is_ok());
        assert!(validate(&request("spigot", "1", "2")).is_err());
        assert!(validate(&request("curseforge", "", "2")).is_err());
        assert!(validate(&request("curseforge", "1", "../etc")).is_err());
    }

    #[test]
    fn provider_spelling_is_normalized_before_validation() {
        for spelling in ["curseforge", "curse_forge", "Curse_Forge", "CURSEFORGE"] {
            let mut req = request(spelling, "447101", "4423112");
            req.provider = normalize_provider(&req.provider);
            assert_eq!(req.provider, "curseforge", "spelling {spelling}");
            assert!(validate(&req).is_ok(), "spelling {spelling}");
        }
        let mut unknown = request("spigot", "1", "2");
        unknown.provider = normalize_provider(&unknown.provider);
        assert!(validate(&unknown).is_err(), "unknown providers must still be rejected");
    }

    #[test]
    fn only_trusted_cdn_hosts_are_accepted() {
        assert!(trusted_url("https://cdn.modrinth.com/data/x/versions/y/pack.mrpack").is_ok());
        assert!(trusted_url("https://edge.forgecdn.net/files/1/2/pack.zip").is_ok());
        assert!(trusted_url("https://mediafilez.forgecdn.net/files/1/2/pack.zip").is_ok());
        assert!(trusted_url("https://evil.example.com/pack.zip").is_err());
        assert!(trusted_url("http://cdn.modrinth.com/x").is_err());
        assert!(trusted_url("https://user:pass@cdn.modrinth.com/x").is_err());
    }

    #[test]
    fn forgecdn_edge_detection_selects_mirror() {
        let edge = reqwest::Url::parse("https://edge.forgecdn.net/files/1/2/pack.zip").unwrap();
        let mirror =
            reqwest::Url::parse("https://mediafilez.forgecdn.net/files/1/2/pack.zip").unwrap();
        let modrinth = reqwest::Url::parse("https://cdn.modrinth.com/x").unwrap();
        assert!(is_forgecdn_edge(&edge));
        assert!(!is_forgecdn_edge(&mirror));
        assert!(!is_forgecdn_edge(&modrinth));
    }

    fn cf_file(
        id: u64,
        mod_id: u64,
        file_name: &str,
        url: Option<&str>,
        is_server_pack: bool,
        server_pack_file_id: Option<u64>,
    ) -> CurseForgeFileMeta {
        CurseForgeFileMeta {
            id,
            mod_id,
            display_name: String::new(),
            file_name: file_name.into(),
            download_url: url.map(str::to_string),
            is_server_pack,
            server_pack_file_id,
            sha1: Some(format!("sha1-{id}")),
            size_bytes: 1,
            game_versions: vec![],
            published_at: String::new(),
            download_count: 0,
            release_type: 1,
        }
    }

    #[tokio::test]
    async fn curseforge_prefers_linked_server_pack() {
        // Real pairing shape: client 8211462 links server 8211493.
        let fetcher = MockModpackFetcher::new();
        fetcher
            .register_curseforge_file(cf_file(
                8211462,
                396246,
                "Fabulously.Optimized-5.13.0.zip",
                Some("https://edge.forgecdn.net/files/8211/462/Fabulously.Optimized-5.13.0.zip"),
                false,
                Some(8211493),
            ))
            .await;
        fetcher
            .register_curseforge_file(cf_file(
                8211493,
                396246,
                "FabulouslyOptimized5.13.0.zip",
                Some("https://edge.forgecdn.net/files/8211/493/FabulouslyOptimized5.13.0.zip"),
                true,
                None,
            ))
            .await;
        let resolved = resolve(&fetcher, &request("curseforge", "396246", "8211462"))
            .await
            .unwrap();
        assert_eq!(resolved.installed.file_id, "8211493");
        assert!(resolved.installed.server_pack);
        assert_eq!(resolved.selected.file_id, "8211462");
        assert_eq!(resolved.selection_reason, "linked_server_pack");
        assert!(resolved.client_manifest_url.is_some());
        assert!(resolved.warnings.is_empty());

        // A restricted linked server file falls back to the default with a warning.
        let restricted = MockModpackFetcher::new();
        restricted
            .register_curseforge_file(cf_file(
                100,
                1,
                "client.zip",
                Some("https://edge.forgecdn.net/files/0/100/client.zip"),
                false,
                Some(200),
            ))
            .await;
        restricted
            .register_curseforge_file(cf_file(200, 1, "server.zip", None, true, None))
            .await;
        let fallback = resolve(&restricted, &request("curseforge", "1", "100"))
            .await
            .unwrap();
        assert_eq!(fallback.installed.file_id, "100");
        assert!(!fallback.installed.server_pack);
        assert_eq!(fallback.selection_reason, "linked_server_pack_restricted");
        assert!(!fallback.warnings.is_empty());
    }

    #[test]
    fn redirect_follows_trusted_hops() {
        let edge = reqwest::Url::parse("https://edge.forgecdn.net/files/8211/462/pack.zip").unwrap();
        // A non-redirect response needs no hop.
        assert!(next_hop(&edge, None, 0).unwrap().is_none());
        // A legitimate 302 to another trusted CDN is followed.
        let next = next_hop(
            &edge,
            Some("https://mediafilez.forgecdn.net/files/8211/462/pack.zip"),
            0,
        )
        .unwrap()
        .expect("trusted hop");
        assert_eq!(next.host_str(), Some("mediafilez.forgecdn.net"));
        // Relative Locations resolve against the current URL.
        let relative = next_hop(&edge, Some("/files/1/2/other.zip"), 0)
            .unwrap()
            .expect("relative hop");
        assert_eq!(relative.as_str(), "https://edge.forgecdn.net/files/1/2/other.zip");
    }

    #[test]
    fn redirect_rejects_private_and_untrusted_targets() {
        let edge = reqwest::Url::parse("https://edge.forgecdn.net/x").unwrap();
        for location in [
            "https://127.0.0.1/pack.zip",
            "https://10.0.0.5/pack.zip",
            "https://evil.example.com/pack.zip",
            "http://cdn.modrinth.com/pack.zip",
            "https://user:pass@cdn.modrinth.com/pack.zip",
        ] {
            assert!(
                next_hop(&edge, Some(location), 0).is_err(),
                "must reject redirect target {location}"
            );
        }
    }

    #[test]
    fn redirect_limit_is_enforced() {
        let edge = reqwest::Url::parse("https://edge.forgecdn.net/x").unwrap();
        assert!(next_hop(&edge, Some("https://cdn.modrinth.com/x"), MAX_REDIRECTS).is_err());
        assert!(next_hop(&edge, Some("https://cdn.modrinth.com/x"), MAX_REDIRECTS - 1).is_ok());
    }

    /// Live check of the real CurseForge edge -> mediafilez 302 chain. Gated by
    /// `MCS_LIVE_CDN` so offline CI never depends on the network.
    #[tokio::test]
    async fn live_forgecdn_redirect_is_followed() {
        if std::env::var("MCS_LIVE_CDN").is_err() {
            return;
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .unwrap();
        let url = trusted_url(
            "https://edge.forgecdn.net/files/8211/462/fabulously-optimized-5.13.0.zip",
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("pack.zip");
        fetch_with_redirects(&client, &url, &dest, MAX_REMOTE_ARCHIVE, &mut |_: u64, _: Option<u64>| {})
            .await
            .unwrap();
        assert!(std::fs::metadata(&dest).unwrap().len() > 0);
    }

    /// Metadata comes from a fixed CurseForge file while the artifact download is
    /// delegated to a real [`UnifiedArtifactFetcher`] against a local CDN. This
    /// exercises the exact `download` path production uses for hashed archives.
    struct CacheRewritingFetcher {
        inner: Arc<crate::fetcher::UnifiedArtifactFetcher>,
        file: CurseForgeFileMeta,
        local_url: String,
    }

    #[async_trait::async_trait]
    impl ArtifactFetcher for CacheRewritingFetcher {
        async fn resolve_vanilla_server(
            &self,
            _: &str,
        ) -> Result<crate::fetcher::VanillaServerMeta, FetcherError> {
            unimplemented!("not used by the cache test")
        }
        async fn resolve_paper_build(
            &self,
            _: &str,
            _: Option<u32>,
        ) -> Result<crate::fetcher::PaperServerMeta, FetcherError> {
            unimplemented!("not used by the cache test")
        }
        async fn search_modpacks(
            &self,
            _: &crate::modpack::ModpackSearchQuery,
        ) -> Result<crate::modpack::ModpackSearchResult, FetcherError> {
            unimplemented!("not used by the cache test")
        }
        async fn get_modpack_detail(
            &self,
            _: ModpackProvider,
            _: &str,
        ) -> Result<crate::modpack::ModpackDetail, FetcherError> {
            // `resolve` tolerates a missing detail and falls back to a generic name.
            Err(FetcherError::NotFound("no detail in the cache test".into()))
        }
        async fn resolve_curseforge_files(
            &self,
            _: &[u64],
        ) -> Result<Vec<CurseForgeFileMeta>, FetcherError> {
            Ok(vec![self.file.clone()])
        }
        async fn resolve_curseforge_mod_files(
            &self,
            _: u64,
        ) -> Result<Vec<CurseForgeFileMeta>, FetcherError> {
            unimplemented!("not used by the cache test")
        }
        async fn fetch_artifact(
            &self,
            _url: &str,
            expected_hash: Option<(&str, &str)>,
            original_name: &str,
            dest_path: &Path,
        ) -> Result<std::path::PathBuf, FetcherError> {
            self.inner
                .fetch_artifact(&self.local_url, expected_hash, original_name, dest_path)
                .await
        }
        async fn fetch_artifact_with_progress(
            &self,
            _url: &str,
            expected_hash: Option<(&str, &str)>,
            original_name: &str,
            dest_path: &Path,
            progress_callback: Option<Box<dyn Fn(u64, u64) + Send + Sync>>,
        ) -> Result<std::path::PathBuf, FetcherError> {
            // Ignore the trusted CDN URL and hit the local test server instead.
            self.inner
                .fetch_artifact_with_progress(
                    &self.local_url,
                    expected_hash,
                    original_name,
                    dest_path,
                    progress_callback,
                )
                .await
        }
        async fn is_cached(&self, algo: &str, hash: &str) -> bool {
            self.inner.is_cached(algo, hash).await
        }
    }

    /// A second import of the same provider file must be served from the CAS
    /// cache (key `sha1:<hash>`) without touching the network. The CDN is pointed
    /// at a dead port before the second import, so a cache miss would fail.
    #[tokio::test]
    async fn provider_import_second_call_is_served_from_cas_cache() {
        use crate::config::InMemoryConfigStore;
        use crate::fetcher::{DiskCasArtifactCache, UnifiedArtifactFetcher};
        use sha1::{Digest, Sha1};

        let body = vec![b'p'; 256 * 1024];
        let mut hasher = Sha1::new();
        hasher.update(&body);
        let sha1 = format!("{:x}", hasher.finalize());

        // A local server stands in for the provider CDN during the first import.
        let body_for_server = body.clone();
        let app = axum::Router::new().route(
            "/pack.zip",
            axum::routing::get(move || {
                let body = body_for_server.clone();
                async move { body }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let temp = tempfile::tempdir().unwrap();
        let cache = Arc::new(DiskCasArtifactCache::new(temp.path().join("cas")));
        let inner = Arc::new(UnifiedArtifactFetcher::new(
            Arc::new(InMemoryConfigStore::new()),
            Some(cache),
        ));
        let file = CurseForgeFileMeta {
            id: 42,
            mod_id: 7,
            display_name: "Test Pack".into(),
            file_name: "pack.zip".into(),
            download_url: Some("https://edge.forgecdn.net/files/1/42/pack.zip".into()),
            is_server_pack: false,
            server_pack_file_id: None,
            sha1: Some(sha1.clone()),
            size_bytes: body.len() as u64,
            game_versions: vec![],
            published_at: String::new(),
            download_count: 0,
            release_type: 1,
        };
        let fetcher = CacheRewritingFetcher {
            inner: Arc::clone(&inner),
            file: file.clone(),
            local_url: format!("http://{addr}/pack.zip"),
        };
        let http = reqwest::Client::new();
        let request = request("curseforge", "7", "42");

        // First import: cache miss, real download from the local CDN.
        let first_dest = temp.path().join("first/archive.zip");
        let progress = Arc::new(Mutex::new(Vec::<(u64, Option<u64>)>::new()));
        let sink = Arc::clone(&progress);
        let resolved = download(
            &http,
            &fetcher,
            &request,
            &first_dest,
            MAX_REMOTE_ARCHIVE,
            move |current: u64, total: Option<u64>| {
                if let Ok(mut seen) = sink.lock() {
                    seen.push((current, total));
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(resolved.sha1.as_deref(), Some(sha1.as_str()));
        assert_eq!(tokio::fs::read(&first_dest).await.unwrap(), body);
        assert!(!progress.lock().unwrap().is_empty(), "byte progress is reported");
        // The CAS key is `sha1:<lowercased hash>`; a hit is a live cached file.
        assert!(inner.is_cached("sha1", &sha1).await, "first import populates the CAS cache");

        // Second import: the CDN is gone, so only the cache can satisfy it.
        server.abort();
        let _ = server.await;
        let offline = CacheRewritingFetcher {
            inner: Arc::clone(&inner),
            file,
            local_url: "http://127.0.0.1:9/pack.zip".into(),
        };
        let second_dest = temp.path().join("second/archive.zip");
        download(
            &http,
            &offline,
            &request,
            &second_dest,
            MAX_REMOTE_ARCHIVE,
            |_: u64, _: Option<u64>| {},
        )
        .await
        .unwrap();
        assert_eq!(
            tokio::fs::read(&second_dest).await.unwrap(),
            body,
            "second import must be served from the CAS cache without the network"
        );
    }
}
