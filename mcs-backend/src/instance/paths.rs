//! Fixed, single-component names in an instance's private control tree.
//! Descriptor-based callers must still open and validate each component.

use super::manager::open_relative;
use std::{ffi::CString, fs::File, io, os::fd::AsRawFd};

pub const MCS_META_DIR: &str = ".mcs";
pub const MOD_PROVIDER_HINTS_FILE: &str = "mod-provider-hints.json";
pub(crate) const MOD_STATE: &str = "mods-state.json";
pub(crate) const MOD_ADDITIONS: &str = "mod-additions";
pub(crate) const ADDITIONS_STAGING: &str = "staging";
pub(crate) const MOD_METADATA: &str = "mod-metadata";
pub(crate) const MOD_DIAGNOSTICS: &str = "mod-diagnostics";
pub(crate) const MOD_OPERATIONS: &str = "mod-operations";
/// Shared by the upgrade workflow and the lifecycle admission check.
pub(crate) const UPGRADE_LATEST: &str = "upgrade-latest.json";

pub(crate) fn validate_component_name(name: &str) -> io::Result<()> {
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return Err(io::Error::other("非法或跨路径文件名"));
    }
    Ok(())
}

pub(crate) fn open_or_create_child_dir(parent: &File, name: &str, create: bool) -> io::Result<Option<File>> {
    validate_component_name(name)?;
    let cname = CString::new(name).map_err(io::Error::other)?;
    if create {
        let ret = unsafe { libc::mkdirat(parent.as_raw_fd(), cname.as_ptr(), 0o700) };
        if ret != 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(err);
            }
        }
    }
    match open_relative(
        parent,
        name.as_ref(),
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
    ) {
        Ok(f) => {
            if create && unsafe { libc::fchmod(f.as_raw_fd(), 0o700) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Some(f))
        }
        Err(e) if !create && e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(crate) fn open_additions(root: &File, create: bool) -> io::Result<Option<File>> {
    let Some(mcs) = open_or_create_child_dir(root, MCS_META_DIR, create)? else { return Ok(None) };
    open_or_create_child_dir(&mcs, MOD_ADDITIONS, create)
}

pub(crate) fn open_additions_staging(root: &File, create: bool) -> io::Result<Option<File>> {
    let Some(additions) = open_additions(root, create)? else { return Ok(None) };
    open_or_create_child_dir(&additions, ADDITIONS_STAGING, create)
}
