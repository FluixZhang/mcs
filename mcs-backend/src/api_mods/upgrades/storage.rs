//! The most recent workflow is atomically replaced. Its retained artifacts are
//! always under a pinned, incarnation-local directory, never a supplied path.
use crate::instance::paths::{operation_dir, OPERATION_LATEST};
use super::*;
use crate::mod_operations::storage::Directory;
use std::os::unix::fs::OpenOptionsExt;
use std::{io, os::fd::AsRawFd};
const CAP: usize = 4 * 1024 * 1024;
pub(super) fn load(root: &File, id: &str) -> Result<Option<Record>, AppError> {
    let dir = Directory::operation_with_root(root, operation_dir::UPGRADE, false).map_err(ioerr)?;
    let row = dir
        .map(|d| d.read::<Record>(OPERATION_LATEST, CAP as u64))
        .transpose()
        .map_err(ioerr)?
        .flatten();
    if let Some(r) = &row {
        let expected =
            crate::application::Operation::new(id, "upgrade", &r.view.id, "mod_upgrade", "").id;
        if r.view.instance_id != id
            || !valid_id(&r.view.id)
            || r.view.unified_operation_id != expected
        {
            return Err(AppError::Conflict("升级记录不属于此实例".into()));
        }
    }
    Ok(row)
}
pub(super) fn save(root: &File, r: &Record) -> Result<(), AppError> {
    directory(root)?.write(OPERATION_LATEST, r, CAP).map_err(ioerr)
}
fn directory(root: &File) -> Result<Directory, AppError> {
    Directory::operation_with_root(root, operation_dir::UPGRADE, true)
        .map_err(ioerr)?
        .ok_or(AppError::Unavailable)
}
fn valid_id(id: &str) -> bool {
    id.starts_with("modupgrade-") && crate::application::model::valid_scan_log_id(id)
}
fn ioerr(e: io::Error) -> AppError {
    tracing::warn!(error=%e,"upgrade storage");
    AppError::Unavailable
}
pub(super) struct Spool {
    _fd: File,
    pub path: std::path::PathBuf,
}
pub(super) fn spool(root: &File, id: &str, create: bool) -> Result<Spool, AppError> {
    if !valid_id(id) {
        return Err(AppError::Unavailable);
    }
    let dir = directory(root)?;
    let name = dir.path().join(id);
    if create {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&name)
            .map_err(ioerr)?;
    }
    let fd = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(name)
        .map_err(ioerr)?;
    let path = format!("/proc/self/fd/{}", fd.as_raw_fd()).into();
    Ok(Spool { _fd: fd, path })
}
pub(super) fn cleanup(root: &File, id: &str) -> Result<(), AppError> {
    if !valid_id(id) {
        return Err(AppError::Unavailable);
    }
    let dir = directory(root)?;
    let p = dir.path().join(id);
    match std::fs::remove_dir_all(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ioerr(e)),
    }
}
pub(super) fn digest(path: &std::path::Path) -> Result<String, AppError> {
    use sha2::{Digest, Sha512};
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(ioerr)?;
    crate::instance::manager::require_single_link_regular(&f).map_err(ioerr)?;
    if f.metadata().map_err(ioerr)?.len() > crate::api_mods::additions::MAX_SINGLE_FILE_BYTES {
        return Err(AppError::Conflict("候选文件过大".into()));
    }
    use std::io::Read;
    let limit = crate::api_mods::additions::MAX_SINGLE_FILE_BYTES;
    let mut h = Sha512::new();
    if std::io::copy(&mut f.take(limit + 1), &mut h).map_err(ioerr)? > limit {
        return Err(conflict("候选文件超过大小限制"));
    }
    Ok(format!("{:x}", h.finalize()))
}
