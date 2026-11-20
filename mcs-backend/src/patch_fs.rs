//! Bounded ZIP patch preparation and descriptor-relative application (Linux).
//!
//! API integration: call `prepare` with an already securely opened instance root,
//! store the returned `PreparedPatch` in the short-lived upload session, expose
//! `plan()`, then consume it with `apply`. Dropping a session removes its private
//! extraction directory. Run these blocking methods off the async executor.
//! The caller MUST hold the stopped-instance lifecycle and file-mutation guards
//! during prepare/apply and verify that the instance identity is still current.
//! Writes are atomic per file, NOT transactional across the patch; `ApplyFailure`
//! reports paths already committed. Never advertise rollback on failure.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{File, Metadata},
    io::{self, Read, Seek, SeekFrom, Write},
    os::{fd::{AsRawFd, FromRawFd}, unix::fs::MetadataExt},
    path::{Component, Path, PathBuf},
};
use tempfile::TempDir;
use zip::ZipArchive;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_archive_bytes: u64,
    pub max_entries: usize,
    pub max_file_bytes: u64,
    pub max_uncompressed_bytes: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_archive_bytes: 128 * 1024 * 1024,
            max_entries: 4096,
            max_file_bytes: 128 * 1024 * 1024,
            max_uncompressed_bytes: 512 * 1024 * 1024,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid or unsafe patch path")]
    UnsafePath,
    #[error("patch archive exceeds configured limits")]
    LimitExceeded,
    #[error("invalid ZIP patch: {0}")]
    InvalidArchive(&'static str),
    #[error("patch target is protected or read-only")]
    Protected,
    #[error("patch target changed; prepare a new plan")]
    Changed,
    #[error("invalid selection or missing overwrite confirmation")]
    InvalidSelection,
    #[error("patch filesystem error: {0}")]
    Io(#[from] io::Error),
    #[error("patch ZIP error: {0}")]
    Zip(#[from] zip::result::ZipError),
}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action { Add, Replace, Protected, Conflict }

#[derive(Debug, Clone, Serialize)]
pub struct PlanEntry {
    pub path: String,
    pub size_bytes: u64,
    pub action: Action,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub path: String,
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct ApplyOutcome { pub applied: Vec<String> }

#[derive(Debug, thiserror::Error)]
#[error("{error}; {count} patch files committed", count = .applied.len())]
pub struct ApplyFailure {
    pub error: Error,
    pub applied: Vec<String>,
}

// Metadata fingerprints also cover same-size in-place edits and chmod/link changes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp { dev: u64, ino: u64, len: u64, mode: u32, links: u64, mtime: i64, mn: i64, ctime: i64, cn: i64 }
impl Stamp {
    fn new(m: &Metadata) -> Self {
        Self { dev: m.dev(), ino: m.ino(), len: m.len(), mode: m.mode(), links: m.nlink(), mtime: m.mtime(), mn: m.mtime_nsec(), ctime: m.ctime(), cn: m.ctime_nsec() }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
struct DirectoryIdentity { dev: u64, ino: u64, mode: u32 }
impl DirectoryIdentity {
    fn new(m: &Metadata) -> Self { Self { dev: m.dev(), ino: m.ino(), mode: m.mode() } }
}
#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    parents: Vec<(String, DirectoryIdentity)>,
    file: Option<Stamp>,
}
struct Entry {
    public: PlanEntry,
    staged: PathBuf,
    snapshot: Option<Snapshot>,
}

pub struct PreparedPatch {
    root: File,
    root_identity: DirectoryIdentity,
    entries: Vec<Entry>,
    // Opaque numeric filenames: ZIP names are never passed to filesystem extraction.
    _workspace: TempDir,
    // Kept open until AFTER TempDir cleanup, which uses its descriptor path.
    _workspace_parent: File,
    protection: Protection,
}

/// Root must be supplied by the caller's trusted, no-follow instance resolver.
/// `workspace_parent` must be an existing private directory under service data;
/// it is opened component-by-component without following links. Metadata must
/// describe this same instance; launch paths become additional read-only paths.
/// Policy-protected entries (including directories) reject the whole archive.
/// Archive names must be UTF-8 slash-separated relative paths; no wrapper-prefix
/// stripping or implicit deletion is performed. Directory entries are validated
/// but only files are selectable; empty directories are not installed.
pub fn prepare<R: Read + Seek>(root: File, workspace_parent: &Path, metadata: &crate::instance::InstanceMetadata, archive: R, limits: Limits) -> Result<PreparedPatch> {
    prepare_with_progress(root, workspace_parent, metadata, archive, limits, |_, _, _| {})
}

pub fn prepare_with_progress<R: Read + Seek>(root: File, workspace_parent: &Path, metadata: &crate::instance::InstanceMetadata, mut archive: R, limits: Limits, mut progress: impl FnMut(&'static str, usize, usize)) -> Result<PreparedPatch> {
    let protection = Protection::from_metadata(metadata)?;
    let root_meta = root.metadata()?;
    check_directory(&root_meta, root_meta.dev())?;
    validate_zip_directory(&mut archive, limits, Some(&protection))?;
    archive.seek(SeekFrom::Start(0))?;
    let mut archive = ZipArchive::new(archive)?;
    if archive.len() > limits.max_entries { return Err(Error::LimitExceeded); }
    // Caller supplies a service-data directory, never an OS-global temp location.
    let workspace_parent = open_workspace_parent(workspace_parent)?;
    let workspace = tempfile::Builder::new().prefix("patch-").tempdir_in(fd_path(&workspace_parent))?;
    let mut extracted = Vec::new();
    let mut names = BTreeMap::<String, bool>::new();
    let mut total = 0u64;
    for index in 0..archive.len() {
        progress("extracting", index, archive.len());
        let mut source = archive.by_index(index)?;
        let raw = std::str::from_utf8(source.name_raw()).map_err(|_| Error::UnsafePath)?;
        let directory = source.is_dir();
        let path = if directory { raw.strip_suffix('/').ok_or(Error::UnsafePath)? } else { raw }.to_owned();
        valid(&path)?;
        if protection.protected(&path) || (!directory && path.eq_ignore_ascii_case("mods")) { return Err(Error::Protected); }
        if source.encrypted() { return Err(Error::InvalidArchive("encrypted entries are unsupported")); }
        if let Some(mode) = source.unix_mode() {
            let kind = mode & libc::S_IFMT;
            if mode & 0o7000 != 0 || (kind != 0 && kind != if directory { libc::S_IFDIR } else { libc::S_IFREG }) {
                return Err(Error::InvalidArchive("links or special entries are unsupported"));
            }
        }
        if names.insert(path.clone(), directory).is_some() {
            return Err(Error::InvalidArchive("duplicate archive path"));
        }
        if directory {
            if source.size() != 0 { return Err(Error::InvalidArchive("nonempty directory entry")); }
            // Include explicit directory entries in permission/link validation.
            inspect(&root, &format!("{path}/.patch-directory-probe"))?;
            continue;
        }
        if source.size() > limits.max_file_bytes { return Err(Error::LimitExceeded); }
        total = total.checked_add(source.size()).ok_or(Error::LimitExceeded)?;
        if total > limits.max_uncompressed_bytes { return Err(Error::LimitExceeded); }
        let staged = workspace.path().join(index.to_string());
        let mut output = File::options().write(true).create_new(true).open(&staged)?;
        let entry_size = source.size();
        let copied = io::copy(&mut (&mut source).take(entry_size.saturating_add(1)), &mut output)?;
        if copied > limits.max_file_bytes { return Err(Error::LimitExceeded); }
        if copied != source.size() { return Err(Error::InvalidArchive("entry length mismatch")); }
        // Full entry consumption above verifies decompression and ZIP CRC before planning.
        output.flush()?;
        extracted.push((path, staged, copied));
    }
    progress("extracting", archive.len(), archive.len());
    let files = extracted.len();
    let mut entries = Vec::with_capacity(files);
    for (index, (path, staged, copied)) in extracted.into_iter().enumerate() {
        progress("analyzing", index, files);
        let (action, reason, snapshot) = match inspect(&root, &path) {
            Ok(snapshot) => (if snapshot.file.is_some() { Action::Replace } else { Action::Add }, None, Some(snapshot)),
            Err(Error::UnsafePath) => (Action::Conflict, Some("target is a link, special file, directory, or crosses a filesystem boundary".into()), None),
            // A single read-only entry rejects the ENTIRE patch before review.
            Err(error) => return Err(error),
        };
        entries.push(Entry { public: PlanEntry { path, size_bytes: copied, action, reason }, staged, snapshot });
    }
    for path in names.keys() {
        let mut prefix = path.as_str();
        while let Some((parent, _)) = prefix.rsplit_once('/') {
            if names.get(parent) == Some(&false) { return Err(Error::InvalidArchive("file/directory path collision")); }
            prefix = parent;
        }
    }
    if entries.is_empty() { return Err(Error::InvalidArchive("patch contains no files")); }
    entries.sort_by(|a, b| a.public.path.cmp(&b.public.path));
    progress("analyzing", files, files);
    Ok(PreparedPatch { root, root_identity: DirectoryIdentity::new(&root_meta), entries, _workspace: workspace, _workspace_parent: workspace_parent, protection })
}

impl PreparedPatch {
    pub fn plan(&self) -> Vec<PlanEntry> { self.entries.iter().map(|e| e.public.clone()).collect() }

    /// Unselected entries are skipped. Existing files require explicit overwrite.
    /// Validate the complete selection and all snapshots before the first write.
    /// Consuming self cleans extraction even when validation or application fails.
    pub fn apply(self, selections: &[Selection]) -> std::result::Result<ApplyOutcome, ApplyFailure> {
        self.apply_with_progress(selections, |_, _| {})
    }

    pub fn apply_with_progress(self, selections: &[Selection], mut progress: impl FnMut(usize, usize)) -> std::result::Result<ApplyOutcome, ApplyFailure> {
        let mut applied = Vec::new();
        let result = self.apply_inner(selections, &mut applied, &mut progress);
        match result {
            Ok(()) => Ok(ApplyOutcome { applied }),
            Err(error) => Err(ApplyFailure { error, applied }),
        }
    }

    fn apply_inner(&self, selections: &[Selection], applied: &mut Vec<String>, progress: &mut impl FnMut(usize, usize)) -> Result<()> {
        if selections.is_empty() || selections.len() > self.entries.len() { return Err(Error::InvalidSelection); }
        if DirectoryIdentity::new(&self.root.metadata()?) != self.root_identity { return Err(Error::Changed); }
        let mut seen = BTreeSet::new();
        progress(0, selections.len());
        let mut selected = Vec::new();
        for selection in selections {
            if !seen.insert(&selection.path) { return Err(Error::InvalidSelection); }
            let entry = self.entries.iter().find(|e| e.public.path == selection.path).ok_or(Error::InvalidSelection)?;
            match entry.public.action {
                Action::Add => {},
                Action::Replace if selection.overwrite => {},
                Action::Replace => return Err(Error::InvalidSelection),
                Action::Protected => return Err(Error::Protected),
                Action::Conflict => return Err(Error::UnsafePath),
            }
            if self.protection.protected(&entry.public.path) { return Err(Error::Protected); }
            if Some(inspect(&self.root, &entry.public.path)?) != entry.snapshot { return Err(Error::Changed); }
            selected.push(entry);
        }
        // Keep identities for directories created by this application; subsequent
        // selected files may share them without relaxing checks on existing parents.
        let mut created = BTreeMap::<String, DirectoryIdentity>::new();
        let mut cleanup = CreatedDirectories(Vec::new());
        for entry in selected {
            let snapshot = entry.snapshot.as_ref().ok_or(Error::InvalidSelection)?;
            let (parent, name) = ensure_parent(&self.root, &entry.public.path, snapshot, &mut created, &mut cleanup)?;
            let current = inspect_leaf(&parent, &name, self.root_identity.dev)?;
            if current != snapshot.file { return Err(Error::Changed); }
            let mut staged = File::open(&entry.staged)?;
            let mut temp = tempfile::Builder::new().prefix(".mcs-patch-").tempfile_in(fd_path(&parent))?;
            let count = io::copy(&mut staged, temp.as_file_mut())?;
            if count != entry.public.size_bytes { return Err(Error::Changed); }
            // Ignore all ZIP permissions; preserve ordinary existing mode only.
            let mode = snapshot.file.as_ref().map(|s| s.mode & 0o777).unwrap_or(0o644);
            if unsafe { libc::fchmod(temp.as_file().as_raw_fd(), mode) } != 0 { return Err(io::Error::last_os_error().into()); }
            temp.as_file().sync_all()?;
            // Re-resolve the parent before publication to detect rename/symlink swaps.
            let again = inspect(&self.root, &entry.public.path)?;
            if again.file != snapshot.file { return Err(Error::Changed); }
            if again.parents.len() + 1 != entry.public.path.split('/').count() { return Err(Error::Changed); }
            let resolved_parent = again.parents.last().map(|(_, identity)| identity).unwrap_or(&self.root_identity);
            if resolved_parent != &DirectoryIdentity::new(&parent.metadata()?) { return Err(Error::Changed); }
            for (path, identity) in &again.parents {
                let expected = snapshot.parents.iter().find(|(p, _)| p == path).map(|(_, i)| i).or_else(|| created.get(path));
                if expected != Some(identity) { return Err(Error::Changed); }
            }
            let target = fd_path(&parent).join(&name);
            if snapshot.file.is_some() {
                temp.persist(&target).map_err(|e| Error::Io(e.error))?;
            } else {
                temp.persist_noclobber(&target).map_err(|e| Error::Io(e.error))?;
            }
            applied.push(entry.public.path.clone());
            parent.sync_all()?;
            progress(applied.len(), selections.len());
        }
        Ok(())
    }
}

/// Bounded path-only audit helper. Does not inflate content or allocate the ZIP
/// library entry map. Protection decisions still belong to `prepare`.
pub fn archive_paths<R: Read + Seek>(reader: &mut R, limits: Limits) -> Result<Vec<String>> {
    let paths = validate_zip_directory(reader, limits, None)?;
    reader.seek(SeekFrom::Start(0))?;
    Ok(paths)
}

// Inspect the bounded central directory BEFORE ZipArchive allocates its entry
// table. zip 2 collapses duplicate names in its map, so archive.len() alone does
// not enforce a true entry limit and cannot detect duplicate central records.
// ZIP64, split archives, trailing data are deliberately
// unsupported by this small patch format (all supported limits fit classic ZIP).
fn validate_zip_directory<R: Read + Seek>(reader: &mut R, limits: Limits, protection: Option<&Protection>) -> Result<Vec<String>> {
    let length = reader.seek(SeekFrom::End(0))?;
    if length > limits.max_archive_bytes { return Err(Error::LimitExceeded); }
    if length < 22 { return Err(Error::InvalidArchive("missing end record")); }
    let tail_length = length.min(65_557) as usize;
    reader.seek(SeekFrom::Start(length - tail_length as u64))?;
    let mut tail = vec![0; tail_length];
    reader.read_exact(&mut tail)?;
    let end = (0..=tail.len() - 22).rev().find(|&i| {
        tail[i..i + 4] == *b"PK\x05\x06" && i + 22 + u16::from_le_bytes([tail[i + 20], tail[i + 21]]) as usize == tail.len()
    }).ok_or(Error::InvalidArchive("missing or ambiguous end record"))?;
    let record = &tail[end..];
    let u16_at = |i| u16::from_le_bytes([record[i], record[i + 1]]);
    let u32_at = |i| u32::from_le_bytes([record[i], record[i + 1], record[i + 2], record[i + 3]]);
    let count = u16_at(10) as usize;
    let directory_size = u32_at(12) as u64;
    let directory_start = u32_at(16) as u64;
    let end_offset = length - tail_length as u64 + end as u64;
    if u16_at(4) != 0 || u16_at(6) != 0 || u16_at(8) as usize != count || count == 65_535
        || directory_start + directory_size != end_offset {
        return Err(Error::InvalidArchive("split, ZIP64 or inconsistent archive"));
    }
    if count > limits.max_entries { return Err(Error::LimitExceeded); }
    reader.seek(SeekFrom::Start(directory_start))?;
    let mut names = BTreeSet::new();
    let mut total = 0u64;
    for _ in 0..count {
        if reader.stream_position()?.saturating_add(46) > end_offset { return Err(Error::InvalidArchive("truncated central directory")); }
        let mut header = [0u8; 46];
        reader.read_exact(&mut header)?;
        if header[..4] != *b"PK\x01\x02" { return Err(Error::InvalidArchive("invalid central directory")); }
        let short = |i| u16::from_le_bytes([header[i], header[i + 1]]);
        let long = |i| u32::from_le_bytes([header[i], header[i + 1], header[i + 2], header[i + 3]]);
        let size = long(24) as u64;
        if size > limits.max_file_bytes { return Err(Error::LimitExceeded); }
        total = total.checked_add(size).ok_or(Error::LimitExceeded)?;
        if total > limits.max_uncompressed_bytes { return Err(Error::LimitExceeded); }
        if short(34) != 0 || long(42) as u64 >= directory_start || long(20) == u32::MAX || long(24) == u32::MAX {
            return Err(Error::InvalidArchive("invalid local entry or ZIP64 archive"));
        }
        if short(8) & 1 != 0 { return Err(Error::InvalidArchive("encrypted entries are unsupported")); }
        let name_length = short(28) as usize;
        let remaining = short(30) as u64 + short(32) as u64;
        if name_length == 0 || name_length > 4097 { return Err(Error::UnsafePath); }
        if reader.stream_position()?.saturating_add(name_length as u64).saturating_add(remaining) > end_offset {
            return Err(Error::InvalidArchive("truncated central entry"));
        }
        let mut name = vec![0; name_length];
        reader.read_exact(&mut name)?;
        let name = std::str::from_utf8(&name).map_err(|_| Error::UnsafePath)?;
        let normalized = name.strip_suffix('/').unwrap_or(name);
        valid(normalized)?;
        if protection.is_some_and(|policy| policy.protected(normalized)) { return Err(Error::Protected); }
        if !names.insert(normalized.to_owned()) { return Err(Error::InvalidArchive("duplicate archive path")); }
        reader.seek(SeekFrom::Current(remaining as i64))?;
    }
    if reader.stream_position()? != end_offset { return Err(Error::InvalidArchive("central directory entry count mismatch")); }
    Ok(names.into_iter().collect())
}

#[derive(Debug)]
struct Protection { launch_paths: BTreeSet<String> }
impl Protection {
    fn from_metadata(metadata: &crate::instance::InstanceMetadata) -> Result<Self> {
        let mut policy = Self { launch_paths: BTreeSet::new() };
        let root = lexical_absolute(&metadata.instance_dir)?;
        let working = lexical_absolute(&metadata.launch_spec.working_dir)?;
        let mut add = |value: &str| -> Result<()> {
            if value.is_empty() { return Ok(()); }
            let value = value.strip_suffix("/*").unwrap_or(value);
            let path = Path::new(value);
            let absolute = lexical_absolute(&if path.is_absolute() { path.to_owned() } else { working.join(path) })?;
            if let Ok(relative) = absolute.strip_prefix(&root) {
                let relative = relative.to_str().ok_or(Error::UnsafePath)?.to_ascii_lowercase();
                if relative.is_empty() { return Err(Error::Protected); }
                valid(&relative)?;
                policy.launch_paths.insert(relative);
            }
            Ok(())
        };
        add(metadata.launch_spec.java_path.to_str().ok_or(Error::UnsafePath)?)?;
        let args = &metadata.launch_spec.jvm_args;
        let mut paths_next = false;
        let mut patch_module_next = false;
        for argument in args {
            if paths_next {
                let paths = if patch_module_next { argument.split_once('=').map(|(_, paths)| paths).unwrap_or(argument) } else { argument };
                for path in paths.split(':') { add(path)?; }
                patch_module_next = false;
                paths_next = false;
                continue;
            }
            if matches!(argument.as_str(), "-jar" | "-cp" | "-classpath" | "--class-path" | "-p" | "--module-path" | "--upgrade-module-path" | "--patch-module") {
                paths_next = true;
                patch_module_next = argument == "--patch-module";
            } else if let Some(path) = argument.strip_prefix('@') {
                add(path)?;
            } else if let Some(path) = argument.strip_prefix("-javaagent:").or_else(|| argument.strip_prefix("-agentpath:")) {
                add(path.split('=').next().unwrap_or(path))?;
            } else if let Some((key, values)) = argument.split_once('=') {
                if matches!(key, "--class-path" | "--module-path" | "--upgrade-module-path" | "-Djava.class.path" | "-DlegacyClassPath" | "-Djava.library.path") {
                    for path in values.split(':') { add(path)?; }
                } else if key == "--patch-module" {
                    let paths = values.split_once('=').map(|(_, paths)| paths).unwrap_or(values);
                    for path in paths.split(':') { add(path)?; }
                }
            }
        }
        if let Some(classpath) = metadata.launch_spec.env.get("CLASSPATH") {
            for path in classpath.split(':') { add(path)?; }
        }
        Ok(policy)
    }
    fn protected(&self, path: &str) -> bool {
        if protected_reason(path).is_some() { return true; }
        let path = path.to_ascii_lowercase();
        self.launch_paths.iter().any(|launch| {
            path == *launch || path.starts_with(&format!("{launch}/")) || launch.starts_with(&format!("{path}/"))
        })
    }
}
fn lexical_absolute(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() { return Err(Error::UnsafePath); }
    let mut normalized = PathBuf::from("/");
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => {},
            Component::Normal(name) => normalized.push(name),
            Component::ParentDir => { if !normalized.pop() { return Err(Error::UnsafePath); } },
            Component::Prefix(_) => return Err(Error::UnsafePath),
        }
    }
    Ok(normalized)
}
fn open_workspace_parent(path: &Path) -> Result<File> {
    if !path.is_absolute() { return Err(Error::UnsafePath); }
    let mut directory = File::open("/")?;
    for component in path.components() {
        match component {
            Component::RootDir => {},
            Component::Normal(name) => {
                let name = name.to_str().ok_or(Error::UnsafePath)?;
                let next = open_at(&directory, name)?.ok_or(Error::UnsafePath)?;
                if !next.metadata()?.is_dir() { return Err(Error::UnsafePath); }
                directory = readable_directory(next)?;
            },
            _ => return Err(Error::UnsafePath),
        }
    }
    let meta = directory.metadata()?;
    check_directory(&meta, meta.dev())?;
    Ok(directory)
}
// On every exit, remove only empty directories created by this apply, in reverse
// order and only while the descriptor-relative entry still has our identity.
struct CreatedDirectories(Vec<(File, String, DirectoryIdentity)>);
impl Drop for CreatedDirectories {
    fn drop(&mut self) {
        while let Some((parent, name, identity)) = self.0.pop() {
            let same = open_at(&parent, &name).ok().flatten().and_then(|f| f.metadata().ok())
                .map(|m| DirectoryIdentity::new(&m) == identity).unwrap_or(false);
            if same {
                if let Ok(name) = cstr(&name) {
                    unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR); }
                }
            }
        }
    }
}

fn valid(path: &str) -> Result<()> {
    if path.is_empty() || path.contains(':') || crate::instance_files::valid(path).is_err() { return Err(Error::UnsafePath); }
    Ok(())
}

pub fn protected_reason(path: &str) -> Option<&'static str> {
    // Case-insensitive policy is deliberately stricter than the Linux filesystem.
    let lower = path.to_ascii_lowercase();
    let mut components = lower.split('/');
    let top = components.next().unwrap_or("");
    // Patches deliberately permit ALL ordinary mods content, including resource
    // and configuration files; the generic file editor remains read-only there.
    if top != "mods" {
        if let Some(reason) = crate::instance_files::readonly_reason(&lower) { return Some(reason); }
    } else if let Some(name) = components.next() {
        // Share the mod runtime's exact enabled/disabled filename recognition.
        // Only the direct managed mods entry is protected by this name policy.
        if crate::api_mods::split_state(name).is_some_and(|(enabled, _)| enabled == crate::api_mods::BRIDGE_COMPANION) {
            return Some("managed Bridge artifacts cannot be patched");
        }
    }
    if lower.split('/').any(|part| part.starts_with(".mcs-patch-")) { return Some("reserved patch workspace name"); }
    None
}

fn check_directory(meta: &Metadata, device: u64) -> Result<()> {
    if !meta.is_dir() || meta.dev() != device { return Err(Error::UnsafePath); }
    if meta.mode() & 0o222 == 0 || meta.mode() & 0o7000 != 0 { return Err(Error::Protected); }
    Ok(())
}
fn cstr(name: &str) -> Result<CString> { CString::new(name).map_err(|_| Error::UnsafePath) }
fn open_at(parent: &File, name: &str) -> Result<Option<File>> {
    let name = cstr(name)?;
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    if fd < 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::NotFound { Ok(None) } else { Err(error.into()) };
    }
    Ok(Some(unsafe { File::from_raw_fd(fd) }))
}
fn fd_path(file: &File) -> PathBuf { PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd())) }
fn readable_directory(file: File) -> Result<File> { Ok(File::open(fd_path(&file))?) }
fn inspect_leaf(parent: &File, name: &str, dev: u64) -> Result<Option<Stamp>> {
    match open_at(parent, name)? {
        None => Ok(None),
        Some(file) => {
            let meta = file.metadata()?;
            if !meta.is_file() || meta.nlink() != 1 || meta.dev() != dev { return Err(Error::UnsafePath); }
            if meta.mode() & 0o222 == 0 || meta.mode() & 0o7000 != 0 { return Err(Error::Protected); }
            Ok(Some(Stamp::new(&meta)))
        }
    }
}
fn inspect(root: &File, path: &str) -> Result<Snapshot> {
    valid(path)?;
    let dev = root.metadata()?.dev();
    check_directory(&root.metadata()?, dev)?;
    let mut parent = root.try_clone()?;
    let mut parents = Vec::new();
    let components: Vec<_> = path.split('/').collect();
    let mut prefix = String::new();
    for component in &components[..components.len() - 1] {
        if !prefix.is_empty() { prefix.push('/'); }
        prefix.push_str(component);
        let Some(next) = open_at(&parent, component)? else { return Ok(Snapshot { parents, file: None }); };
        let meta = next.metadata()?;
        check_directory(&meta, dev)?;
        parents.push((prefix.clone(), DirectoryIdentity::new(&meta)));
        parent = next;
    }
    Ok(Snapshot { parents, file: inspect_leaf(&parent, components.last().unwrap(), dev)? })
}
fn ensure_parent(root: &File, path: &str, snapshot: &Snapshot, created: &mut BTreeMap<String, DirectoryIdentity>, cleanup: &mut CreatedDirectories) -> Result<(File, String)> {
    let dev = root.metadata()?.dev();
    let components: Vec<_> = path.split('/').collect();
    let mut parent = root.try_clone()?;
    let mut prefix = String::new();
    for component in &components[..components.len() - 1] {
        if !prefix.is_empty() { prefix.push('/'); }
        prefix.push_str(component);
        let expected = snapshot.parents.iter().find(|(p, _)| p == &prefix).map(|(_, i)| i).or_else(|| created.get(&prefix)).cloned();
        let next = match open_at(&parent, component)? {
            Some(next) => {
                if expected.as_ref() != Some(&DirectoryIdentity::new(&next.metadata()?)) { return Err(Error::Changed); }
                next
            },
            None => {
                if expected.is_some() { return Err(Error::Changed); }
                let name = cstr(component)?;
                if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o755) } != 0 { return Err(io::Error::last_os_error().into()); }
                let next = open_at(&parent, component)?.ok_or(Error::Changed)?;
                created.insert(prefix.clone(), DirectoryIdentity::new(&next.metadata()?));
                cleanup.0.push((parent.try_clone()?, component.to_string(), DirectoryIdentity::new(&next.metadata()?)));
                next
            },
        };
        check_directory(&next.metadata()?, dev)?;
        parent = readable_directory(next)?;
    }
    Ok((parent, components.last().unwrap().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Cursor, os::unix::fs::{symlink, PermissionsExt}};
    use zip::{write::SimpleFileOptions, ZipWriter};

    fn zip(entries: &[(&str, &[u8])]) -> Cursor<Vec<u8>> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap()
    }
    fn metadata(root: &TempDir) -> crate::instance::InstanceMetadata {
        crate::instance::InstanceMetadata {
            id: "patch-test".into(), name: "Patch test".into(), mc_version: "1.21.1".into(),
            loader: None, loader_version: None, instance_dir: root.path().into(),
            launch_spec: crate::installer::types::LaunchSpec {
                working_dir: root.path().into(), java_path: "/usr/bin/java".into(),
                jvm_args: vec!["-jar".into(), "launch/server.jar".into()], env: Default::default(),
            },
            jvm_options: None, state: crate::instance::InstanceState::Stopped, pid: None,
            modpack_info: None, created_at: "0".into(), updated_at: "0".into(),
        }
    }
    fn prepare_at(root: &TempDir, entries: &[(&str, &[u8])]) -> Result<PreparedPatch> {
        prepare(File::open(root.path()).unwrap(), root.path(), &metadata(root), zip(entries), Limits::default())
    }
    fn select(path: &str, overwrite: bool) -> Selection { Selection { path: path.into(), overwrite } }

    #[test]
    fn plan_apply_and_cleanup() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("existing.txt"), b"old").unwrap();
        let patch = prepare_at(&root, &[("existing.txt", b"new"), ("config/nested/new.txt", b"added")]).unwrap();
        let workspace = patch._workspace.path().to_owned();
        assert_eq!(patch.plan().iter().map(|p| p.action).collect::<Vec<_>>(), vec![Action::Add, Action::Replace]);
        assert_eq!(fs::read(root.path().join("existing.txt")).unwrap(), b"old");
        let outcome = patch.apply(&[select("existing.txt", true), select("config/nested/new.txt", false)]).unwrap();
        assert_eq!(outcome.applied.len(), 2);
        assert_eq!(fs::read(root.path().join("existing.txt")).unwrap(), b"new");
        assert_eq!(fs::read(root.path().join("config/nested/new.txt")).unwrap(), b"added");
        assert!(!workspace.exists());
    }

    #[test]
    fn selection_is_explicit_and_preflight_is_all_or_nothing() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("existing"), b"old").unwrap();
        let patch = prepare_at(&root, &[("new", b"yes"), ("existing", b"no")]).unwrap();
        let failure = patch.apply(&[select("new", false), select("existing", false)]).unwrap_err();
        assert!(matches!(failure.error, Error::InvalidSelection));
        assert!(failure.applied.is_empty());
        assert!(!root.path().join("new").exists());
        let patch = prepare_at(&root, &[("new", b"yes"), ("existing", b"no")]).unwrap();
        patch.apply(&[select("new", false)]).unwrap();
        assert_eq!(fs::read(root.path().join("existing")).unwrap(), b"old");
    }

    #[test]
    fn mods_exception_allows_resources_but_denies_managed_bridge_in_the_same_directory() {
        let root = tempfile::tempdir().unwrap();
        let allowed = ["mods/ordinary.jar", "mods/resources/zh_cn.json", "mods/readme.txt", "mods/mcs-bridge-notes.txt", "config/mcs-bridge-companion.jar", "config/mc-bridge.json"];
        let entries: Vec<_> = allowed.iter().map(|path| (*path, b"patched".as_slice())).collect();
        let patch = prepare_at(&root, &entries).unwrap();
        let selections: Vec<_> = allowed.iter().map(|path| select(path, false)).collect();
        assert_eq!(patch.apply(&selections).unwrap().applied.len(), allowed.len());
        for path in allowed { assert_eq!(fs::read(root.path().join(path)).unwrap(), b"patched", "{path}"); }
        for name in ["mcs-bridge-companion.jar", "mcs-bridge-companion.jar.disabled", "mcs-bridge-companion.jar.client-only-disabled"] {
            let path = format!("mods/{name}");
            fs::write(root.path().join(&path), b"managed").unwrap();
            assert!(matches!(prepare_at(&root, &[("mods/readme.txt", b"no"), (&path, b"bad")]), Err(Error::Protected)), "{path}");
            assert_eq!(fs::read(root.path().join(&path)).unwrap(), b"managed");
            assert_eq!(fs::read(root.path().join("mods/readme.txt")).unwrap(), b"patched");
        }
        // Explicit mods/ ZIP directory entries are permitted too.
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer.add_directory("mods/", SimpleFileOptions::default()).unwrap();
        writer.start_file("mods/second.json", SimpleFileOptions::default()).unwrap();
        writer.write_all(b"{}").unwrap();
        let patch = prepare(File::open(root.path()).unwrap(), root.path(), &metadata(&root), writer.finish().unwrap(), Limits::default()).unwrap();
        patch.apply(&[select("mods/second.json", false)]).unwrap();
    }

    #[test]
    fn protected_paths_are_not_selectable() {
        let root = tempfile::tempdir().unwrap();
        for path in [".mcs/state", "mods", "libraries/a.jar", "mods/mcs-bridge-companion.jar", "world/level.dat", "server.properties", "mods/mcs-bridge-companion.jar.disabled", "mods/mcs-bridge-companion.jar.client-only-disabled", "MODS/MCS-BRIDGE-COMPANION.JAR"] {
            assert!(matches!(prepare_at(&root, &[("safe.txt", b"safe"), (path, b"bad")]), Err(Error::Protected)), "{path}");
        }
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn archive_traversal_and_file_directory_collisions_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        for path in ["../escape", "/absolute", "a/../escape", "a//b", "a\\b", "C:/escape", "./a"] {
            assert!(prepare_at(&root, &[(path, b"bad")]).is_err(), "{path}");
        }
        assert!(matches!(prepare_at(&root, &[("a", b"file"), ("a/b", b"child")]), Err(Error::InvalidArchive(_))));
    }

    #[test]
    fn symlinks_hardlinks_special_files_and_readonly_targets_are_blocked() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret"), b"untouched").unwrap();
        symlink(outside.path(), root.path().join("link")).unwrap();
        fs::hard_link(outside.path().join("secret"), root.path().join("hard")).unwrap();
        fs::write(root.path().join("readonly"), b"old").unwrap();
        fs::set_permissions(root.path().join("readonly"), fs::Permissions::from_mode(0o444)).unwrap();
        fs::create_dir(root.path().join("directory")).unwrap();
        let directory = File::open(root.path()).unwrap();
        assert_eq!(unsafe { libc::mkfifoat(directory.as_raw_fd(), c"fifo".as_ptr(), 0o600) }, 0);
        for path in ["link/secret", "hard", "directory", "fifo"] {
            assert_eq!(prepare_at(&root, &[(path, b"bad")]).unwrap().plan()[0].action, Action::Conflict);
        }
        assert!(matches!(prepare_at(&root, &[("readonly", b"bad")]), Err(Error::Protected)));
        assert_eq!(fs::read(outside.path().join("secret")).unwrap(), b"untouched");
    }

    #[test]
    fn changes_after_prepare_invalidate_the_whole_selection() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("old"), b"before").unwrap();
        let patch = prepare_at(&root, &[("new", b"new"), ("old", b"after")]).unwrap();
        fs::write(root.path().join("old"), b"external change").unwrap();
        let failure = patch.apply(&[select("new", false), select("old", true)]).unwrap_err();
        assert!(matches!(failure.error, Error::Changed));
        assert!(failure.applied.is_empty());
        assert!(!root.path().join("new").exists());
    }

    #[test]
    fn parent_symlink_swap_never_writes_outside() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("config")).unwrap();
        let patch = prepare_at(&root, &[("config/new", b"bad")]).unwrap();
        fs::remove_dir(root.path().join("config")).unwrap();
        symlink(outside.path(), root.path().join("config")).unwrap();
        assert!(patch.apply(&[select("config/new", false)]).is_err());
        assert!(!outside.path().join("new").exists());
    }

    #[test]
    fn shared_new_parents_and_cancel_cleanup() {
        let root = tempfile::tempdir().unwrap();
        let patch = prepare_at(&root, &[("config/a", b"a"), ("config/b", b"b")]).unwrap();
        let workspace = patch._workspace.path().to_owned();
        drop(patch);
        assert!(!workspace.exists());
        assert!(!root.path().join("config").exists());
        let patch = prepare_at(&root, &[("config/a", b"a"), ("config/b", b"b")]).unwrap();
        assert_eq!(patch.apply(&[select("config/a", false), select("config/b", false)]).unwrap().applied.len(), 2);
    }

    #[test]
    fn bounded_archive_entry_file_and_expansion_limits() {
        let root = tempfile::tempdir().unwrap();
        let bytes = zip(&[("a", b"12345"), ("b", b"67890")]).into_inner();
        for limits in [
            Limits { max_archive_bytes: 1, ..Limits::default() },
            Limits { max_entries: 1, ..Limits::default() },
            Limits { max_file_bytes: 4, ..Limits::default() },
            Limits { max_uncompressed_bytes: 9, ..Limits::default() },
        ] {
            assert!(matches!(prepare(File::open(root.path()).unwrap(), root.path(), &metadata(&root), Cursor::new(&bytes), limits), Err(Error::LimitExceeded)));
        }
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn protected_directories_and_launch_paths_reject_the_entire_archive() {
        let root = tempfile::tempdir().unwrap();
        for path in [".mcs/", "mods/mcs-bridge-companion.jar/", "world/", "libraries/", "server.properties/", "launch/"] {
            let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
            writer.start_file("safe.txt", SimpleFileOptions::default()).unwrap();
            writer.write_all(b"not installed").unwrap();
            writer.add_directory(path, SimpleFileOptions::default()).unwrap();
            assert!(matches!(prepare(File::open(root.path()).unwrap(), root.path(), &metadata(&root), writer.finish().unwrap(), Limits::default()), Err(Error::Protected)), "{path}");
            assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
        }
        assert!(matches!(prepare_at(&root, &[("launch/server.jar", b"bad")]), Err(Error::Protected)));
        let mut meta = metadata(&root);
        meta.launch_spec.jvm_args = vec!["@arguments/run.txt".into(), "--module-path".into(), "runtime:loader/deps".into(), "-javaagent:agent.jar=option".into(), "--patch-module".into(), "m=patches/module.jar".into()];
        for path in ["arguments/run.txt", "runtime/new.jar", "loader/deps/a.jar", "agent.jar", "patches/module.jar"] {
            assert!(matches!(prepare(File::open(root.path()).unwrap(), root.path(), &meta, zip(&[(path, b"bad")]), Limits::default()), Err(Error::Protected)), "{path}");
        }
    }

    #[test]
    fn workspace_is_created_only_in_the_supplied_data_tree_and_cleans_on_error() {
        let data = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let patch = prepare(File::open(root.path()).unwrap(), data.path(), &metadata(&root), zip(&[("a", b"ok")]), Limits::default()).unwrap();
        let workspace = fs::canonicalize(patch._workspace.path()).unwrap();
        assert!(workspace.starts_with(data.path()));
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
        drop(patch);
        assert!(!workspace.exists());
        assert_eq!(fs::read_dir(data.path()).unwrap().count(), 0);
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), data.path().join("link")).unwrap();
        assert!(matches!(prepare(File::open(root.path()).unwrap(), &data.path().join("link"), &metadata(&root), zip(&[("a", b"no")]), Limits::default()), Err(Error::UnsafePath)));
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn readonly_directory_entries_fail_before_review() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("readonly-dir")).unwrap();
        fs::set_permissions(root.path().join("readonly-dir"), fs::Permissions::from_mode(0o555)).unwrap();
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer.add_directory("readonly-dir/", SimpleFileOptions::default()).unwrap();
        writer.start_file("safe", SimpleFileOptions::default()).unwrap();
        assert!(matches!(prepare(File::open(root.path()).unwrap(), root.path(), &metadata(&root), writer.finish().unwrap(), Limits::default()), Err(Error::Protected)));
        assert!(!root.path().join("safe").exists());
        fs::set_permissions(root.path().join("readonly-dir"), fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn central_duplicate_records_and_false_entry_counts_are_rejected_before_zip_allocation() {
        let root = tempfile::tempdir().unwrap();
        let original = zip(&[("a", b"a"), ("b", b"b")]).into_inner();
        let mut duplicate = original.clone();
        let records: Vec<_> = duplicate.windows(4).enumerate().filter_map(|(i, bytes)| (bytes == b"PK\x01\x02").then_some(i)).collect();
        assert_eq!(records.len(), 2);
        duplicate[records[1] + 46] = b'a';
        assert!(matches!(prepare(File::open(root.path()).unwrap(), root.path(), &metadata(&root), Cursor::new(duplicate), Limits::default()), Err(Error::InvalidArchive(_))));
        let mut too_many = original;
        let end = too_many.len() - 22;
        too_many[end + 8..end + 10].copy_from_slice(&5000u16.to_le_bytes());
        too_many[end + 10..end + 12].copy_from_slice(&5000u16.to_le_bytes());
        assert!(matches!(archive_paths(&mut Cursor::new(too_many), Limits::default()), Err(Error::LimitExceeded)));
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn failed_copy_cleans_private_workspace_and_new_empty_parents() {
        let root = tempfile::tempdir().unwrap();
        let patch = prepare_at(&root, &[("config/nested/new", b"new")]).unwrap();
        let workspace = patch._workspace.path().to_owned();
        fs::remove_file(&patch.entries[0].staged).unwrap();
        let failure = patch.apply(&[select("config/nested/new", false)]).unwrap_err();
        assert!(matches!(failure.error, Error::Io(_)));
        assert!(failure.applied.is_empty());
        assert!(!workspace.exists());
        assert!(!root.path().join("config").exists());
    }

    #[test]
    fn zip_symlink_entries_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer.add_symlink("link", "../outside", SimpleFileOptions::default()).unwrap();
        assert!(matches!(prepare(File::open(root.path()).unwrap(), root.path(), &metadata(&root), writer.finish().unwrap(), Limits::default()), Err(Error::InvalidArchive(_))));
    }
}
