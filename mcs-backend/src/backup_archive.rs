//! World-only ZIP backups with bounded, no-follow filesystem access.
//! Run blocking operations under the caller's instance lifecycle/file mutation
//! guards. No process control is performed here. Archives open directly into the
//! contents of `world/`; `.mcs`, properties, mods and other worlds are untouched.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::{CString, OsStr, OsString},
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupRecord {
    pub name: String,
    pub size_bytes: u64,
    /// Unix milliseconds, decimal encoded.
    pub created_at: String,
}

#[derive(Debug, Clone, Copy)]
pub struct ArchiveLimits {
    pub max_entries: usize,
    pub max_uncompressed_bytes: u64,
    pub max_archive_bytes: u64,
}
impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_entries: 1_000_000,
            max_uncompressed_bytes: 1024 * 1024 * 1024 * 1024,
            max_archive_bytes: 1024 * 1024 * 1024 * 1024,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("invalid backup name")]
    InvalidName,
    #[error("backup or world not found")]
    NotFound,
    #[error("unsafe backup path, link or special file")]
    UnsafePath,
    #[error("invalid world ZIP archive: {0}")]
    InvalidArchive(&'static str),
    #[error("backup archive exceeds configured limits")]
    LimitExceeded,
    #[error("world source changed while packing")]
    SourceChanged,
    #[error("insufficient free disk space including backup safety headroom")]
    InsufficientSpace,
    #[error("backup filesystem error: {0}")]
    Io(#[from] io::Error),
    #[error("backup ZIP error: {0}")]
    Zip(#[from] zip::result::ZipError),
}
pub type Result<T> = std::result::Result<T, BackupError>;

/// Use `instance/.mcs/backup`. All methods are synchronous: use spawn_blocking.
/// List/delete/retention are scoped strictly to ordinary, single-linked ZIP files
/// immediately within this store; symlinks and directories are never candidates.
#[derive(Debug, Clone)]
pub struct BackupArchiveStore {
    root: PathBuf,
    limits: ArchiveLimits,
}
impl BackupArchiveStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            limits: ArchiveLimits::default(),
        }
    }
    pub fn with_limits(mut self, limits: ArchiveLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Packs ONLY contents of instance/world, including empty directories, with
    /// `level.dat` directly at ZIP root. No manifest, prefix or sidecar is added.
    pub fn pack(&self, instance_root: impl AsRef<Path>) -> Result<BackupRecord> {
        let root = open_directory(instance_root.as_ref(), false)?;
        let source = open_at(
            &root,
            OsStr::new("world"),
            libc::O_RDONLY | libc::O_DIRECTORY,
        )?;
        let dev = root.metadata()?.dev();
        if source.metadata()?.dev() != dev {
            return Err(BackupError::UnsafePath);
        }
        let mut level = safe_entry(&source, "level.dat", dev)?;
        validate_level_dat(&mut level)?;
        let (mut count, mut bytes, mut overhead) = (0usize, 0u64, 1024 * 1024u64);
        scan_world(
            &source,
            "",
            dev,
            &mut count,
            &mut bytes,
            &mut overhead,
            self.limits,
        )?;
        let store = open_directory(&self.root, true)?;
        check_store_location(&source, &store)?;
        let _lock = DirectoryLock::new(&store)?;
        ensure_space(
            &store,
            bytes.saturating_add(bytes / 100).saturating_add(overhead),
        )?;
        let mut output = tempfile::Builder::new()
            .prefix(".mcs-pack-")
            .tempfile_in(fd_path(&store))?;
        let token = output
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let now = epoch_millis(SystemTime::now());
        let name = format!(
            "backup_{}_{}.zip",
            local_timestamp(now)?,
            token.trim_start_matches(".mcs-pack-")
        );
        {
            let limited = LimitedWriter {
                file: output.as_file_mut(),
                limit: self.limits.max_archive_bytes,
            };
            let mut writer = ZipWriter::new(limited);
            let (mut entries, mut packed_bytes) = (0usize, 0u64);
            for name in names(&source, self.limits.max_entries)? {
                let name = name.to_str().ok_or(BackupError::UnsafePath)?;
                pack_entry(
                    &source,
                    name,
                    name,
                    dev,
                    &mut writer,
                    &mut entries,
                    &mut packed_bytes,
                    self.limits,
                )?;
            }
            if entries != count || packed_bytes != bytes {
                return Err(BackupError::SourceChanged);
            }
            writer.finish()?;
        }
        output.as_file().sync_all()?;
        let size_bytes = output.as_file().metadata()?.len();
        output
            .persist_noclobber(fd_path(&store).join(&name))
            .map_err(|e| BackupError::Io(e.error))?;
        store.sync_all()?;
        Ok(BackupRecord {
            name,
            size_bytes,
            created_at: now.to_string(),
        })
    }

    /// Newest mtime first, with filename tie-breaks. No untrusted ZIP is inflated
    /// merely for listing. Corrupt regular ZIPs remain visible/deletable.
    pub fn list(&self) -> Result<Vec<BackupRecord>> {
        let store = match open_directory(&self.root, false) {
            Err(BackupError::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            result => result?,
        };
        let _lock = DirectoryLock::new(&store)?;
        self.list_locked(&store)
    }

    pub fn delete(&self, name: &str) -> Result<()> {
        validate_archive_name(name)?;
        let store = open_directory(&self.root, false)?;
        let _lock = DirectoryLock::new(&store)?;
        let _archive = open_archive(&store, name)?;
        unlink(&store, name)?;
        store.sync_all()?;
        Ok(())
    }

    /// Keep the newest archives subject to BOTH limits, but ALWAYS preserve at
    /// least the newest archive, even when it alone exceeds the storage budget.
    /// Zero limits therefore still retain one. Foreign files are never deleted.
    pub fn apply_retention(&self, max_count: usize, max_bytes: u64) -> Result<Vec<String>> {
        self.apply_retention_preserving(max_count, max_bytes, None)
    }

    /// Pin a freshly-created archive across equal-mtime ties. Callers creating a
    /// backup then pruning should pass its returned name as `Some(name)`.
    pub fn apply_retention_preserving(
        &self,
        max_count: usize,
        max_bytes: u64,
        preserve: Option<&str>,
    ) -> Result<Vec<String>> {
        if let Some(name) = preserve {
            validate_archive_name(name)?;
        }
        let store = match open_directory(&self.root, false) {
            Err(BackupError::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            result => result?,
        };
        let _lock = DirectoryLock::new(&store)?;
        let mut entries = self.list_locked(&store)?;
        if let Some(name) = preserve {
            let index = entries
                .iter()
                .position(|entry| entry.name == name)
                .ok_or(BackupError::NotFound)?;
            let pinned = entries.remove(index);
            entries.insert(0, pinned);
        }
        let mut kept = 0usize;
        let mut bytes = 0u64;
        let mut removed = Vec::new();
        let mut full = false;
        for entry in entries {
            if kept == 0
                || (!full
                    && kept < max_count
                    && bytes <= max_bytes
                    && entry.size_bytes <= max_bytes.saturating_sub(bytes))
            {
                kept += 1;
                bytes = bytes.saturating_add(entry.size_bytes);
            } else {
                full = true;
                let _archive = open_archive(&store, &entry.name)?;
                unlink(&store, &entry.name)?;
                removed.push(entry.name);
            }
        }
        store.sync_all()?;
        Ok(removed)
    }

    pub fn restore(&self, name: &str, instance_root: impl AsRef<Path>) -> Result<BackupRecord> {
        validate_archive_name(name)?;
        let store = open_directory(&self.root, false)?;
        let _lock = DirectoryLock::new(&store)?;
        let file = open_archive(&store, name)?;
        let record = file_record(name, &file)?;
        self.restore_file(file, instance_root.as_ref())?;
        Ok(record)
    }

    /// A file-picker path relative to this instance, never relative to process cwd.
    /// Absolute paths, parent traversal and platform `.mcs` paths are rejected.
    pub fn restore_path(
        &self,
        archive_path: impl AsRef<Path>,
        instance_root: impl AsRef<Path>,
    ) -> Result<()> {
        let path = archive_path
            .as_ref()
            .to_str()
            .ok_or(BackupError::UnsafePath)?;
        self.restore_external(path, instance_root)
    }

    /// A file-picker path relative to the instance root. Absolute paths, `..`,
    /// links, hardlinks, special files and intermediate mount crossings fail closed.
    pub fn restore_external(
        &self,
        relative_path: &str,
        instance_root: impl AsRef<Path>,
    ) -> Result<()> {
        valid_name(relative_path)?;
        if relative_path.split('/').next() == Some(".mcs") {
            return Err(BackupError::UnsafePath);
        }
        let root = open_directory(instance_root.as_ref(), false)?;
        let dev = root.metadata()?.dev();
        let mut parent = root.try_clone()?;
        let parts: Vec<_> = relative_path.split('/').collect();
        for part in &parts[..parts.len() - 1] {
            parent = open_at(
                &parent,
                OsStr::new(part),
                libc::O_RDONLY | libc::O_DIRECTORY,
            )?;
            if parent.metadata()?.dev() != dev {
                return Err(BackupError::UnsafePath);
            }
        }
        let file = open_archive(&parent, parts[parts.len() - 1])?;
        let store = open_directory(&self.root, true)?;
        let _lock = DirectoryLock::new(&store)?;
        self.restore_file(file, instance_root.as_ref())
    }

    fn list_locked(&self, store: &File) -> Result<Vec<BackupRecord>> {
        let mut entries = Vec::new();
        for name in names(store, self.limits.max_entries)? {
            let Some(name) = name.to_str() else { continue };
            if validate_archive_name(name).is_err() {
                continue;
            }
            if let Ok(file) = open_archive(store, name) {
                entries.push(file_record(name, &file)?);
            }
        }
        entries.sort_by(|a, b| {
            b.created_at
                .parse::<u128>()
                .unwrap_or(0)
                .cmp(&a.created_at.parse::<u128>().unwrap_or(0))
                .then_with(|| b.name.cmp(&a.name))
        });
        Ok(entries)
    }

    fn restore_file(&self, mut file: File, instance_root: &Path) -> Result<()> {
        preflight_zip(&mut file, self.limits)?;
        let mut zip = ZipArchive::new(file)?;
        let plan = validate_entries(&mut zip, self.limits)?;
        let root = open_directory(instance_root, false)?;
        let exists = match open_at(
            &root,
            OsStr::new("world"),
            libc::O_RDONLY | libc::O_DIRECTORY,
        ) {
            Ok(world) => {
                if world.metadata()?.dev() != root.metadata()?.dev() {
                    return Err(BackupError::UnsafePath);
                }
                true
            }
            Err(BackupError::Io(error)) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        };
        let platform = child_directory(&root, ".mcs", true)?;
        if platform.metadata()?.dev() != root.metadata()?.dev() {
            return Err(BackupError::UnsafePath);
        }
        let expected_bytes = plan.iter().try_fold(0u64, |sum, entry| {
            sum.checked_add(entry.size)
                .ok_or(BackupError::LimitExceeded)
        })?;
        ensure_space(&platform, expected_bytes)?;
        let stage = tempfile::Builder::new()
            .prefix(".mcs-restore-")
            .tempdir_in(fd_path(&platform))?;
        // stage.path() contains our trusted /proc/self/fd alias. Do NOT pass that
        // alias through the untrusted-path no-follow walker; open its basename.
        let stage_fd = open_at(
            &platform,
            stage.path().file_name().unwrap(),
            libc::O_RDONLY | libc::O_DIRECTORY,
        )?;
        let fresh = stage.path().join("new");
        fs::create_dir(&fresh)?;
        extract(&mut zip, &plan, &fresh, self.limits)?;
        let fresh_fd = open_at(
            &stage_fd,
            OsStr::new("new"),
            libc::O_RDONLY | libc::O_DIRECTORY,
        )?;
        let mut level = safe_entry(&fresh_fd, "level.dat", root.metadata()?.dev())?;
        validate_level_dat(&mut level)?;
        sync_directories(&fresh_fd, self.limits.max_entries)?;
        stage_fd.sync_all()?;
        commit_world(&root, &stage_fd, exists, atomic_rename)?;
        if let Err(error) = root.sync_all().and_then(|_| stage_fd.sync_all()) {
            // The exchange succeeded. Retain the previous world for recovery if
            // persistence fails rather than silently destroying that safety net.
            let _ = stage.keep();
            return Err(error.into());
        }
        // After exchange, stage/new is the OLD world; safe recursive cleanup is
        // confined to the private stage and does not follow nested symlinks.
        drop(stage);
        Ok(())
    }
}

fn epoch_millis(time: SystemTime) -> u128 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
fn file_record(name: &str, file: &File) -> Result<BackupRecord> {
    let m = file.metadata()?;
    Ok(BackupRecord {
        name: name.to_owned(),
        size_bytes: m.len(),
        created_at: epoch_millis(m.modified()?).to_string(),
    })
}
pub(crate) fn is_managed_archive_name(name: &str) -> bool {
    validate_archive_name(name).is_ok()
}
fn validate_archive_name(name: &str) -> Result<()> {
    if valid_name(name).is_err()
        || name.contains('/')
        || name.starts_with('.')
        || name.len() > 255
        || !name.to_ascii_lowercase().ends_with(".zip")
    {
        return Err(BackupError::InvalidName);
    }
    Ok(())
}
fn valid_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 4096
        || name.split('/').count() > 64
        || name.contains(['\\', ':', '\0'])
        || name.chars().any(char::is_control)
        || name
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(BackupError::UnsafePath);
    }
    Ok(())
}
fn cstring(name: &OsStr) -> Result<CString> {
    CString::new(name.as_bytes()).map_err(|_| BackupError::UnsafePath)
}
fn fd_path(fd: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}
fn open_at(parent: &File, name: &OsStr, flags: i32) -> Result<File> {
    let name = cstring(name)?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}
fn open_directory(path: &Path, create: bool) -> Result<File> {
    let mut fd = File::open(if path.is_absolute() { "/" } else { "." })?;
    for part in path.components() {
        let part = match part {
            Component::RootDir | Component::CurDir => continue,
            Component::Normal(part) => part,
            _ => return Err(BackupError::UnsafePath),
        };
        match open_at(&fd, part, libc::O_RDONLY | libc::O_DIRECTORY) {
            Ok(next) => fd = next,
            Err(BackupError::Io(error)) if create && error.kind() == io::ErrorKind::NotFound => {
                let name = cstring(part)?;
                if unsafe { libc::mkdirat(fd.as_raw_fd(), name.as_ptr(), 0o700) } < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::AlreadyExists {
                        return Err(error.into());
                    }
                }
                fd = open_at(&fd, part, libc::O_RDONLY | libc::O_DIRECTORY)?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(fd)
}
fn names(fd: &File, max: usize) -> Result<Vec<OsString>> {
    let mut result = Vec::new();
    for entry in fs::read_dir(fd_path(fd))? {
        if result.len() >= max {
            return Err(BackupError::LimitExceeded);
        }
        result.push(entry?.file_name());
    }
    result.sort();
    Ok(result)
}
struct DirectoryLock(File);
impl DirectoryLock {
    fn new(fd: &File) -> Result<Self> {
        let fd = fd.try_clone()?;
        loop {
            if unsafe { libc::flock(fd.as_raw_fd(), libc::LOCK_EX) } == 0 {
                return Ok(Self(fd));
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error.into());
            }
        }
    }
}
impl Drop for DirectoryLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
fn open_archive(parent: &File, name: &str) -> Result<File> {
    validate_archive_name(name)?;
    let file = match open_at(parent, OsStr::new(name), libc::O_RDONLY) {
        Err(BackupError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            return Err(BackupError::NotFound)
        }
        result => result?,
    };
    let m = file.metadata()?;
    if !m.is_file() || m.nlink() != 1 || m.dev() != parent.metadata()?.dev() {
        return Err(BackupError::UnsafePath);
    }
    Ok(file)
}
fn unlink(parent: &File, name: &str) -> Result<()> {
    let name = cstring(OsStr::new(name))?;
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
fn atomic_rename(from: &File, from_name: &str, to: &File, to_name: &str, flags: u32) -> Result<()> {
    let from_name = cstring(OsStr::new(from_name))?;
    let to_name = cstring(OsStr::new(to_name))?;
    if unsafe {
        libc::renameat2(
            from.as_raw_fd(),
            from_name.as_ptr(),
            to.as_raw_fd(),
            to_name.as_ptr(),
            flags,
        )
    } < 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
fn check_store_location(world: &File, store: &File) -> Result<()> {
    let world = fs::read_link(fd_path(world))?;
    let store = fs::read_link(fd_path(store))?;
    if store.starts_with(world) {
        return Err(BackupError::UnsafePath);
    }
    Ok(())
}
fn safe_entry(parent: &File, name: &str, dev: u64) -> Result<File> {
    valid_name(name)?;
    let fd = open_at(parent, OsStr::new(name), libc::O_RDONLY)?;
    let m = fd.metadata()?;
    if m.dev() != dev || (!m.is_file() && !m.is_dir()) || (m.is_file() && m.nlink() != 1) {
        return Err(BackupError::UnsafePath);
    }
    Ok(fd)
}
struct LimitedWriter<'a> {
    file: &'a mut File,
    limit: u64,
}
impl Write for LimitedWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self
            .file
            .stream_position()?
            .saturating_add(data.len() as u64)
            > self.limit
        {
            return Err(io::Error::other("archive size limit exceeded"));
        }
        self.file.write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
impl Seek for LimitedWriter<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}
fn options(directory: bool) -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(if directory { 0o700 } else { 0o600 })
}
#[allow(clippy::too_many_arguments)]
fn pack_entry(
    parent: &File,
    name: &str,
    path: &str,
    dev: u64,
    writer: &mut ZipWriter<LimitedWriter<'_>>,
    entries: &mut usize,
    bytes: &mut u64,
    limits: ArchiveLimits,
) -> Result<()> {
    valid_name(path)?;
    *entries += 1;
    if *entries > limits.max_entries {
        return Err(BackupError::LimitExceeded);
    }
    let mut fd = safe_entry(parent, name, dev)?;
    let before = fd.metadata()?;
    if before.is_dir() {
        writer.add_directory(format!("{path}/"), options(true))?;
        for child in names(&fd, limits.max_entries)? {
            let child = child.to_str().ok_or(BackupError::UnsafePath)?;
            pack_entry(
                &fd,
                child,
                &format!("{path}/{child}"),
                dev,
                writer,
                entries,
                bytes,
                limits,
            )?;
        }
    } else {
        if before.len() > limits.max_uncompressed_bytes.saturating_sub(*bytes) {
            return Err(BackupError::LimitExceeded);
        }
        writer.start_file(path, options(false))?;
        let count = io::copy(&mut (&mut fd).take(before.len().saturating_add(1)), writer)?;
        let after = fd.metadata()?;
        if count != before.len()
            || (
                before.len(),
                before.mtime(),
                before.mtime_nsec(),
                before.ctime(),
                before.ctime_nsec(),
            ) != (
                after.len(),
                after.mtime(),
                after.mtime_nsec(),
                after.ctime(),
                after.ctime_nsec(),
            )
        {
            return Err(BackupError::SourceChanged);
        }
        *bytes += count;
    }
    Ok(())
}
struct PlannedEntry {
    index: usize,
    name: String,
    directory: bool,
    size: u64,
}
fn validate_entries(
    zip: &mut ZipArchive<File>,
    limits: ArchiveLimits,
) -> Result<Vec<PlannedEntry>> {
    if zip.len() == 0 || zip.len() > limits.max_entries {
        return Err(BackupError::LimitExceeded);
    }
    let mut entries = BTreeMap::<String, PlannedEntry>::new();
    let mut total = 0u64;
    for index in 0..zip.len() {
        let entry = zip.by_index(index)?;
        let raw = std::str::from_utf8(entry.name_raw()).map_err(|_| BackupError::UnsafePath)?;
        let directory = entry.is_dir();
        let name = if directory {
            raw.strip_suffix('/').ok_or(BackupError::UnsafePath)?
        } else {
            raw
        };
        valid_name(name)?;
        if entry.encrypted() {
            return Err(BackupError::InvalidArchive("encrypted entry"));
        }
        if let Some(mode) = entry.unix_mode() {
            let kind = mode & libc::S_IFMT;
            if kind != 0
                && kind
                    != if directory {
                        libc::S_IFDIR
                    } else {
                        libc::S_IFREG
                    }
            {
                return Err(BackupError::UnsafePath);
            }
        }
        if directory {
            if entry.size() != 0 {
                return Err(BackupError::InvalidArchive("nonempty directory"));
            }
        } else {
            total = total
                .checked_add(entry.size())
                .ok_or(BackupError::LimitExceeded)?;
            if total > limits.max_uncompressed_bytes {
                return Err(BackupError::LimitExceeded);
            }
        }
        let planned = PlannedEntry {
            index,
            name: name.to_owned(),
            directory,
            size: entry.size(),
        };
        if entries.insert(name.to_owned(), planned).is_some() {
            return Err(BackupError::InvalidArchive("duplicate entry"));
        }
    }
    for name in entries.keys() {
        let mut parent = name.as_str();
        while let Some((next, _)) = parent.rsplit_once('/') {
            if entries.get(next).is_some_and(|e| !e.directory) {
                return Err(BackupError::InvalidArchive("file/directory collision"));
            }
            parent = next;
        }
    }
    let root_level = entries
        .get("level.dat")
        .is_some_and(|e| !e.directory && e.size > 0);
    let wrapped_level = entries
        .get("world/level.dat")
        .is_some_and(|e| !e.directory && e.size > 0);
    if root_level == wrapped_level {
        return Err(BackupError::InvalidArchive(
            "expected root level.dat or exclusive world/level.dat",
        ));
    }
    let mut plan = Vec::new();
    for (_, mut entry) in entries {
        if wrapped_level {
            entry.name = if entry.name == "world" && entry.directory {
                String::new() // still extract/read its zero-length payload to check CRC
            } else {
                entry
                    .name
                    .strip_prefix("world/")
                    .ok_or(BackupError::InvalidArchive("mixed ZIP roots"))?
                    .to_owned()
            };
        }
        plan.push(entry);
    }
    Ok(plan)
}
fn extract(
    zip: &mut ZipArchive<File>,
    plan: &[PlannedEntry],
    destination: &Path,
    limits: ArchiveLimits,
) -> Result<()> {
    let mut total = 0u64;
    for entry in plan {
        let path = destination.join(&entry.name);
        if entry.directory {
            fs::create_dir_all(path)?;
            // Also force a read of directory payload: validates its CRC/deflate.
            let mut input = zip.by_index(entry.index)?;
            let mut tail = [0u8; 1];
            if input.read(&mut tail)? != 0 {
                return Err(BackupError::InvalidArchive("nonempty directory"));
            }
            continue;
        }
        fs::create_dir_all(path.parent().unwrap())?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let mut input = zip.by_index(entry.index)?;
        let count = io::copy(
            &mut (&mut input).take(entry.size.saturating_add(1)),
            &mut file,
        )?;
        if count != entry.size {
            return Err(BackupError::InvalidArchive("entry size mismatch"));
        }
        let mut tail = [0u8; 1];
        if input.read(&mut tail)? != 0 {
            return Err(BackupError::InvalidArchive("entry size mismatch"));
        }
        total = total.checked_add(count).ok_or(BackupError::LimitExceeded)?;
        if total > limits.max_uncompressed_bytes {
            return Err(BackupError::LimitExceeded);
        }
        file.sync_all()?;
    }
    Ok(())
}
/// Exchange is atomic: an existing world is never absent, including if the
/// process dies at the commit point. Kernels/filesystems without renameat2 fail
/// closed before modifying the live world; there is no unsafe two-rename fallback.
fn commit_world(
    root: &File,
    stage: &File,
    exists: bool,
    mut move_entry: impl FnMut(&File, &str, &File, &str, u32) -> Result<()>,
) -> Result<()> {
    if exists {
        move_entry(root, "world", stage, "new", libc::RENAME_EXCHANGE)
    } else {
        move_entry(stage, "new", root, "world", libc::RENAME_NOREPLACE)
    }
}

/// Bound central-directory allocations before ZipArchive::new, and reject raw
/// duplicate names (zip 2.x otherwise silently deduplicates them in an IndexMap).
/// ZIP64 is supported; split-volume, prefixed/SFX and trailing-garbage ZIPs are not.
fn preflight_zip(file: &mut File, limits: ArchiveLimits) -> Result<()> {
    let size = file.metadata()?.len();
    if size > limits.max_archive_bytes {
        return Err(BackupError::LimitExceeded);
    }
    if size < 22 {
        return Err(BackupError::InvalidArchive("missing ZIP end record"));
    }
    let tail_len = size.min(65535 + 22) as usize;
    file.seek(SeekFrom::End(-(tail_len as i64)))?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)?;
    let pos = (0..=tail_len - 22)
        .rev()
        .find(|&p| {
            tail[p..p + 4] == *b"PK\x05\x06" && p + 22 + le16(&tail[p + 20..]) as usize == tail_len
        })
        .ok_or(BackupError::InvalidArchive("missing ZIP end record"))?;
    let end = &tail[pos..];
    if le16(&end[4..]) != 0 || le16(&end[6..]) != 0 {
        return Err(BackupError::InvalidArchive("split ZIP"));
    }
    let end_offset = size - tail_len as u64 + pos as u64;
    let mut count = le16(&end[10..]) as u64;
    let mut directory_size = le32(&end[12..]) as u64;
    let mut directory_start = le32(&end[16..]) as u64;
    let mut directory_end = end_offset;
    if count == u16::MAX as u64
        || directory_size == u32::MAX as u64
        || directory_start == u32::MAX as u64
    {
        if end_offset < 20 {
            return Err(BackupError::InvalidArchive("missing ZIP64 locator"));
        }
        file.seek(SeekFrom::Start(end_offset - 20))?;
        let mut locator = [0u8; 20];
        file.read_exact(&mut locator)?;
        if locator[..4] != *b"PK\x06\x07" || le32(&locator[4..]) != 0 || le32(&locator[16..]) != 1 {
            return Err(BackupError::InvalidArchive("ZIP64 locator"));
        }
        directory_end = le64(&locator[8..]);
        if directory_end > end_offset.saturating_sub(76) {
            return Err(BackupError::InvalidArchive("ZIP64 offset"));
        }
        file.seek(SeekFrom::Start(directory_end))?;
        let mut end64 = [0u8; 56];
        file.read_exact(&mut end64)?;
        if end64[..4] != *b"PK\x06\x06"
            || le64(&end64[4..]) < 44
            || le32(&end64[16..]) != 0
            || le32(&end64[20..]) != 0
            || le64(&end64[24..]) != le64(&end64[32..])
        {
            return Err(BackupError::InvalidArchive("ZIP64 end record"));
        }
        if directory_end
            .checked_add(12)
            .and_then(|n| n.checked_add(le64(&end64[4..])))
            != Some(end_offset - 20)
        {
            return Err(BackupError::InvalidArchive("ZIP64 end size"));
        }
        count = le64(&end64[32..]);
        directory_size = le64(&end64[40..]);
        directory_start = le64(&end64[48..]);
    } else if le16(&end[8..]) as u64 != count {
        return Err(BackupError::InvalidArchive("split ZIP"));
    }
    if count == 0 || count > limits.max_entries as u64 {
        return Err(BackupError::LimitExceeded);
    }
    if directory_start.checked_add(directory_size) != Some(directory_end) || directory_end > size {
        return Err(BackupError::InvalidArchive("ZIP directory bounds"));
    }
    file.seek(SeekFrom::Start(directory_start))?;
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..count {
        if file.stream_position()?.saturating_add(46) > directory_end {
            return Err(BackupError::InvalidArchive("ZIP directory truncated"));
        }
        let mut header = [0u8; 46];
        file.read_exact(&mut header)?;
        if header[..4] != *b"PK\x01\x02" {
            return Err(BackupError::InvalidArchive("ZIP directory signature"));
        }
        let length = le16(&header[28..]) as usize;
        let extra = le16(&header[30..]) as u64 + le16(&header[32..]) as u64;
        if length > 4097 {
            return Err(BackupError::UnsafePath);
        }
        if file
            .stream_position()?
            .saturating_add(length as u64)
            .saturating_add(extra)
            > directory_end
        {
            return Err(BackupError::InvalidArchive("ZIP directory bounds"));
        }
        let mut name = vec![0u8; length];
        file.read_exact(&mut name)?;
        if !seen.insert(name) {
            return Err(BackupError::InvalidArchive("duplicate ZIP entry"));
        }
        file.seek(SeekFrom::Current(extra as i64))?;
    }
    if file.stream_position()? != directory_end {
        return Err(BackupError::InvalidArchive("ZIP entry count mismatch"));
    }
    file.rewind()?;
    Ok(())
}
fn le16(bytes: &[u8]) -> u16 {
    u16::from_le_bytes(bytes[..2].try_into().unwrap())
}
fn le32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().unwrap())
}
fn le64(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes[..8].try_into().unwrap())
}

fn child_directory(parent: &File, name: &str, create: bool) -> Result<File> {
    if create {
        let text = cstring(OsStr::new(name))?;
        if unsafe { libc::mkdirat(parent.as_raw_fd(), text.as_ptr(), 0o700) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::AlreadyExists {
                return Err(error.into());
            }
        }
    }
    open_at(parent, OsStr::new(name), libc::O_RDONLY | libc::O_DIRECTORY)
}
const DISK_HEADROOM_BYTES: u64 = 64 * 1024 * 1024;
fn ensure_space(fd: &File, expected_bytes: u64) -> Result<()> {
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::fstatvfs(fd.as_raw_fd(), stat.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let stat = unsafe { stat.assume_init() };
    let available = stat.f_bavail as u128 * stat.f_frsize as u128;
    check_space_budget(available, expected_bytes)
}
fn check_space_budget(available: u128, expected_bytes: u64) -> Result<()> {
    if available < expected_bytes as u128 + DISK_HEADROOM_BYTES as u128 {
        return Err(BackupError::InsufficientSpace);
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
fn scan_world(
    parent: &File,
    prefix: &str,
    dev: u64,
    count: &mut usize,
    bytes: &mut u64,
    overhead: &mut u64,
    limits: ArchiveLimits,
) -> Result<()> {
    for name in names(parent, limits.max_entries)? {
        let name = name.to_str().ok_or(BackupError::UnsafePath)?;
        let path = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        valid_name(&path)?;
        *count += 1;
        if *count > limits.max_entries {
            return Err(BackupError::LimitExceeded);
        }
        let entry = safe_entry(parent, name, dev)?;
        *overhead = overhead
            .checked_add(path.len() as u64 * 2 + 256)
            .ok_or(BackupError::LimitExceeded)?;
        let meta = entry.metadata()?;
        if meta.is_dir() {
            scan_world(&entry, &path, dev, count, bytes, overhead, limits)?;
        } else {
            *bytes = bytes
                .checked_add(meta.len())
                .ok_or(BackupError::LimitExceeded)?;
            if *bytes > limits.max_uncompressed_bytes {
                return Err(BackupError::LimitExceeded);
            }
        }
    }
    Ok(())
}
fn sync_directories(fd: &File, max_entries: usize) -> Result<()> {
    for name in names(fd, max_entries)? {
        let child = safe_entry(
            fd,
            name.to_str().ok_or(BackupError::UnsafePath)?,
            fd.metadata()?.dev(),
        )?;
        if child.metadata()?.is_dir() {
            sync_directories(&child, max_entries)?;
        }
    }
    fd.sync_all()?;
    Ok(())
}
// Use the server's configured timezone (TZ in Compose). Keep the offset in the
// filename so local times are unambiguous even when daylight saving time ends.
fn local_timestamp(milliseconds: u128) -> io::Result<String> {
    let seconds = libc::time_t::try_from(milliseconds / 1000)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "timestamp out of range"))?;
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: localtime_r writes a complete tm to the provided buffer on success.
    let tm = unsafe {
        if libc::localtime_r(&seconds, local.as_mut_ptr()).is_null() {
            return Err(io::Error::last_os_error());
        }
        local.assume_init()
    };
    let offset = tm.tm_gmtoff.unsigned_abs() / 60;
    Ok(format!("{:04}-{:02}-{:02}T{:02}-{:02}-{:02}.{:03}{}{:02}{:02}",
        i64::from(tm.tm_year) + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min,
        tm.tm_sec, milliseconds % 1000, if tm.tm_gmtoff < 0 { '-' } else { '+' },
        offset / 60, offset % 60))
}

/// Fully consume the gzip/zlib stream (including its checksum), then validate
/// bounded big-endian Java NBT. We deliberately do not require a particular
/// DataVersion so both old and modern/modded Java worlds remain portable.
fn validate_level_dat(file: &mut File) -> Result<()> {
    const INPUT_LIMIT: u64 = 16 * 1024 * 1024;
    const OUTPUT_LIMIT: u64 = 64 * 1024 * 1024;
    if !file.metadata()?.is_file() || file.metadata()?.len() > INPUT_LIMIT {
        return Err(BackupError::InvalidArchive("level.dat size/type"));
    }
    let mut bytes = Vec::new();
    (&mut *file).take(INPUT_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > INPUT_LIMIT {
        return Err(BackupError::LimitExceeded);
    }
    let mut decoded = Vec::new();
    if bytes.starts_with(&[0x1f, 0x8b]) {
        flate2::read::GzDecoder::new(bytes.as_slice())
            .take(OUTPUT_LIMIT + 1)
            .read_to_end(&mut decoded)
            .map_err(|_| BackupError::InvalidArchive("corrupt level.dat gzip"))?;
    } else if bytes.first() == Some(&0x78) {
        flate2::read::ZlibDecoder::new(bytes.as_slice())
            .take(OUTPUT_LIMIT + 1)
            .read_to_end(&mut decoded)
            .map_err(|_| BackupError::InvalidArchive("corrupt level.dat zlib"))?;
    } else {
        decoded = bytes;
    }
    if decoded.len() as u64 > OUTPUT_LIMIT {
        return Err(BackupError::LimitExceeded);
    }
    let mut nbt = Nbt {
        bytes: &decoded,
        cursor: 0,
        nodes: 0,
        has_data: false,
    };
    if nbt.byte()? != 10 {
        return Err(BackupError::InvalidArchive(
            "level.dat root must be a compound",
        ));
    }
    nbt.string()?;
    nbt.payload(10, 0)?;
    if nbt.cursor != decoded.len() || !nbt.has_data {
        return Err(BackupError::InvalidArchive("level.dat needs Data compound"));
    }
    Ok(())
}
struct Nbt<'a> {
    bytes: &'a [u8],
    cursor: usize,
    nodes: usize,
    has_data: bool,
}
impl<'a> Nbt<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self
            .cursor
            .checked_add(count)
            .ok_or(BackupError::InvalidArchive("NBT length"))?;
        let bytes = self
            .bytes
            .get(self.cursor..end)
            .ok_or(BackupError::InvalidArchive("truncated level.dat NBT"))?;
        self.cursor = end;
        Ok(bytes)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn string(&mut self) -> Result<&'a [u8]> {
        let length = u16::from_be_bytes(self.take(2)?.try_into().unwrap()) as usize;
        self.take(length)
    }
    fn length(&mut self) -> Result<usize> {
        let count = i32::from_be_bytes(self.take(4)?.try_into().unwrap());
        if count < 0 {
            return Err(BackupError::InvalidArchive("negative NBT length"));
        }
        Ok(count as usize)
    }
    fn payload(&mut self, tag: u8, depth: usize) -> Result<()> {
        self.nodes += 1;
        if depth > 64 || self.nodes > 1_000_000 {
            return Err(BackupError::LimitExceeded);
        }
        match tag {
            1 => {
                self.take(1)?;
            }
            2 => {
                self.take(2)?;
            }
            3 | 5 => {
                self.take(4)?;
            }
            4 | 6 => {
                self.take(8)?;
            }
            7 | 11 | 12 => {
                let count = self.length()?;
                let width = match tag {
                    11 => 4usize,
                    12 => 8,
                    _ => 1,
                };
                self.take(count.checked_mul(width).ok_or(BackupError::LimitExceeded)?)?;
            }
            8 => {
                self.string()?;
            }
            9 => {
                let kind = self.byte()?;
                let count = self.length()?;
                if count > 1_000_000 || kind > 12 || (kind == 0 && count != 0) {
                    return Err(BackupError::InvalidArchive("NBT list"));
                }
                for _ in 0..count {
                    self.payload(kind, depth + 1)?;
                }
            }
            10 => loop {
                let kind = self.byte()?;
                if kind == 0 {
                    break;
                }
                let name = self.string()?;
                if depth == 0 && name == b"Data" && kind == 10 {
                    self.has_data = true;
                }
                self.payload(kind, depth + 1)?;
            },
            _ => return Err(BackupError::InvalidArchive("unknown NBT tag")),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    const NBT: &[u8] = b"\x0a\x00\x00\x0a\x00\x04Data\x00\x00";
    struct Fixture {
        temp: tempfile::TempDir,
        store: BackupArchiveStore,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            fs::create_dir_all(temp.path().join("world/region")).unwrap();
            fs::create_dir_all(temp.path().join("world/empty")).unwrap();
            fs::create_dir_all(temp.path().join(".mcs/backup")).unwrap();
            fs::create_dir_all(temp.path().join("mods")).unwrap();
            fs::create_dir_all(temp.path().join("world_nether")).unwrap();
            fs::write(temp.path().join("world/level.dat"), gzip(NBT)).unwrap();
            fs::write(
                temp.path().join("world/region/r.0.0.mca"),
                b"original region",
            )
            .unwrap();
            fs::write(
                temp.path().join("server.properties"),
                b"level-name=world\nsecret=unchanged",
            )
            .unwrap();
            fs::write(temp.path().join("mods/mod.jar"), b"mod untouched").unwrap();
            fs::write(
                temp.path().join("world_nether/keep"),
                b"other world untouched",
            )
            .unwrap();
            fs::write(temp.path().join(".mcs/keep"), b"platform untouched").unwrap();
            let store = BackupArchiveStore::new(temp.path().join(".mcs/backup"));
            Self { temp, store }
        }
        fn root(&self) -> &Path {
            self.temp.path()
        }
        fn archive(&self, name: &str, entries: &[(&str, &[u8])]) -> PathBuf {
            let path = self.root().join(".mcs/backup").join(name);
            write_zip(&path, entries);
            path
        }
        fn assert_original(&self) {
            assert_eq!(
                fs::read(self.root().join("world/region/r.0.0.mca")).unwrap(),
                b"original region"
            );
            self.assert_other();
            self.assert_no_stage();
        }
        fn assert_other(&self) {
            assert_eq!(
                fs::read(self.root().join("server.properties")).unwrap(),
                b"level-name=world\nsecret=unchanged"
            );
            assert_eq!(
                fs::read(self.root().join("mods/mod.jar")).unwrap(),
                b"mod untouched"
            );
            assert_eq!(
                fs::read(self.root().join("world_nether/keep")).unwrap(),
                b"other world untouched"
            );
            assert_eq!(
                fs::read(self.root().join(".mcs/keep")).unwrap(),
                b"platform untouched"
            );
        }
        fn assert_no_stage(&self) {
            assert!(!fs::read_dir(self.root().join(".mcs")).unwrap().any(|e| e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".mcs-restore-")));
        }
    }
    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(bytes).unwrap();
        gz.finish().unwrap()
    }
    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut zip = ZipWriter::new(File::create(path).unwrap());
        for (name, bytes) in entries {
            let opts =
                options(name.ends_with('/')).compression_method(zip::CompressionMethod::Stored);
            if name.ends_with('/') {
                zip.add_directory(*name, opts).unwrap();
            } else {
                zip.start_file(*name, opts).unwrap();
                zip.write_all(bytes).unwrap();
            }
        }
        zip.finish().unwrap();
    }
    fn set_time(path: &Path, millis: u64) {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + std::time::Duration::from_millis(millis))
            .unwrap();
    }

    #[test]
    fn pack_is_world_contents_only_with_no_manifest_or_wrapper_and_restores_exactly() {
        let f = Fixture::new();
        let record = f.store.pack(f.root()).unwrap();
        assert!(record.name.starts_with("backup_20"));
        let stamp = local_timestamp(record.created_at.parse().unwrap()).unwrap();
        assert!(record.name.starts_with(&format!("backup_{stamp}_")));
        assert!(record.created_at.parse::<u128>().unwrap() > 0);
        let mut zip =
            ZipArchive::new(File::open(f.root().join(".mcs/backup").join(&record.name)).unwrap())
                .unwrap();
        let names: Vec<_> = zip.file_names().map(str::to_owned).collect();
        assert!(names.contains(&"level.dat".to_owned()));
        assert!(names.contains(&"region/r.0.0.mca".to_owned()));
        assert!(names.contains(&"empty/".to_owned()));
        assert!(names.iter().all(|n| !n.starts_with("world/")
            && !n.contains(".mcs")
            && !n.contains("server.properties")));
        let mut bytes = Vec::new();
        zip.by_name("level.dat")
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes, gzip(NBT));
        fs::write(f.root().join("world/region/r.0.0.mca"), b"changed").unwrap();
        fs::write(f.root().join("world/stale"), b"must disappear").unwrap();
        f.store.restore(&record.name, f.root()).unwrap();
        assert!(!f.root().join("world/stale").exists());
        f.assert_original();
        assert!(f.root().join(".mcs/backup").join(record.name).is_file());
    }

    #[test]
    fn accepts_external_zip_root_and_exact_world_wrapper_without_marker() {
        for wrapped in [false, true] {
            let f = Fixture::new();
            let prefix = if wrapped { "world/" } else { "" };
            let level = format!("{prefix}level.dat");
            let chunk = format!("{prefix}region/r.1.1.mca");
            let data = gzip(NBT);
            f.archive(
                "external.zip",
                &[(&level, &data), (&chunk, b"external region")],
            );
            fs::copy(
                f.root().join(".mcs/backup/external.zip"),
                f.root().join("upload.zip"),
            )
            .unwrap();
            f.store.restore_path("upload.zip", f.root()).unwrap();
            assert_eq!(
                fs::read(f.root().join("world/region/r.1.1.mca")).unwrap(),
                b"external region"
            );
            assert!(!f.root().join("world/region/r.0.0.mca").exists());
            assert!(!f.root().join("world/world").exists());
            f.assert_other();
            f.assert_no_stage();
        }
    }

    #[test]
    fn restores_world_when_missing_and_keeps_platform_backup() {
        let f = Fixture::new();
        let record = f.store.pack(f.root()).unwrap();
        fs::remove_dir_all(f.root().join("world")).unwrap();
        f.store.restore(&record.name, f.root()).unwrap();
        f.assert_original();
    }

    #[test]
    fn rejects_missing_ambiguous_or_mixed_root_without_changing_world() {
        let data = gzip(NBT);
        let cases: Vec<Vec<(&str, &[u8])>> = vec![
            vec![("other/level.dat", &data)],
            vec![("world/level.dat", &data), ("server.properties", b"wrong")],
            vec![("level.dat", &data), ("world/level.dat", &data)],
            vec![("level.dat/", b"")],
            vec![("level.dat", b"")],
            vec![("a", b"no level")],
        ];
        for entries in cases {
            let f = Fixture::new();
            f.archive("bad.zip", &entries);
            assert!(f.store.restore("bad.zip", f.root()).is_err(), "{entries:?}");
            f.assert_original();
        }
    }

    #[test]
    fn rejects_traversal_windows_absolute_empty_components_and_control_names() {
        for name in [
            "../escaped",
            "/escaped",
            "a/../../escaped",
            "a\\escaped",
            "C:/escaped",
            "a//escaped",
            "a/./escaped",
            "a/../escaped",
            "a/\nescaped",
        ] {
            let f = Fixture::new();
            let level = gzip(NBT);
            f.archive("bad.zip", &[("level.dat", &level), (name, b"malicious")]);
            assert!(
                f.store.restore("bad.zip", f.root()).is_err(),
                "accepted {name:?}"
            );
            f.assert_original();
        }
    }

    #[test]
    fn rejects_symlink_archive_entries_and_file_directory_collisions() {
        let f = Fixture::new();
        let level = gzip(NBT);
        let mut zip = ZipWriter::new(File::create(f.root().join(".mcs/backup/link.zip")).unwrap());
        zip.start_file("level.dat", options(false)).unwrap();
        zip.write_all(&level).unwrap();
        zip.add_symlink("link", "../../outside", options(false))
            .unwrap();
        zip.finish().unwrap();
        assert!(f.store.restore("link.zip", f.root()).is_err());
        for entries in [
            vec![
                ("level.dat", level.as_slice()),
                ("a", b"file".as_slice()),
                ("a/b", b"child".as_slice()),
            ],
            vec![
                ("level.dat", level.as_slice()),
                ("a", b"file".as_slice()),
                ("a/", b"".as_slice()),
            ],
        ] {
            f.archive("collision.zip", &entries);
            assert!(f.store.restore("collision.zip", f.root()).is_err());
        }
        f.assert_original();
    }

    #[test]
    fn rejects_raw_duplicate_names_even_though_zip_library_deduplicates() {
        let f = Fixture::new();
        let level = gzip(NBT);
        let path = f.archive(
            "duplicates.zip",
            &[("level.dat", &level), ("aaaa", b"one"), ("bbbb", b"two")],
        );
        let mut bytes = fs::read(&path).unwrap();
        for index in 0..bytes.len() - 4 {
            if &bytes[index..index + 4] == b"bbbb" {
                bytes[index..index + 4].copy_from_slice(b"aaaa");
            }
        }
        fs::write(&path, bytes).unwrap();
        assert!(f.store.restore("duplicates.zip", f.root()).is_err());
        f.assert_original();
    }

    #[test]
    fn rejects_corrupt_crc_truncated_zip_and_invalid_level_nbt_before_commit() {
        let f = Fixture::new();
        let level = gzip(NBT);
        let path = f.archive(
            "crc.zip",
            &[("level.dat", &level), ("region/data", b"region payload")],
        );
        let mut zip = ZipArchive::new(File::open(&path).unwrap()).unwrap();
        let offset = zip.by_name("region/data").unwrap().data_start() as usize;
        let mut bytes = fs::read(&path).unwrap();
        bytes[offset] ^= 0x40;
        fs::write(&path, bytes).unwrap();
        assert!(f.store.restore("crc.zip", f.root()).is_err());
        f.assert_original();
        f.archive("nbt.zip", &[("level.dat", b"not NBT")]);
        assert!(f.store.restore("nbt.zip", f.root()).is_err());
        f.assert_original();
        let mut bad_gz = gzip(NBT);
        let last = bad_gz.len() - 1;
        bad_gz[last] ^= 0x10;
        f.archive("gzip.zip", &[("level.dat", &bad_gz)]);
        assert!(f.store.restore("gzip.zip", f.root()).is_err());
        f.assert_original();
        fs::write(f.root().join(".mcs/backup/truncated.zip"), b"PK\x03\x04").unwrap();
        assert!(f.store.restore("truncated.zip", f.root()).is_err());
        f.assert_original();
    }

    #[test]
    fn size_entry_compressed_and_disk_headroom_limits_fail_closed() {
        let f = Fixture::new();
        let level = gzip(NBT);
        f.archive(
            "large.zip",
            &[("level.dat", &level), ("region/data", &[0; 4096])],
        );
        for limits in [
            ArchiveLimits {
                max_uncompressed_bytes: 100,
                ..ArchiveLimits::default()
            },
            ArchiveLimits {
                max_entries: 1,
                ..ArchiveLimits::default()
            },
            ArchiveLimits {
                max_archive_bytes: 20,
                ..ArchiveLimits::default()
            },
        ] {
            assert!(f
                .store
                .clone()
                .with_limits(limits)
                .restore("large.zip", f.root())
                .is_err());
            f.assert_original();
        }
        assert!(matches!(
            check_space_budget(DISK_HEADROOM_BYTES as u128 + 10, 11),
            Err(BackupError::InsufficientSpace)
        ));
        assert!(check_space_budget(DISK_HEADROOM_BYTES as u128 + 10, 10).is_ok());
        assert!(check_space_budget(u128::MAX, u64::MAX).is_ok());
        assert!(f
            .store
            .clone()
            .with_limits(ArchiveLimits {
                max_archive_bytes: 30,
                ..ArchiveLimits::default()
            })
            .pack(f.root())
            .is_err());
        assert!(!fs::read_dir(f.root().join(".mcs/backup"))
            .unwrap()
            .any(|e| e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".mcs-pack-")));
    }

    #[test]
    fn pack_rejects_world_symlink_hardlink_fifo_and_bad_level_dat() {
        let f = Fixture::new();
        symlink(
            f.root().join("server.properties"),
            f.root().join("world/link"),
        )
        .unwrap();
        assert!(f.store.pack(f.root()).is_err());
        fs::remove_file(f.root().join("world/link")).unwrap();
        fs::hard_link(
            f.root().join("server.properties"),
            f.root().join("world/hardlink"),
        )
        .unwrap();
        assert!(f.store.pack(f.root()).is_err());
        fs::remove_file(f.root().join("world/hardlink")).unwrap();
        let fifo = cstring(f.root().join("world/fifo").as_os_str()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(f.store.pack(f.root()).is_err());
        fs::remove_file(f.root().join("world/fifo")).unwrap();
        fs::write(f.root().join("world/level.dat"), b"invalid").unwrap();
        assert!(f.store.pack(f.root()).is_err());
        assert!(f.store.list().unwrap().is_empty());
    }

    #[test]
    fn external_picker_and_backup_names_reject_escape_and_platform_paths() {
        let f = Fixture::new();
        for path in [
            "../outside.zip",
            "/tmp/outside.zip",
            ".mcs/backup/a.zip",
            "./x.zip",
            "a/../x.zip",
            "a\\x.zip",
            "",
        ] {
            assert!(f.store.restore_external(path, f.root()).is_err(), "{path}");
            assert!(f.store.restore_path(path, f.root()).is_err(), "{path}");
        }
        for name in [
            "../x.zip",
            "/x.zip",
            "a/x.zip",
            ".hidden.zip",
            "x.tar.gz",
            "",
        ] {
            assert!(f.store.delete(name).is_err());
            assert!(f.store.restore(name, f.root()).is_err());
        }
        let outside = tempfile::tempdir().unwrap();
        write_zip(&outside.path().join("evil.zip"), &[("level.dat", NBT)]);
        symlink(outside.path(), f.root().join("linked")).unwrap();
        assert!(f
            .store
            .restore_external("linked/evil.zip", f.root())
            .is_err());
        symlink(outside.path().join("evil.zip"), f.root().join("linked.zip")).unwrap();
        assert!(f.store.restore_external("linked.zip", f.root()).is_err());
        f.assert_original();
    }

    #[test]
    fn list_delete_and_retention_never_follow_links_or_touch_nonzip_files() {
        let f = Fixture::new();
        let dir = f.root().join(".mcs/backup");
        fs::write(dir.join("keep.txt"), b"unrelated").unwrap();
        fs::create_dir(dir.join("directory.zip")).unwrap();
        symlink(f.root().join("server.properties"), dir.join("symlink.zip")).unwrap();
        fs::hard_link(f.root().join("server.properties"), dir.join("hardlink.zip")).unwrap();
        fs::write(dir.join("one.zip"), b"one").unwrap();
        fs::write(dir.join("two.zip"), b"two").unwrap();
        set_time(&dir.join("one.zip"), 9);
        set_time(&dir.join("two.zip"), 10);
        let listed = f.store.list().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].name, "two.zip");
        assert_eq!(listed[0].created_at, "10");
        assert_eq!(listed[0].size_bytes, 3);
        for name in ["directory.zip", "symlink.zip", "hardlink.zip"] {
            assert!(f.store.delete(name).is_err());
        }
        assert_eq!(
            f.store.apply_retention(1, u64::MAX).unwrap(),
            vec!["one.zip"]
        );
        assert!(
            dir.join("keep.txt").exists()
                && dir.join("directory.zip").is_dir()
                && dir.join("symlink.zip").is_symlink()
        );
        f.store.delete("two.zip").unwrap();
        assert!(f.store.list().unwrap().is_empty());
        f.assert_other();
    }

    #[test]
    fn retention_keeps_newest_even_if_oversize_zero_count_or_zero_budget() {
        for (count, budget) in [(5, 1), (0, 0), (5, 0), (0, 100)] {
            let f = Fixture::new();
            let dir = f.root().join(".mcs/backup");
            for (i, name) in ["old.zip", "middle.zip", "new.zip"].iter().enumerate() {
                fs::write(dir.join(name), [0; 10]).unwrap();
                set_time(&dir.join(name), (i + 1) as u64);
            }
            assert_eq!(f.store.apply_retention(count, budget).unwrap().len(), 2);
            assert_eq!(
                f.store
                    .list()
                    .unwrap()
                    .iter()
                    .map(|r| r.name.as_str())
                    .collect::<Vec<_>>(),
                vec!["new.zip"]
            );
        }
    }

    #[test]
    fn retention_enforces_combined_limits_and_pins_created_backup_on_equal_mtime() {
        let f = Fixture::new();
        let dir = f.root().join(".mcs/backup");
        for (i, name) in ["a.zip", "b.zip", "c.zip"].iter().enumerate() {
            fs::write(dir.join(name), [0; 10]).unwrap();
            set_time(&dir.join(name), i as u64);
        }
        assert_eq!(f.store.apply_retention(3, 20).unwrap(), vec!["a.zip"]);
        assert_eq!(f.store.list().unwrap().len(), 2);
        set_time(&dir.join("b.zip"), 5);
        set_time(&dir.join("c.zip"), 5);
        f.store
            .apply_retention_preserving(1, 0, Some("b.zip"))
            .unwrap();
        assert_eq!(f.store.list().unwrap()[0].name, "b.zip");
        assert!(f
            .store
            .apply_retention_preserving(1, 100, Some("missing.zip"))
            .is_err());
        assert_eq!(f.store.list().unwrap().len(), 1);
    }

    #[test]
    fn refuses_symlink_world_destination_and_symlink_platform_root() {
        let f = Fixture::new();
        let record = f.store.pack(f.root()).unwrap();
        fs::rename(f.root().join("world"), f.root().join("real-world")).unwrap();
        symlink(f.root().join("real-world"), f.root().join("world")).unwrap();
        assert!(f.store.restore(&record.name, f.root()).is_err());
        assert_eq!(
            fs::read(f.root().join("real-world/region/r.0.0.mca")).unwrap(),
            b"original region"
        );
        let g = Fixture::new();
        fs::rename(g.root().join(".mcs"), g.root().join("real-mcs")).unwrap();
        symlink(g.root().join("real-mcs"), g.root().join(".mcs")).unwrap();
        assert!(g.store.pack(g.root()).is_err());
        assert!(g.store.list().is_err());
    }

    #[test]
    fn atomic_exchange_failure_leaves_existing_world_and_stage_untouched() {
        let f = Fixture::new();
        fs::create_dir(f.root().join("stage")).unwrap();
        fs::create_dir(f.root().join("stage/new")).unwrap();
        fs::write(f.root().join("stage/new/new-data"), b"new").unwrap();
        let root = open_directory(f.root(), false).unwrap();
        let stage = child_directory(&root, "stage", false).unwrap();
        let result = commit_world(&root, &stage, true, |_, old, _, new, flags| {
            assert_eq!((old, new, flags), ("world", "new", libc::RENAME_EXCHANGE));
            Err(BackupError::Io(io::Error::from_raw_os_error(libc::ENOSPC)))
        });
        assert!(result.is_err());
        f.assert_original();
        assert!(f.root().join("stage/new/new-data").exists());
        commit_world(&root, &stage, true, atomic_rename).unwrap();
        assert!(f.root().join("world/new-data").exists());
        assert_eq!(
            fs::read(f.root().join("stage/new/region/r.0.0.mca")).unwrap(),
            b"original region"
        );
    }

    #[test]
    fn missing_world_commit_never_overwrites_world_that_appeared_later() {
        let f = Fixture::new();
        fs::create_dir_all(f.root().join("stage/new")).unwrap();
        let root = open_directory(f.root(), false).unwrap();
        let stage = child_directory(&root, "stage", false).unwrap();
        assert!(commit_world(&root, &stage, false, atomic_rename).is_err());
        f.assert_original();
    }

    #[test]
    fn preflight_supports_zip64_end_records_and_bounds_raw_central_counts() {
        let f = Fixture::new();
        let data = gzip(NBT);
        let path = f.archive("zip64.zip", &[("level.dat", &data)]);
        let mut bytes = fs::read(&path).unwrap();
        let offset = bytes.len() - 22;
        let end = bytes.split_off(offset);
        let mut end64 = Vec::new();
        end64.extend_from_slice(b"PK\x06\x06");
        end64.extend_from_slice(&44u64.to_le_bytes());
        end64.extend_from_slice(&[45, 0, 45, 0]);
        end64.extend_from_slice(&[0; 8]);
        end64.extend_from_slice(&(le16(&end[10..]) as u64).to_le_bytes());
        end64.extend_from_slice(&(le16(&end[10..]) as u64).to_le_bytes());
        end64.extend_from_slice(&(le32(&end[12..]) as u64).to_le_bytes());
        end64.extend_from_slice(&(le32(&end[16..]) as u64).to_le_bytes());
        bytes.extend_from_slice(&end64);
        bytes.extend_from_slice(b"PK\x06\x07");
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&(offset as u64).to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        let mut end = end;
        end[8..12].fill(0xff);
        end[12..20].fill(0xff);
        bytes.extend_from_slice(&end);
        fs::write(&path, bytes).unwrap();
        f.store.restore("zip64.zip", f.root()).unwrap();
        assert!(f.root().join("world/level.dat").is_file());
        let mut file = File::open(path).unwrap();
        assert!(matches!(
            preflight_zip(
                &mut file,
                ArchiveLimits {
                    max_entries: 0,
                    ..ArchiveLimits::default()
                }
            ),
            Err(BackupError::LimitExceeded)
        ));
    }

    #[test]
    fn nbt_is_bounded_complete_and_requires_java_data_compound() {
        for data in [
            b"\x0a\x00\x00\x00".as_slice(),
            b"\x0a\x00\x00\x0a\x00\x04Data\x09\x00\x01x\x01\x7f\xff\xff\xff\x00\x00",
            b"\x0a\x00\x00\x0a\x00\x04Data\x00\x00trailing",
        ] {
            let f = Fixture::new();
            f.archive("bad-level.zip", &[("level.dat", &gzip(data))]);
            assert!(f.store.restore("bad-level.zip", f.root()).is_err());
            f.assert_original();
        }
    }

    #[test]
    fn filename_timestamp_uses_local_timezone() {
        // GNU date is an independent reference; run under any TZ without mutating the
        // process-wide environment shared with the other tests.
        for epoch in [1709251200_u64, 1722470400] {
            let expected = std::process::Command::new("date")
                .args(["-d", &format!("@{epoch}"), "+%Y-%m-%dT%H-%M-%S.123%z"])
                .output().unwrap();
            assert!(expected.status.success());
            assert_eq!(local_timestamp(u128::from(epoch) * 1000 + 123).unwrap(),
                       String::from_utf8(expected.stdout).unwrap().trim());
        }
    }

    #[test]
    fn empty_store_listing_retention_and_parallel_unique_pack_are_safe() {
        let f = Fixture::new();
        let absent = BackupArchiveStore::new(f.root().join("not-created"));
        assert!(absent.list().unwrap().is_empty());
        assert!(absent.apply_retention(1, 1).unwrap().is_empty());
        assert!(!f.root().join("not-created").exists());
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let store = f.store.clone();
            let root = f.root().to_owned();
            tasks.push(std::thread::spawn(move || store.pack(root).unwrap().name));
        }
        let mut names = std::collections::BTreeSet::new();
        for task in tasks {
            assert!(names.insert(task.join().unwrap()));
        }
        assert_eq!(f.store.list().unwrap().len(), 4);
    }
    #[test]
    fn wrapped_directory_crc_is_checked_and_explicit_wrapper_is_not_restored_as_nested_world() {
        let f = Fixture::new();
        let level = gzip(NBT);
        let path = f.archive(
            "wrapped.zip",
            &[
                ("world/", b""),
                ("world/level.dat", &level),
                ("world/empty/", b""),
            ],
        );
        f.store.restore("wrapped.zip", f.root()).unwrap();
        assert!(f.root().join("world/empty").is_dir());
        assert!(!f.root().join("world/world").exists());
        let mut zip = ZipArchive::new(File::open(&path).unwrap()).unwrap();
        let offset = zip.by_name("world/").unwrap().central_header_start() as usize + 16;
        let mut bytes = fs::read(&path).unwrap();
        bytes[offset..offset + 4].copy_from_slice(&1u32.to_le_bytes());
        fs::write(&path, bytes).unwrap();
        assert!(f.store.restore("wrapped.zip", f.root()).is_err());
        assert!(f.root().join("world/empty").is_dir());
        f.assert_other();
        f.assert_no_stage();
    }

    #[test]
    fn oversized_newest_does_not_keep_additional_zero_byte_archives() {
        let f = Fixture::new();
        let dir = f.root().join(".mcs/backup");
        fs::write(dir.join("old.zip"), b"").unwrap();
        set_time(&dir.join("old.zip"), 1);
        fs::write(dir.join("new.zip"), b"oversized").unwrap();
        set_time(&dir.join("new.zip"), 2);
        assert_eq!(f.store.apply_retention(5, 1).unwrap(), vec!["old.zip"]);
        assert_eq!(f.store.list().unwrap().len(), 1);
    }
}
