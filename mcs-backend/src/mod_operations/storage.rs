//! Pinned instance-local operation/metadata directories; no archive-controlled
//! symlink is followed and atomic JSON publication never writes through a link.
use crate::instance::paths::{
    open_or_create_child_dir, operation_dir, DIAGNOSTIC_REPORT, MCS_META_DIR, MOD_METADATA,
    OPERATIONS_DIR,
};
#[cfg(test)]
use crate::instance::paths::OPERATION_LATEST;
use crate::instance::manager::{open_directory_nofollow, open_relative, require_single_link_regular};
use serde::{de::DeserializeOwned, Serialize};
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) struct Directory { file: File }

impl Directory {
    pub fn instance(root: &Path, name: &str, create: bool) -> io::Result<Option<Self>> {
        Self::instance_with_root(&open_directory_nofollow(root)?, name, create)
    }

    pub fn instance_with_root(root: &File, name: &str, create: bool) -> io::Result<Option<Self>> {
        if name != MOD_METADATA {
            return Err(io::Error::other("invalid metadata directory"));
        }
        let Some(mcs) = open_or_create_child_dir(root, MCS_META_DIR, create)? else { return Ok(None); };
        Ok(open_or_create_child_dir(&mcs, name, create)?.map(|file| Self { file }))
    }

    pub fn operation(root: &Path, category: &str, create: bool) -> io::Result<Option<Self>> {
        Self::operation_with_root(&open_directory_nofollow(root)?, category, create)
    }

    pub fn operation_with_root(root: &File, category: &str, create: bool) -> io::Result<Option<Self>> {
        if !operation_dir::ALL.contains(&category) {
            return Err(io::Error::other("invalid operation directory"));
        }
        let Some(mcs) = open_or_create_child_dir(root, MCS_META_DIR, create)? else { return Ok(None); };
        let Some(ops) = open_or_create_child_dir(&mcs, OPERATIONS_DIR, create)? else { return Ok(None); };
        Ok(open_or_create_child_dir(&ops, category, create)?.map(|file| Self { file }))
    }

    /// Keep this directory handle alive for the entire lifetime of any SQLite
    /// or asset service using this path, including awaited blocking writes.
    pub fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.file.as_raw_fd()))
    }

    pub fn check_regular_if_present(&self, name: &str) -> io::Result<()> {
        validate_name(name)?;
        match open_relative(&self.file, name.as_ref(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW) {
            Ok(file) => require_single_link_regular(&file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub fn read<T: DeserializeOwned>(&self, name: &str, cap: u64) -> io::Result<Option<T>> {
        validate_name(name)?;
        let file = match open_relative(&self.file, name.as_ref(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        require_single_link_regular(&file)?;
        if file.metadata()?.len() > cap { return Err(io::Error::other("metadata file exceeds limit")); }
        let mut bytes = Vec::new();
        file.take(cap + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > cap { return Err(io::Error::other("metadata file exceeds limit")); }
        serde_json::from_slice(&bytes).map(Some).map_err(io::Error::other)
    }

    pub fn write<T: Serialize>(&self, name: &str, value: &T, cap: usize) -> io::Result<()> {
        validate_name(name)?;
        let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
        if bytes.len() > cap { return Err(io::Error::new(io::ErrorKind::FileTooLarge, "metadata file exceeds limit")); }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let temp = format!(".pending-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let mut file = open_relative(&self.file, temp.as_ref(), libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW)?;
        let result = (|| {
            require_single_link_regular(&file)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            rename(&self.file, &temp, name)?;
            self.file.sync_all()
        })();
        if result.is_err() {
            let temp = CString::new(temp).map_err(io::Error::other)?;
            unsafe { libc::unlinkat(self.file.as_raw_fd(), temp.as_ptr(), 0); }
        }
        result
    }

    pub fn prune_operations(&self, limit: usize, keep: &str) -> io::Result<()> {
        let mut files = Vec::new();
        for entry in std::fs::read_dir(self.path())? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".json") else { continue; };
            if !crate::application::model::valid_scan_log_id(id) || !entry.file_type()?.is_file() { continue; }
            let mut parts = id.split('-');
            parts.next();
            let started = parts.next().and_then(|value| value.parse::<u64>().ok()).unwrap_or(0);
            let counter = parts.next().and_then(|value| value.parse::<u64>().ok()).unwrap_or(0);
            files.push((started, counter, name));
        }
        files.sort();
        let remove = files.len().saturating_sub(limit.max(1));
        for (_, _, name) in files.into_iter().filter(|(_, _, name)| name != keep).take(remove) {
            let name = CString::new(name).map_err(io::Error::other)?;
            if unsafe { libc::unlinkat(self.file.as_raw_fd(), name.as_ptr(), 0) } != 0 { return Err(io::Error::last_os_error()); }
        }
        self.file.sync_all()
    }

    /// Remove only named metadata subtrees. Rename under the pinned `.mcs`
    /// descriptor first; recursive removal never follows a source symlink.
    pub fn clear(root: &Path, name: &str) -> io::Result<()> {
        if name != MOD_METADATA {
            return Err(io::Error::other("invalid metadata directory"));
        }
        let root = open_directory_nofollow(root)?;
        let Some(mcs) = open_or_create_child_dir(&root, MCS_META_DIR, false)? else { return Ok(()); };
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let trash = format!(".removed-{name}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        match rename(&mcs, name, &trash) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        }
        let path = PathBuf::from(format!("/proc/self/fd/{}", mcs.as_raw_fd())).join(&trash);
        let result = match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => std::fs::remove_dir_all(path),
            Ok(_) => std::fs::remove_file(path),
            Err(error) => Err(error),
        };
        // A failed cleanup stays explicitly named rather than looking like valid
        // metadata. Propagate the failure; never claim a complete cleanup.
        if let Err(error) = result {
            // Restore the remaining subtree so an explicit retry can finish its
            // cleanup instead of silently abandoning an unreachable trash tree.
            if let Err(restore) = rename(&mcs, &trash, name) {
                return Err(io::Error::other(format!("metadata cleanup failed: {error}; retained {trash}: {restore}")));
            }
            return Err(error);
        }
        mcs.sync_all()
    }

    /// Remove only the published diagnostic report under `.mcs/operations/diagnose/`,
    /// preserving operation logs and task history in the same directory.
    pub fn clear_diagnostic_report(root: &Path) -> io::Result<()> {
        let Some(dir) = Self::operation(root, operation_dir::DIAGNOSE, false)? else { return Ok(()); };
        let cname = CString::new(DIAGNOSTIC_REPORT).map_err(io::Error::other)?;
        if unsafe { libc::unlinkat(dir.file.as_raw_fd(), cname.as_ptr(), 0) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::NotFound {
                return Err(error);
            }
        }
        dir.file.sync_all()
    }
}

fn validate_name(name: &str) -> io::Result<()> {
    if name.is_empty() || name.starts_with('.') || name.contains(['/', '\\', '\0']) || name.contains("..") {
        Err(io::Error::other("invalid metadata file name"))
    } else { Ok(()) }
}

fn rename(parent: &File, from: &str, to: &str) -> io::Result<()> {
    let from = CString::new(from).map_err(io::Error::other)?;
    let to = CString::new(to).map_err(io::Error::other)?;
    if unsafe { libc::renameat(parent.as_raw_fd(), from.as_ptr(), parent.as_raw_fd(), to.as_ptr()) } == 0 { Ok(()) }
    else { Err(io::Error::last_os_error()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::os::unix::fs::symlink;

    #[test]
    fn read_only_absence_creates_nothing_and_json_is_atomic() {
        let root = tempfile::tempdir().unwrap();
        assert!(Directory::instance(root.path(), "mod-metadata", false).unwrap().is_none());
        assert!(!root.path().join(".mcs").exists());
        let dir = Directory::instance(root.path(), "mod-metadata", true).unwrap().unwrap();
        dir.write("owner.json", &json!({"id":"one"}), 100).unwrap();
        assert_eq!(dir.read::<Value>("owner.json", 100).unwrap(), Some(json!({"id":"one"})));
        assert!(dir.write("owner.json", &"oversized", 2).is_err());
        assert_eq!(dir.read::<Value>("owner.json", 100).unwrap(), Some(json!({"id":"one"})));
        assert!(dir.read::<Value>("../owner.json", 100).is_err());
    }

    #[test]
    fn rejects_directory_symlinks_and_hardlinked_records() {
        let root = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        symlink(external.path(), root.path().join(".mcs")).unwrap();
        assert!(Directory::instance(root.path(), "mod-metadata", true).is_err());
        std::fs::remove_file(root.path().join(".mcs")).unwrap();
        let dir = Directory::instance(root.path(), "mod-metadata", true).unwrap().unwrap();
        std::fs::write(external.path().join("data"), b"{}").unwrap();
        symlink(external.path().join("data"), dir.path().join("link.json")).unwrap();
        assert!(dir.read::<Value>("link.json", 100).is_err());
        std::fs::hard_link(external.path().join("data"), dir.path().join("hard.json")).unwrap();
        assert!(dir.read::<Value>("hard.json", 100).is_err());
        dir.write("link.json", &json!({"safe":true}), 100).unwrap();
        assert_eq!(std::fs::read(external.path().join("data")).unwrap(), b"{}");
    }

    #[test]
    fn clearing_metadata_preserves_jars_and_external_symlink_targets() {
        let root = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        std::fs::write(external.path().join("keep"), b"keep").unwrap();
        std::fs::create_dir_all(root.path().join("mods")).unwrap();
        std::fs::write(root.path().join("mods/keep.jar"), b"jar").unwrap();
        let dir = Directory::instance(root.path(), "mod-metadata", true).unwrap().unwrap();
        symlink(external.path(), dir.path().join("external")).unwrap();
        Directory::clear(root.path(), "mod-metadata").unwrap();
        assert!(external.path().join("keep").exists());
        assert!(root.path().join("mods/keep.jar").exists());
        assert!(!root.path().join(".mcs/mod-metadata").exists());
        assert!(Directory::clear(root.path(), "mods").is_err());
    }
    #[test]
    fn operation_history_is_bounded_and_diagnostic_clear_preserves_logs() {
        let root = tempfile::tempdir().unwrap();
        let sync = Directory::operation(root.path(), operation_dir::SYNC, true).unwrap().unwrap();
        for (id, value) in [("modsync-100-1.json", 1), ("modsync-200-2.json", 2), ("modsync-300-3.json", 3)] {
            sync.write(id, &value, 100).unwrap();
        }
        sync.write(OPERATION_LATEST, &3, 100).unwrap();
        sync.prune_operations(2, "modsync-300-3.json").unwrap();
        assert!(!sync.path().join("modsync-100-1.json").exists());
        assert!(sync.path().join("modsync-200-2.json").exists());
        assert!(sync.path().join("modsync-300-3.json").exists());
        assert!(sync.path().join(OPERATION_LATEST).exists());

        let diag = Directory::operation(root.path(), operation_dir::DIAGNOSE, true).unwrap().unwrap();
        diag.write(DIAGNOSTIC_REPORT, &json!({"schema":1}), 100).unwrap();
        diag.write(OPERATION_LATEST, &json!({"status":"succeeded"}), 100).unwrap();
        std::fs::write(diag.path().join("moddiagnose-1-1.log"), b"log").unwrap();
        Directory::clear_diagnostic_report(root.path()).unwrap();
        assert!(!diag.path().join(DIAGNOSTIC_REPORT).exists());
        assert!(diag.path().join(OPERATION_LATEST).exists());
        assert!(diag.path().join("moddiagnose-1-1.log").exists());
    }
}
