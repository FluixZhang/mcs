//! Immutable foundation inputs shared by server installation and validation.
//! Public operations are blocking. Runnable servers receive verified private files.
use crate::instance::manager::{open_directory_nofollow, open_relative};
use std::{
    collections::HashMap,
    fs::{self, File},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::Notify;

/// Process-wide digest-keyed SingleFlight so concurrent installations needing
/// the exact same verified foundation artifact wait on one transfer instead of
/// downloading duplicates.
fn singleflight_map() -> &'static Mutex<HashMap<String, Arc<Notify>>> {
    static MAP: OnceLock<Mutex<HashMap<String, Arc<Notify>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Run an async fetch+verify+store closure under a digest-keyed SingleFlight.
/// Followers wait for the leader to finish (then typically hit the cache on retry).
/// Returns `Ok(true)` if this caller was the leader and ran `work`, `Ok(false)` if it waited for an active peer.
pub async fn coordinate_singleflight<F, Fut, E>(key: &str, work: F) -> Result<bool, E>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<(), E>>,
{
    let (is_leader, notify) = {
        let mut map = singleflight_map().lock().unwrap();
        if let Some(existing) = map.get(key) {
            (false, existing.clone())
        } else {
            let n = Arc::new(Notify::new());
            map.insert(key.to_string(), n.clone());
            (true, n)
        }
    };
    if !is_leader {
        notify.notified().await;
        return Ok(false);
    }
    struct Guard<'a> {
        key: &'a str,
        notify: Arc<Notify>,
    }
    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            if let Ok(mut map) = singleflight_map().lock() {
                map.remove(self.key);
            }
            self.notify.notify_waiters();
        }
    }
    let _guard = Guard { key, notify };
    work().await?;
    Ok(true)
}

/// Acquire the cross-process foundation writer lock, waiting up to `timeout` on
/// transient `WouldBlock` contention while propagating fatal I/O errors immediately.
pub(crate) fn locked_wait(root: &Path, timeout: Duration) -> io::Result<(File, PathBuf)> {
    let deadline = Instant::now() + timeout;
    loop {
        match locked(root) {
            Ok(pair) => return Ok(pair),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(e) => return Err(e),
        }
    }
}
pub(crate) mod library_index;
pub(crate) mod seed_cache;
pub(crate) mod seed_prefill;
pub(crate) mod startup;
#[cfg(test)]
mod tests;
pub(crate) const ROOT: &str = "server-foundation";
pub(crate) fn object_dir(root: &Path) -> PathBuf {
    root.join(ROOT).join("library-cache")
}
fn directory(path: &Path) -> io::Result<File> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => File::open(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?.sync_all()?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    trusted_dir(path)
}
fn trusted_dir(path: &Path) -> io::Result<File> {
    let d = open_directory_nofollow(path)?;
    let m = d.metadata()?;
    if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 {
        return Err(io::Error::other("untrusted foundation directory"));
    }
    Ok(d)
}
fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}
/// Under the legacy writer lock: preflight both pairs before any rename. Each
/// rename preserves all hardlinks / SQLite sidecars, and is independently resumable.
pub(crate) fn prepare_locked(lab: &Path) -> io::Result<PathBuf> {
    let old = trusted_dir(lab)?;
    let root = lab.with_file_name(ROOT);
    let new = directory(&root)?;
    let mut moves = Vec::new();
    for name in ["library-cache", "library-index"] {
        let src = lab.join(name);
        let dst = root.join(name);
        let (a, b) = (exists(&src)?, exists(&dst)?);
        if a && b {
            return Err(io::Error::other("conflicting legacy and global foundation directories; operator intervention required"));
        }
        if a {
            trusted_dir(&src)?;
            moves.push(name)
        } else if b {
            trusted_dir(&dst)?;
        }
    }
    for name in moves {
        use std::os::fd::AsRawFd;
        let name = std::ffi::CString::new(name)?;
        // NOREPLACE even if an operator creates a destination after preflight.
        if unsafe {
            libc::renameat2(
                old.as_raw_fd(),
                name.as_ptr(),
                new.as_raw_fd(),
                name.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        new.sync_all()?;
        old.sync_all()?;
    }
    directory(&root.join("library-cache"))?;
    Ok(root)
}
pub(crate) fn locked(root: &Path) -> io::Result<(File, PathBuf)> {
    open_directory_nofollow(root)?;
    let lab = root.join("bridge-validation");
    match fs::DirBuilder::new().mode(0o700).create(&lab) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let lock = writer_lock(&lab)?;
    Ok((lock, prepare_locked(&lab)?))
}
pub fn copy_sha256(
    data_root: &Path,
    sha256: &str,
    size: Option<u64>,
    dest: &Path,
) -> io::Result<Option<u64>> {
    let (_lock, global) = locked_wait(data_root, Duration::from_secs(15))?;
    seed_prefill::by_sha256(
        &global.join("library-cache"),
        sha256,
        size,
        512 << 20,
        dest,
        &mut Default::default(),
    )
}
pub fn copy_sha1(data_root: &Path, sha1: &str, size: u64, dest: &Path) -> io::Result<Option<u64>> {
    let (_lock, global) = locked_wait(data_root, Duration::from_secs(15))?;
    let cache = global.join("library-cache");
    seed_prefill::by_sha1(
        seed_prefill::index(&cache).as_ref(),
        &cache,
        sha1,
        size,
        dest,
        &mut Default::default(),
    )
}
pub fn store_verified(
    data_root: &Path,
    source: &Path,
    algorithm: &str,
    digest: &str,
) -> io::Result<()> {
    let (_lock, global) = locked_wait(data_root, Duration::from_secs(15))?;
    let cache = trusted_dir(&global.join("library-cache"))?;
    let parent = open_directory_nofollow(source.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let pin = open_relative(
        &parent,
        source.file_name().ok_or(io::ErrorKind::InvalidInput)?,
        libc::O_PATH,
    )?;
    let m = pin.metadata()?;
    if !m.is_file() || !(1..=(512 << 20)).contains(&m.len()) {
        return Err(io::Error::other("invalid foundation input"));
    }
    use std::os::fd::AsRawFd;
    let tmp = tempfile::tempdir_in(&global)?;
    let (created, key, sha1) = seed_cache::import_file(
        File::open(format!("/proc/self/fd/{}", pin.as_raw_fd()))?,
        m.len(),
        &cache,
        &tmp.path().join("verified"),
        Some((algorithm, digest)),
    )?;
    cache.sync_all()?;
    library_index::LibraryIndex::open(&global)?.imported(&cache, &[(key, sha1, !created)])
}
/// Serializes migration and provisioning across backend processes. Do not
/// truncate or unlink a busy lock. Pin and type-check an existing name before
/// opening it for I/O (never follow a redirect or open a special file).
pub(crate) fn writer_lock(lab: &Path) -> io::Result<fs::File> {
    use crate::instance::manager::{open_directory_nofollow, open_relative};
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
    let dir = open_directory_nofollow(lab)?;
    let trusted = |m: &fs::Metadata| m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o022 == 0;
    // Older operator-created labs inherited umask 0002. Remove only the
    // service group's write bit on the pinned lab itself, never traverse or
    // chmod seed/cache files. Reject world-writable or foreign-owned roots.
    let meta = dir.metadata()?;
    if meta.uid() == unsafe { libc::geteuid() }
        && meta.gid() == unsafe { libc::getegid() }
        && meta.mode() & 0o022 == 0o020
    {
        dir.set_permissions(fs::Permissions::from_mode(meta.mode() & 0o7757))?;
    }
    if !trusted(&dir.metadata()?) {
        return Err(io::Error::other("Untrusted seed lock directory"));
    }
    let name = "seed.lock".as_ref();
    let file = match open_relative(&dir, name, libc::O_CREAT | libc::O_EXCL | libc::O_RDWR) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let pinned = open_relative(&dir, name, libc::O_PATH)?;
            let meta = pinned.metadata()?;
            if !meta.is_file() || meta.nlink() != 1 || !trusted(&meta) {
                return Err(io::Error::other("Invalid seed provisioning lock"));
            }
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(format!("/proc/self/fd/{}", pinned.as_raw_fd()))?
        }
        Err(e) => return Err(e),
    };
    file.try_lock().map_err(|e| match e {
        fs::TryLockError::WouldBlock => {
            io::Error::new(io::ErrorKind::WouldBlock, "Seed provisioning is busy")
        }
        fs::TryLockError::Error(e) => e,
    })?;
    Ok(file)
}
