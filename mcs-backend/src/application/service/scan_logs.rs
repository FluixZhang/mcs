use super::Application;
use crate::application::AppError;
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

impl Application {
    /// Create `<instance>/.mcs/operations/<category>/<scan_id>.log` (mode 0600 inside a
    /// 0700 directory) and write a header. Exclusive: an existing scan id is an
    /// error, never a truncation, so a completed log can never be clobbered.
    pub async fn begin_scan_log(
        &self,
        instance_id: &str,
        scan_id: &str,
        header: &str,
    ) -> Result<(), AppError> {
        let dir = self.scan_log_instance_dir(instance_id, scan_id).await?;
        let scan_id = scan_id.to_owned();
        let header = header.to_owned();
        run_scan_log_fs(move || begin_scan_log_file(&dir, &scan_id, &header)).await
    }

    /// Append (creating if needed) lines to a scan log, enforcing
    /// [`crate::application::model::SCAN_LOG_LIMIT`].
    pub async fn append_scan_log(
        &self,
        instance_id: &str,
        scan_id: &str,
        lines: &[String],
    ) -> Result<(), AppError> {
        let dir = self.scan_log_instance_dir(instance_id, scan_id).await?;
        let scan_id = scan_id.to_owned();
        let payload = encode_scan_log_lines(lines);
        run_scan_log_fs(move || append_scan_log_file(&dir, &scan_id, &payload)).await
    }

    /// Terminal write: append the footer, flush it durably, and prune retention.
    pub async fn finish_scan_log(
        &self,
        instance_id: &str,
        scan_id: &str,
        lines: &[String],
    ) -> Result<(), AppError> {
        let dir = self.scan_log_instance_dir(instance_id, scan_id).await?;
        let scan_id = scan_id.to_owned();
        let payload = encode_scan_log_lines(lines);
        run_scan_log_fs(move || {
            append_scan_log_file(&dir, &scan_id, &payload)?;
            prune_scan_logs(&dir, crate::application::model::SCAN_LOG_RETENTION);
            Ok(())
        })
        .await
    }

    /// Resolve and validate the instance directory that scopes scan logs, and
    /// reject a malformed scan id before it ever forms a path.
    async fn scan_log_instance_dir(
        &self,
        instance_id: &str,
        scan_id: &str,
    ) -> Result<PathBuf, AppError> {
        if !crate::application::model::valid_scan_log_id(scan_id) {
            return Err(AppError::Invalid("Invalid scan log id".into()));
        }
        let instance = self.store.get_instance(instance_id).await?;
        Ok(instance.metadata.instance_dir)
    }
}

// ---------------------------------------------------------------------------
// Durable scan-log filesystem helpers
//
// These mirror the supervisor's run-log safety rules: every component is opened
// with `O_NOFOLLOW`, only a single-link regular file is ever accepted, and the
// directory/file modes are 0700/0600. Nothing here follows a symlink and no
// scan id may contain a path byte (validated by the caller).
// ---------------------------------------------------------------------------

/// Run one blocking scan-log filesystem operation off the async executor,
/// mapping a panic or I/O error to `Unavailable` (never a fabricated success).
async fn run_scan_log_fs<F>(work: F) -> Result<(), AppError>
where
    F: FnOnce() -> std::io::Result<()> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| {
            tracing::error!(%error, "Scan log task failed to join");
            AppError::Unavailable
        })?
        .map_err(|error| {
            tracing::error!(%error, "Scan log filesystem operation failed");
            AppError::Unavailable
        })
}

fn encode_scan_log_lines(lines: &[String]) -> Vec<u8> {
    let mut buffer = Vec::new();
    for line in lines {
        buffer.extend_from_slice(line.as_bytes());
        buffer.push(b'\n');
    }
    buffer
}

fn open_relative(dir: &File, name: &OsStr, flags: i32) -> std::io::Result<File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    if name.as_bytes().contains(&b'/') || name == "." || name == ".." {
        return Err(std::io::Error::other("Expected one safe path component"));
    }
    let name = CString::new(name.as_bytes())?;
    // SAFETY: `dir` is live and `name` is NUL-terminated; the fd has one owner.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Open a directory by walking every component with `O_NOFOLLOW` so no symlink
/// anywhere in the path can redirect the open.
fn open_dir_nofollow(path: &Path) -> std::io::Result<File> {
    let absolute = std::path::absolute(path)?;
    let mut dir = File::open("/")?;
    for component in absolute.components() {
        match component {
            std::path::Component::RootDir | std::path::Component::CurDir => (),
            std::path::Component::Normal(name) => {
                dir = open_relative(&dir, name, libc::O_RDONLY | libc::O_DIRECTORY)?;
            }
            _ => return Err(std::io::Error::other("Unsafe directory component")),
        }
    }
    Ok(dir)
}

fn require_single_link_regular(file: &File) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(std::io::Error::other(
            "Expected a single-link regular file",
        ));
    }
    Ok(())
}

fn ensure_child_dir(parent: &File, name: &str) -> std::io::Result<File> {
    use std::os::fd::AsRawFd;
    let cname = CString::new(name)?;
    // SAFETY: `parent` is live and `cname` is NUL-terminated.
    if unsafe { libc::mkdirat(parent.as_raw_fd(), cname.as_ptr(), 0o700) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    open_relative(parent, OsStr::new(name), libc::O_RDONLY | libc::O_DIRECTORY)
}

/// Create (if absent) `<instance>/.mcs/operations/<category>` with mode 0700
/// and return an open directory descriptor. A symlinked component is refused.
fn ensure_scan_log_dir(instance_dir: &Path, scan_id: &str) -> std::io::Result<File> {
    let root = open_dir_nofollow(instance_dir)?;
    let mcs = ensure_child_dir(&root, crate::application::model::SCAN_LOG_DIR)?;
    let ops = ensure_child_dir(&mcs, crate::application::model::OPERATIONS_SUBDIR)?;
    let category = crate::application::model::operation_log_subdir(scan_id);
    ensure_child_dir(&ops, category)
}

fn begin_scan_log_file(instance_dir: &Path, scan_id: &str, header: &str) -> std::io::Result<()> {
    let logs = ensure_scan_log_dir(instance_dir, scan_id)?;
    let name = format!("{scan_id}.log");
    let mut file = open_relative(
        &logs,
        OsStr::new(&name),
        libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_EXCL,
    )?;
    require_single_link_regular(&file)?;
    file.write_all(header.as_bytes())?;
    file.flush()?;
    Ok(())
}

fn append_scan_log_file(instance_dir: &Path, scan_id: &str, payload: &[u8]) -> std::io::Result<()> {
    let logs = ensure_scan_log_dir(instance_dir, scan_id)?;
    let name = format!("{scan_id}.log");
    let mut file = open_relative(
        &logs,
        OsStr::new(&name),
        libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT,
    )?;
    require_single_link_regular(&file)?;
    let limit = crate::application::model::SCAN_LOG_LIMIT;
    let len = file.metadata()?.len();
    if len >= limit {
        return Ok(());
    }
    let remaining = (limit - len) as usize;
    let marker = b"\n[... scan log truncated at limit ...]\n";
    if payload.len() <= remaining {
        file.write_all(payload)?;
    } else if remaining > marker.len() + 1 {
        let take = remaining - marker.len();
        file.write_all(&payload[..take])?;
        file.write_all(marker)?;
    } else {
        file.write_all(&payload[..remaining])?;
    }
    file.flush()?;
    Ok(())
}

/// Order two scan ids by the epoch-millis and counter `new_id` encodes.
fn scan_log_order(id: &str) -> (u64, u64) {
    let mut parts = id.split('-');
    let _prefix = parts.next();
    let started = parts.next().and_then(|value| value.parse().ok()).unwrap_or(0);
    let counter = parts.next().and_then(|value| value.parse().ok()).unwrap_or(0);
    (started, counter)
}

/// Delete all but the newest `keep` operation logs across `.mcs/operations/*/`.
/// Only single-link regular `.log` files with valid IDs are ever removed;
/// directories, symlinks, JSON records and unknown names are left untouched.
fn prune_scan_logs(instance_dir: &Path, keep: usize) {
    use std::os::fd::AsRawFd;
    let Ok(root) = open_dir_nofollow(instance_dir) else {
        return;
    };
    let Ok(mcs) = open_relative(
        &root,
        OsStr::new(crate::application::model::SCAN_LOG_DIR),
        libc::O_RDONLY | libc::O_DIRECTORY,
    ) else {
        return;
    };
    let Ok(ops) = open_relative(
        &mcs,
        OsStr::new(crate::application::model::OPERATIONS_SUBDIR),
        libc::O_RDONLY | libc::O_DIRECTORY,
    ) else {
        return;
    };
    let mut subdirs: Vec<(&'static str, File)> = Vec::new();
    let mut logs: Vec<(u64, u64, usize, String)> = Vec::new();
    for &category in crate::instance::paths::operation_dir::ALL {
        let Ok(dir) = open_relative(
            &ops,
            OsStr::new(category),
            libc::O_RDONLY | libc::O_DIRECTORY,
        ) else {
            continue;
        };
        let dir_path = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
        let Ok(entries) = std::fs::read_dir(&dir_path) else {
            continue;
        };
        let idx = subdirs.len();
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_file() || file_type.is_symlink() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Some(id) = name.strip_suffix(".log") else {
                continue;
            };
            if !crate::application::model::valid_scan_log_id(id) {
                continue;
            }
            let (started, counter) = scan_log_order(id);
            logs.push((started, counter, idx, name));
        }
        subdirs.push((category, dir));
    }
    logs.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
    for (_, _, idx, name) in logs.into_iter().skip(keep) {
        let (_, ref dir) = subdirs[idx];
        if let Ok(file) = open_relative(dir, OsStr::new(&name), libc::O_RDONLY) {
            if require_single_link_regular(&file).is_ok() {
                if let Ok(cname) = CString::new(name) {
                    unsafe {
                        libc::unlinkat(dir.as_raw_fd(), cname.as_ptr(), 0);
                    }
                }
            }
        }
    }
}
