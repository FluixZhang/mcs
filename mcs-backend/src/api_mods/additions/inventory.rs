//! Bounded physical inventory, using directory-relative nofollow handles.
use crate::instance::manager::{open_relative, require_single_link_regular};
#[cfg(test)]
use crate::instance::manager::open_directory_nofollow;
#[cfg(test)]
use std::path::Path;
use sha2::{Digest, Sha512};
use std::{collections::HashMap, fs::{File, Metadata}, io::Read, os::{fd::AsRawFd, unix::fs::MetadataExt}, time::{Duration, Instant}};

const MAX_ENTRIES: usize = 10_000;
const MAX_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_ELAPSED: Duration = Duration::from_secs(60);
const FLAGS: i32 = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC;

type Inventory = HashMap<String, String>;
fn identity(m: &Metadata) -> (u64, u64, u64, u64, u32, i64, i64, i64, i64) {
    (m.dev(), m.ino(), m.len(), m.nlink(), m.mode(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec())
}

pub(in crate::api_mods) fn at_root(root: &File) -> Result<Inventory, String> {
    match open_relative(root, "mods".as_ref(), FLAGS | libc::O_DIRECTORY) {
        Ok(dir) => from_directory(&dir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Inventory::new()),
        Err(error) => Err(format!("无法安全打开 mods 目录: {error}")),
    }
}

#[cfg(test)]
pub(super) fn at_path(path: &Path) -> Result<Inventory, String> {
    match open_directory_nofollow(path) {
        Ok(dir) => from_directory(&dir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Inventory::new()),
        Err(error) => Err(format!("无法安全打开 mods 目录: {error}")),
    }
}

pub(in crate::api_mods) fn from_directory(dir: &File) -> Result<Inventory, String> {
    let start = Instant::now();
    let before = dir.metadata().map_err(|e| e.to_string())?;
    let path = format!("/proc/self/fd/{}", dir.as_raw_fd());
    let mut inventory = Inventory::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    for (index, entry) in std::fs::read_dir(&path).map_err(|e| e.to_string())?.enumerate() {
        if index >= MAX_ENTRIES || start.elapsed() > MAX_ELAPSED {
            return Err("模组清单核对超过条目或时间预算，拒绝使用不完整清单".into());
        }
        let entry = entry.map_err(|e| e.to_string())?;
        let raw_name = entry.file_name();
        let name = raw_name.to_str().ok_or("mods 目录包含非 UTF-8 文件名，无法安全核对")?;
        if crate::api_mods::split_state(name).is_none() { continue; }
        crate::api_mods::sanitize_file(name).map_err(|_| "模组文件名不合法".to_string())?;
        let mut file = open_relative(dir, &raw_name, FLAGS).map_err(|e| format!("无法打开 {name:?}: {e}"))?;
        require_single_link_regular(&file).map_err(|e| format!("模组必须是独立普通文件 {name:?}: {e}"))?;
        let meta = file.metadata().map_err(|e| e.to_string())?;
        total = total.checked_add(meta.len()).ok_or("模组清单大小溢出")?;
        if total > MAX_BYTES { return Err("模组清单核对超过 8 GiB 字节预算".into()); }
        let mut remaining = meta.len();
        let mut hash = Sha512::new();
        while remaining > 0 {
            if start.elapsed() > MAX_ELAPSED { return Err("模组清单核对超时".into()); }
            let limit = remaining.min(buffer.len() as u64) as usize;
            let count = file.read(&mut buffer[..limit]).map_err(|e| e.to_string())?;
            if count == 0 { return Err(format!("{name:?} 在核对期间被截断")); }
            remaining -= count as u64;
            hash.update(&buffer[..count]);
        }
        let mut extra = [0u8; 1];
        if file.read(&mut extra).map_err(|e| e.to_string())? != 0 {
            return Err(format!("{name:?} 在核对期间增长"));
        }
        let after = file.metadata().map_err(|e| e.to_string())?;
        let current = open_relative(dir, &raw_name, FLAGS).map_err(|e| e.to_string())?;
        require_single_link_regular(&current).map_err(|e| e.to_string())?;
        if identity(&meta) != identity(&after) || identity(&meta) != identity(&current.metadata().map_err(|e| e.to_string())?) {
            return Err(format!("{name:?} 在核对期间被替换或修改"));
        }
        inventory.insert(name.to_string(), format!("{:x}", hash.finalize()));
    }
    if identity(&before) != identity(&dir.metadata().map_err(|e| e.to_string())?) {
        return Err("mods 目录在核对期间发生变化".into());
    }
    Ok(inventory)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn physical_inventory_is_complete_and_rejects_links_and_nonregular_mods() {
        let root = tempfile::tempdir().unwrap();
        let fd = open_directory_nofollow(root.path()).unwrap();
        assert!(at_root(&fd).unwrap().is_empty());
        std::fs::create_dir(root.path().join("mods")).unwrap();
        let jar = root.path().join("mods/a.jar");
        std::fs::write(&jar, b"fixture").unwrap();
        assert_eq!(at_root(&fd).unwrap()["a.jar"], format!("{:x}", Sha512::digest(b"fixture")));
        std::os::unix::fs::symlink("missing", root.path().join("mods/link.jar")).unwrap();
        assert!(at_root(&fd).is_err(), "dangling symlinks must not be silently omitted");
        std::fs::remove_file(root.path().join("mods/link.jar")).unwrap();
        std::fs::hard_link(&jar, root.path().join("hardlink")).unwrap();
        assert!(at_root(&fd).is_err());
        std::fs::remove_file(root.path().join("hardlink")).unwrap();
        std::fs::create_dir(root.path().join("mods/directory.jar")).unwrap();
        assert!(at_root(&fd).is_err());
    }

    #[test]
    fn directory_symlinks_are_not_empty_inventories() {
        let root = tempfile::tempdir().unwrap();
        let fd = open_directory_nofollow(root.path()).unwrap();
        std::os::unix::fs::symlink("missing", root.path().join("mods")).unwrap();
        assert!(at_root(&fd).is_err());
    }
}
