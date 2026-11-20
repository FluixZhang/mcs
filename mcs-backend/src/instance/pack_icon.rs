//! Instance-owned pack artwork. No external icon URL is used for rendering.
use std::{ffi::{CString, OsStr}, io::{Read, Write}, os::fd::AsRawFd, path::Path};
use sha2::Digest;
use crate::mod_enrichment::{AssetBytes, EnrichmentConfig, EnrichmentService, sniff_image_mime};
use super::{manager::{open_directory_nofollow, open_relative, require_single_link_regular}, ModpackOriginInfo};
pub(crate) const LIMIT: u64 = 512 * 1024;
const FILE: &str = "pack-icon";

pub fn route(id: &str) -> String { format!("/api/instances/{id}/icon") }
fn image(bytes: Vec<u8>) -> std::io::Result<AssetBytes> {
    if bytes.len() as u64 > LIMIT { return Err(std::io::Error::other("icon too large")) }
    let mime = sniff_image_mime(&bytes).ok_or_else(|| std::io::Error::other("unsupported icon format"))?;
    Ok(AssetBytes { key: format!("{:x}", sha2::Sha256::digest(&bytes)), bytes, mime: mime.into() })
}
pub(crate) fn upload(bytes: Vec<u8>, content_type: &str) -> std::io::Result<AssetBytes> {
    let icon = image(bytes)?;
    if !matches!(content_type, "image/png" | "image/jpeg" | "image/webp") || icon.mime != content_type {
        return Err(std::io::Error::other("unsupported or mismatched icon type"));
    }
    Ok(icon)
}

/// A presentation icon is independent of whether this server is a modpack.
/// Only expose instance-local URLs. GET revalidates the bytes and type.
pub(crate) fn display_url(meta: &super::InstanceMetadata) -> Option<String> {
    if meta.modpack_info.as_ref().is_some_and(|o| !o.disabled && o.icon_url.is_some()) {
        return Some(route(&meta.id));
    }
    let root = open_directory_nofollow(&meta.instance_dir).ok()?;
    let folder = open_relative(&root, OsStr::new(".mcs"), libc::O_RDONLY | libc::O_DIRECTORY).ok()?;
    let file = open_relative(&folder, OsStr::new(FILE), libc::O_RDONLY | libc::O_NONBLOCK).ok()?;
    require_single_link_regular(&file).ok()?;
    (file.metadata().ok()?.len() <= LIMIT).then(|| route(&meta.id))
}
fn read_file(dir: &Path, internal: bool, name: &str) -> std::io::Result<Option<AssetBytes>> {
    let root = open_directory_nofollow(dir)?;
    let folder = if internal {
        match open_relative(&root, OsStr::new(".mcs"), libc::O_RDONLY | libc::O_DIRECTORY) {
            Ok(folder) => folder, Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None), Err(e) => return Err(e),
        }
    } else { root };
    let mut file = match open_relative(&folder, OsStr::new(name), libc::O_RDONLY | libc::O_NONBLOCK) {
        Ok(file) => file, Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None), Err(e) => return Err(e),
    };
    require_single_link_regular(&file)?;
    if file.metadata()?.len() > LIMIT { return Err(std::io::Error::other("icon too large")) }
    let mut bytes = Vec::new(); Read::by_ref(&mut file).take(LIMIT + 1).read_to_end(&mut bytes)?;
    image(bytes).map(Some)
}
pub fn read(dir: &Path) -> std::io::Result<Option<AssetBytes>> { read_file(dir, true, FILE) }
pub(crate) fn save(dir: &Path, icon: &AssetBytes) -> std::io::Result<()> {
    image(icon.bytes.clone())?;
    let root = open_directory_nofollow(dir)?;
    // SAFETY: pinned directory descriptors and fixed NUL-terminated names.
    if unsafe { libc::mkdirat(root.as_raw_fd(), c".mcs".as_ptr(), 0o700) } < 0 {
        let error = std::io::Error::last_os_error(); if error.kind() != std::io::ErrorKind::AlreadyExists { return Err(error) }
    }
    let folder = open_relative(&root, OsStr::new(".mcs"), libc::O_RDONLY | libc::O_DIRECTORY)?;
    let name = format!(".pack-icon-{}-{}.tmp", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    let temporary = CString::new(name.as_str())?;
    let result = (|| {
        let mut file = open_relative(&folder, OsStr::new(&name), libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
        require_single_link_regular(&file)?; file.write_all(&icon.bytes)?; file.sync_all()?;
        if unsafe { libc::renameat(folder.as_raw_fd(), temporary.as_ptr(), folder.as_raw_fd(), c"pack-icon".as_ptr()) } < 0 { return Err(std::io::Error::last_os_error()) }
        folder.sync_all()
    })();
    if result.is_err() { unsafe { libc::unlinkat(folder.as_raw_fd(), temporary.as_ptr(), 0); } }
    result
}
/// Must run under the lifecycle gate. A download only fills an empty cache;
/// an explicit upload (or a faster request) may have completed during the fetch.
pub(crate) fn finish_lazy_download(dir: &Path, downloaded: AssetBytes) -> std::io::Result<AssetBytes> {
    if let Some(current) = read(dir)? { return Ok(current); }
    save(dir, &downloaded)?;
    Ok(downloaded)
}
/// Download bounded bytes without touching the destination's persistent files.
pub async fn download(scratch_root: &Path, source: Option<&str>) -> Option<AssetBytes> {
    let url = source.filter(|url| url.starts_with("https://"))?;
    let scratch = tempfile::Builder::new().prefix(".mcs-icon-fetch-").tempdir_in(scratch_root).ok()?;
    let mut config = EnrichmentConfig::new(scratch.path()); config.asset_max_bytes = LIMIT;
    let service = EnrichmentService::new(config).ok()?;
    tokio::time::timeout(std::time::Duration::from_secs(15), service.download_icon_bytes(url)).await.ok()?.ok()
}
/// Existing local bytes win: restart/render never depends on the source CDN.
/// Only known archive-root artwork names are inspected, never arbitrary paths.
pub async fn ensure(dir: &Path, source: Option<&str>) -> std::io::Result<Option<AssetBytes>> {
    if let Some(icon) = read(dir)? { return Ok(Some(icon)) }
    let mut icon = download(dir, source).await;
    if icon.is_none() {
        for name in ["icon.png", "pack.png", "icon.jpg", "pack.jpg", "icon.webp", "pack.webp"] {
            if let Ok(Some(local)) = read_file(dir, false, name) { icon = Some(local); break }
        }
    }
    if let Some(icon) = &icon { save(dir, icon)?; }
    Ok(icon)
}
pub async fn prepare(dir: &Path, id: &str, origin: &mut Option<ModpackOriginInfo>) -> Option<String> {
    let info = origin.as_mut()?;
    if info.disabled { info.icon_url = None; return None }
    let source = info.icon_url.take();
    match ensure(dir, source.as_deref()).await {
        Ok(Some(_)) => { info.icon_url = Some(route(id)); None }
        Ok(None) => source.map(|_| "整合包图标未取得".into()),
        Err(_) => Some("整合包图标保存失败".into()),
    }
}
/// API projection only; retain a legacy source privately for lazy local caching.
pub fn project(metadata: &mut super::InstanceMetadata) {
    let Some(origin) = metadata.modpack_info.as_mut() else { return };
    if origin.disabled { origin.icon_url = None; return }
    origin.icon_url = if origin.icon_url.is_some() || read(&metadata.instance_dir).ok().flatten().is_some() { Some(route(&metadata.id)) } else { None };
}

#[cfg(test)]
mod tests {
    use super::*;
    fn png() -> Vec<u8> { b"\x89PNG\r\n\x1a\nfixture image".to_vec() }
    #[test]
    fn late_download_returns_uploaded_icon_without_overwriting_it() {
        let dir = tempfile::tempdir().unwrap();
        // Reproduce the interleaving deterministically without a CDN or sleeps.
        assert!(read(dir.path()).unwrap().is_none());
        let stale = image(png()).unwrap();
        let uploaded = upload(include_bytes!("../../testdata/presentation.png").to_vec(), "image/png").unwrap();
        save(dir.path(), &uploaded).unwrap();
        assert_eq!(finish_lazy_download(dir.path(), stale).unwrap().key, uploaded.key);
        assert_eq!(read(dir.path()).unwrap().unwrap().bytes, uploaded.bytes);
    }
    #[tokio::test]
    async fn archive_icon_is_persisted_and_source_is_not_needed_after_restart() {
        let temp = tempfile::tempdir().unwrap(); std::fs::write(temp.path().join("icon.png"), png()).unwrap();
        let first = ensure(temp.path(), None).await.unwrap().unwrap();
        assert!(temp.path().join(".mcs/pack-icon").is_file()); std::fs::remove_file(temp.path().join("icon.png")).unwrap();
        let cached = ensure(temp.path(), Some("https://127.0.0.1/never-request")).await.unwrap().unwrap();
        assert_eq!(cached, first); assert_eq!(cached.mime, "image/png");
    }
    #[tokio::test]
    async fn installed_receipt_uses_local_route_for_archive_artwork() {
        let temp = tempfile::tempdir().unwrap(); std::fs::write(temp.path().join("pack.png"), png()).unwrap();
        let mut origin = Some(serde_json::from_value(serde_json::json!({"provider":"local","project_id":"pack","project_name":"Pack","version_id":"v1","version_name":"1","file_hashes":{}})).unwrap());
        assert!(prepare(temp.path(), "instance-1", &mut origin).await.is_none());
        assert_eq!(origin.unwrap().icon_url.as_deref(), Some("/api/instances/instance-1/icon"));
        assert_eq!(read(temp.path()).unwrap().unwrap().mime, "image/png");
    }
    #[test]
    fn fifo_and_hardlinked_icons_are_rejected_without_blocking() {
        let temp = tempfile::tempdir().unwrap(); std::fs::create_dir(temp.path().join(".mcs")).unwrap();
        let path = temp.path().join(".mcs/pack-icon");
        let name = CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(read(temp.path()).is_err()); std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, png()).unwrap(); std::fs::hard_link(&path, temp.path().join("linked.png")).unwrap();
        assert!(read(temp.path()).is_err());
    }
    #[tokio::test]
    async fn unsupported_and_oversized_icons_are_not_saved() {
        let temp = tempfile::tempdir().unwrap(); std::fs::write(temp.path().join("icon.png"), b"<svg onload='unsafe'/>").unwrap();
        assert!(ensure(temp.path(), None).await.unwrap().is_none());
        assert!(image(vec![0; LIMIT as usize + 1]).is_err()); assert!(!temp.path().join(".mcs/pack-icon").exists());
    }
    #[test]
    fn icon_io_never_follows_internal_or_file_symlinks() {
        let temp = tempfile::tempdir().unwrap(); let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), temp.path().join(".mcs")).unwrap();
        assert!(save(temp.path(), &image(png()).unwrap()).is_err()); assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
        assert!(read(temp.path()).is_err());
    }
}
