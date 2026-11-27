use super::ModpackInstanceManager;
use crate::instance::types::*;
use std::path::{Path, PathBuf};

pub(super) const PROCESS_LOG_LIMIT: u64 = 4 * 1024 * 1024;

// Every component is opened relative to a pinned directory descriptor. Never
// canonicalize-then-open: an untrusted instance tree may change between syscalls.
pub(crate) fn open_directory_nofollow(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let absolute = std::path::absolute(path)?;
    let mut dir = std::fs::File::open("/")?;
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

pub(crate) fn open_relative(
    dir: &std::fs::File,
    name: &std::ffi::OsStr,
    flags: i32,
) -> std::io::Result<std::fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    if name.as_bytes().contains(&b'/') || name == "." || name == ".." {
        return Err(std::io::Error::other("Expected one safe path component"));
    }
    let name = std::ffi::CString::new(name.as_bytes())?;
    // SAFETY: dir is live and name is NUL-terminated. The returned fd has one owner.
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
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

pub(crate) fn require_single_link_regular(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(std::io::Error::other(
            "Expected a single-link regular file",
        ));
    }
    Ok(())
}

/// Maximum number of per-run log files retained for one instance.
pub const RUN_LOG_RETENTION: usize = 50;
/// Subdirectory (under `.mcs`) that holds one file per supervised run.
const RUN_LOG_SUBDIR: &str = "runs";

/// One per-run process log, as reported to the console and the logs API.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RunLogInfo {
    /// Filesystem-safe, sortable id derived from the spawn instant.
    pub id: String,
    /// Spawn instant in epoch milliseconds (the numeric prefix of `id`).
    pub started_at_ms: u64,
    /// Current size of the run log on disk.
    pub size_bytes: u64,
    /// Whether this is the run the manager is currently supervising.
    pub current: bool,
}

impl ModpackInstanceManager {
    /// Supervisor identity, independent of the state of the file on disk.
    pub(crate) async fn active_run_log_id(&self, id: &str) -> Option<String> {
        self.current_run_logs.read().await.get(id).cloned()
    }

    /// The run log the manager is currently supervising for `id`, if any. A
    /// stopped instance has no current run, even though its last log remains.
    pub async fn current_run_log(&self, id: &str) -> Option<RunLogInfo> {
        let instance_dir = self.instances.read().await.get(id)?.instance_dir.clone();
        let log_id = self.current_run_logs.read().await.get(id)?.clone();
        let runs = verified_runs_dir(&instance_dir).ok().flatten()?;
        let path = runs.join(format!("{log_id}.log"));
        if !is_regular_file(&path) {
            return None;
        }
        let size_bytes = std::fs::symlink_metadata(&path).ok()?.len();
        Some(RunLogInfo {
            started_at_ms: run_log_started_at_ms(&log_id),
            current: true,
            id: log_id,
            size_bytes,
        })
    }

    /// Every retained run log for `id`, newest first, with the current run
    /// marked. Unknown instances are NotFound.
    pub async fn list_run_logs(&self, id: &str) -> Result<Vec<RunLogInfo>, InstanceError> {
        let instance_dir = {
            let instances = self.instances.read().await;
            instances
                .get(id)
                .map(|inst| inst.instance_dir.clone())
                .ok_or_else(|| InstanceError::NotFound(id.to_string()))?
        };
        let current = self.current_run_logs.read().await.get(id).cloned();
        Ok(scan_run_logs(&instance_dir, current.as_deref()))
    }
}

/// Whether `id` is a plain `<digits>` or `<digits>-<n>` run log id. Anything
/// containing a path separator, a dot or other bytes is rejected, so an id can
/// never escape `.mcs/runs`.
pub fn valid_run_log_id(id: &str) -> bool {
    let mut parts = id.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    if first.is_empty() || !first.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    match parts.next() {
        None => true,
        Some(suffix) => {
            !suffix.is_empty()
                && suffix.bytes().all(|byte| byte.is_ascii_digit())
                && parts.next().is_none()
        }
    }
}

/// The numeric spawn instant encoded in a run log id.
fn run_log_started_at_ms(id: &str) -> u64 {
    id.split('-')
        .next()
        .and_then(|prefix| prefix.parse().ok())
        .unwrap_or(0)
}

/// Strip the `.log` suffix and return the id only when it is a valid run id.
fn run_log_id_from_name(name: &str) -> Option<String> {
    let id = name.strip_suffix(".log")?;
    valid_run_log_id(id).then(|| id.to_string())
}

/// Resolve `<instance_dir>/.mcs/runs` only when both `.mcs` and `runs` are real
/// directories, never symlinks. `Ok(None)` means it does not exist yet.
fn verified_runs_dir(instance_dir: &Path) -> std::io::Result<Option<PathBuf>> {
    let logs = instance_dir.join(".mcs");
    match std::fs::symlink_metadata(&logs) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        Ok(_) => return Err(std::io::Error::other(".mcs is not a real directory")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let runs = logs.join(RUN_LOG_SUBDIR);
    match std::fs::symlink_metadata(&runs) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => Ok(Some(runs)),
        Ok(_) => Err(std::io::Error::other("runs is not a real directory")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// True only for a single-link regular file (never a symlink, directory or FIFO).
fn is_regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|meta| meta.is_file() && !meta.file_type().is_symlink())
        .unwrap_or(false)
}

/// Every per-run log inside `.mcs/runs`, newest first. `current_id` marks the
/// active run. Non-regular entries and unknown names are skipped, never opened.
pub fn scan_run_logs(instance_dir: &Path, current_id: Option<&str>) -> Vec<RunLogInfo> {
    let Ok(Some(runs)) = verified_runs_dir(instance_dir) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&runs) else {
        return Vec::new();
    };
    let mut logs: Vec<RunLogInfo> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let id = run_log_id_from_name(name.to_str()?)?;
            let path = runs.join(format!("{id}.log"));
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if !meta.is_file() || meta.file_type().is_symlink() {
                return None;
            }
            Some(RunLogInfo {
                started_at_ms: run_log_started_at_ms(&id),
                current: current_id == Some(id.as_str()),
                id,
                size_bytes: meta.len(),
            })
        })
        .collect();
    logs.sort_by(|left, right| {
        right
            .started_at_ms
            .cmp(&left.started_at_ms)
            .then_with(|| right.id.cmp(&left.id))
    });
    logs
}

/// Delete all but the newest `keep` run logs. Only regular files are ever
/// removed; directories, symlinks and unknown names are left untouched.
pub(super) fn prune_run_logs(instance_dir: &Path, keep: usize) {
    let Ok(Some(runs)) = verified_runs_dir(instance_dir) else {
        return;
    };
    // `scan_run_logs` is newest-first: keep the first `keep` and delete the rest.
    let logs = scan_run_logs(instance_dir, None);
    for log in logs.into_iter().skip(keep) {
        for name in [format!("{}.log", log.id), format!("{}.log.1", log.id)] {
            let path = runs.join(name);
            if is_regular_file(&path) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

pub(super) struct ProcessLog {
    runs: std::fs::File,
    file: std::fs::File,
    log_id: String,
    size: u64,
}

impl ProcessLog {
    pub(super) fn log_id(&self) -> &str {
        &self.log_id
    }

    pub(super) fn file_name(&self) -> String {
        format!("{}.log", self.log_id)
    }

    /// Remove the not-yet-used file after a failed spawn.
    pub(super) fn discard(&self) {
        use std::os::fd::AsRawFd;
        if let Ok(name) = std::ffi::CString::new(self.file_name()) {
            // SAFETY: the descriptor and NUL-terminated name are live.
            let _ = unsafe { libc::unlinkat(self.runs.as_raw_fd(), name.as_ptr(), 0) };
        }
    }

    fn rotate(&mut self) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        let fd = self.runs.as_raw_fd();
        let current = std::ffi::CString::new(self.file_name())?;
        let rotated = std::ffi::CString::new(format!("{}.log.1", self.log_id))?;
        // unlink/rename operate on directory entries, never dereference their targets.
        // SAFETY: descriptor and both constant C strings remain live for each call.
        if unsafe { libc::unlinkat(fd, rotated.as_ptr(), 0) } < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::NotFound {
                return Err(error);
            }
        }
        if unsafe { libc::renameat(fd, current.as_ptr(), fd, rotated.as_ptr()) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // Exclusive creation makes a concurrent replacement fail closed, not truncate
        // or append to a substituted symlink/hard link/FIFO.
        self.file = open_relative(
            &self.runs,
            std::ffi::OsStr::new(&self.file_name()),
            libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_EXCL,
        )?;
        require_single_link_regular(&self.file)?;
        self.size = 0;
        Ok(())
    }

    pub(super) fn append(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        require_single_link_regular(&self.file)?;
        if self.size + bytes.len() as u64 > PROCESS_LOG_LIMIT {
            self.rotate()?;
        }
        self.file.write_all(bytes)?;
        self.size += bytes.len() as u64;
        Ok(())
    }
}

pub(super) fn open_process_log(directory: &std::path::Path) -> std::io::Result<ProcessLog> {
    use std::os::fd::AsRawFd;
    let root = open_directory_nofollow(directory)?;
    // SAFETY: the descriptor is live and the name is a constant C string.
    if unsafe { libc::mkdirat(root.as_raw_fd(), c".mcs".as_ptr(), 0o700) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    let logs = open_relative(
        &root,
        std::ffi::OsStr::new(".mcs"),
        libc::O_RDONLY | libc::O_DIRECTORY,
    )?;
    // SAFETY: the descriptor is live and the name is a constant C string.
    if unsafe { libc::mkdirat(logs.as_raw_fd(), c"runs".as_ptr(), 0o700) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    let runs = open_relative(
        &logs,
        std::ffi::OsStr::new("runs"),
        libc::O_RDONLY | libc::O_DIRECTORY,
    )?;
    // A fresh file per run: the id is the spawn instant in epoch milliseconds,
    // with a `-N` suffix when two runs share the same millisecond.
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut file = None;
    let mut log_id = String::new();
    for attempt in 1..=1000u32 {
        let candidate = if attempt == 1 {
            base.to_string()
        } else {
            format!("{base}-{attempt}")
        };
        let name = format!("{candidate}.log");
        match open_relative(
            &runs,
            std::ffi::OsStr::new(&name),
            libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_EXCL,
        ) {
            Ok(opened) => {
                log_id = candidate;
                file = Some(opened);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    let file =
        file.ok_or_else(|| std::io::Error::other("Could not allocate a unique run log id"))?;
    require_single_link_regular(&file)?;
    Ok(ProcessLog {
        runs,
        file,
        log_id,
        size: 0,
    })
}

pub(super) fn process_exit_description(
    status: &std::io::Result<std::process::ExitStatus>,
    requested: bool,
) -> String {
    let detail = match status {
        Err(error) => return format!("无法读取服务端进程退出状态：{error}"),
        Ok(status) => {
            if let Some(code) = status.code() {
                format!("退出码 {code}")
            } else {
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    format!(
                        "终止信号 {}；仅凭信号不能判定是否内存不足",
                        status.signal().unwrap_or(0)
                    )
                }
                #[cfg(not(unix))]
                {
                    status.to_string()
                }
            }
        }
    };
    if requested {
        format!("已按停止请求结束服务端进程（{detail}）。")
    } else if status.as_ref().is_ok_and(|s| s.success()) {
        format!("服务端进程正常退出（{detail}）。")
    } else {
        format!("服务端进程异常退出（{detail}）。请查看本次运行日志中的错误及异常堆栈。")
    }
}

pub(super) async fn capture_process_log(
    mut stdout: tokio::process::ChildStdout,
    mut stderr: tokio::process::ChildStderr,
    mut log: ProcessLog,
) -> std::io::Result<ProcessLog> {
    use tokio::io::AsyncReadExt;
    let mut out = [0u8; 8192];
    let mut err = [0u8; 8192];
    let (mut out_open, mut err_open) = (true, true);
    while out_open || err_open {
        let bytes = tokio::select! {
            result = stdout.read(&mut out), if out_open => {
                let count = result?;
                if count == 0 { out_open = false; continue; }
                &out[..count]
            }
            result = stderr.read(&mut err), if err_open => {
                let count = result?;
                if count == 0 { err_open = false; continue; }
                &err[..count]
            }
        };
        log.append(bytes)?;
    }
    Ok(log)
}
