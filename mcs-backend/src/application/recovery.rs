//! Recovery never signals a PID loaded from disk. Uncertain runs are quarantined.
use super::AppError;
use std::path::Path;

/// Runtime-specific recovery evidence, injectable by embedded applications/tests.
/// Production must never supply an inspector that assumes an uncertain PID is safe.
pub trait ProcessInspector: Send + Sync {
    fn ensure_stopped(&self, directory: &Path) -> Result<(), AppError>;
    fn identity(&self, pid: u32) -> Option<String>;
}

#[derive(Default)]
pub struct LinuxProcessInspector;
impl ProcessInspector for LinuxProcessInspector {
    fn ensure_stopped(&self, directory: &Path) -> Result<(), AppError> { ensure_no_process(directory) }
    fn identity(&self, pid: u32) -> Option<String> { process_identity(pid) }
}
pub(super) fn process_identity(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name may contain spaces and parentheses; fields after its last ')'.
    let fields: Vec<_> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    let start = fields.get(19)?; // field 22, after removing pid and comm
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(format!("{}:{pid}:{start}", boot.trim()))
}

/// This service exclusively owns registered instance trees. Detect even an
/// unrecorded child in the spawn/persist crash window by its working directory.
/// Permission failures for processes owned by our UID fail closed.
pub(super) fn ensure_no_process(directory: &Path) -> Result<(), AppError> {
    use std::os::unix::fs::MetadataExt;
    let uid = std::fs::metadata("/proc/self").map_err(|_| AppError::Unavailable)?.uid();
    let entries = std::fs::read_dir("/proc").map_err(|_| AppError::Unavailable)?;
    for entry in entries {
        let entry = entry.map_err(|_| AppError::Unavailable)?;
        if entry.file_name().to_string_lossy().parse::<u32>().is_err() { continue; }
        let owner = match std::fs::metadata(entry.path()) { Ok(meta) => meta.uid(), Err(_) => continue };
        let cwd = match std::fs::read_link(entry.path().join("cwd")) {
            Ok(cwd) => cwd,
            Err(error) if owner == uid && error.kind() == std::io::ErrorKind::PermissionDenied => return Err(AppError::Unavailable),
            Err(_) => continue, // a vanished process, zombie or another security domain
        };
        if cwd == directory || cwd.starts_with(directory) {
            return Err(AppError::Conflict("An existing process is using the instance directory; stop it outside MCS before recovery".into()));
        }
    }
    Ok(())
}
