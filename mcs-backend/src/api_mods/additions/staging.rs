//! Safe FD-relative and nofollow staging directory management with RAII handles.
//!
//! Guarantees:
//! 1. Strictly no symlink following (`O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK`).
//! 2. RAII StagingDir holding pinned file descriptors:
//!    - Operations are scoped strictly to `/proc/self/fd/<raw_fd>`.
//!    - Drop attempts bounded FD-relative spool removal, including publication leftovers.
//!    - Cleanup failures retain their quota charge until restart reconciliation.
//! 3. CAS hardlink isolation via pinned descriptors (breaks nlink > 1 hardlinks with
//!    bounded take(size+1) and file growth detection).
//! 4. Global atomic staging quota enforcement with fetch_update CAS (max 2 GiB total, 256 MiB per file)
//!    and RAII QuotaReservation to roll back reservation on any creation failure.
//! 5. Explicit targeted cleanup of expired unreferenced staging task directories (no blind mtime sweeps).

use super::types::{
    MAX_GLOBAL_STAGING_BYTES, MAX_SINGLE_FILE_BYTES,
};
use crate::instance::manager::{open_directory_nofollow, open_relative, require_single_link_regular};
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Global in-flight reserved bytes across all active staging operations.
static GLOBAL_STAGING_RESERVED: AtomicU64 = AtomicU64::new(0);

static LIVE_STAGING: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<(u64, u64)>>> = std::sync::OnceLock::new();

fn live_staging() -> &'static std::sync::Mutex<std::collections::HashSet<(u64, u64)>> {
    LIVE_STAGING.get_or_init(Default::default)
}
/// RAII quota reservation guard. Automatically rolls back reserved bytes on drop
/// unless explicitly handed off to a StagingDir via `.take()`.
pub struct QuotaReservation {
    bytes: u64,
}

impl QuotaReservation {
    pub fn try_reserve(bytes: u64) -> Result<Self, String> {
        let mut curr = GLOBAL_STAGING_RESERVED.load(Ordering::SeqCst);
        loop {
            if curr.saturating_add(bytes) > MAX_GLOBAL_STAGING_BYTES {
                return Err(format!(
                    "暂存配额达到全局 2 GiB 上限 (当前已用/预留: {} MB, 请求: {} MB)；请等待其它任务完成或过期清理",
                    curr / (1024 * 1024),
                    bytes / (1024 * 1024)
                ));
            }
            match GLOBAL_STAGING_RESERVED.compare_exchange_weak(
                curr,
                curr + bytes,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return Ok(Self { bytes }),
                Err(actual) => curr = actual,
            }
        }
    }

    pub fn take(mut self) -> u64 {
        let b = self.bytes;
        self.bytes = 0;
        b
    }
}

impl Drop for QuotaReservation {
    fn drop(&mut self) {
        if self.bytes > 0 {
            GLOBAL_STAGING_RESERVED.fetch_sub(self.bytes, Ordering::SeqCst);
        }
    }
}

pub fn is_valid_task_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

pub fn validate_component_name(name: &str) -> io::Result<()> {
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return Err(io::Error::other("非法或跨路径文件名"));
    }
    Ok(())
}

fn open_or_create_child_dir(parent: &File, name: &str, create: bool) -> io::Result<Option<File>> {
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

/// RAII handle for an isolated staging task directory.
///
/// Holds the pinned kernel descriptor for `.mcs/mod-additions/staging/<task_id>`.
/// All operations (file creation, reads, isolation, unlinking) proceed through
/// this pinned descriptor; task names are exclusive and never reopened as a new lease.
pub struct StagingDir {
    file: File,
    parent_file: File,
    task_id: String,
    reserved_bytes: u64,
    extra_reserved: AtomicU64,
    identity: (u64, u64),
}

impl StagingDir {
    /// Opens or creates an isolated task staging directory under `.mcs/mod-additions/staging/<task_id>`
    /// using a pinned root file descriptor.
    ///
    /// Atomically verifies and reserves the global staging quota using CAS fetch_update.
    pub fn create_with_root(
        root_fd: &File,
        task_id: &str,
        needed_bytes: u64,
    ) -> Result<Self, String> {
        if !is_valid_task_id(task_id) {
            return Err("任务标识包含非法字符".into());
        }

        let mut live = live_staging().lock().unwrap_or_else(|e| e.into_inner());
        // Global atomic quota check and RAII reservation
        let reservation = QuotaReservation::try_reserve(needed_bytes)?;

        let mcs_dir = open_or_create_child_dir(root_fd, ".mcs", true)
            .map_err(|e| format!("无法创建 .mcs 目录: {e}"))?
            .ok_or_else(|| "无法获取 .mcs 目录描述符".to_string())?;

        let mod_additions_dir = open_or_create_child_dir(&mcs_dir, "mod-additions", true)
            .map_err(|e| format!("无法创建 mod-additions 目录: {e}"))?
            .ok_or_else(|| "无法获取 mod-additions 目录描述符".to_string())?;

        let staging_parent = open_or_create_child_dir(&mod_additions_dir, "staging", true)
            .map_err(|e| format!("无法创建 staging 根目录: {e}"))?
            .ok_or_else(|| "无法获取 staging 根目录描述符".to_string())?;

        let c_task_id = CString::new(task_id).map_err(|e| e.to_string())?;
        if unsafe { libc::mkdirat(staging_parent.as_raw_fd(), c_task_id.as_ptr(), 0o700) } != 0 {
            return Err(format!("无法创建独占任务目录: {}", io::Error::last_os_error()));
        }
        let task_file = open_or_create_child_dir(&staging_parent, task_id, false)
            .map_err(|e| e.to_string())?.ok_or_else(|| "任务目录消失".to_string())?;

        let metadata = task_file.metadata().map_err(|e| e.to_string())?;
        let identity = (metadata.dev(), metadata.ino());
        live.insert(identity);
        let reserved_bytes = reservation.take();

        Ok(Self {
            file: task_file,
            parent_file: staging_parent,
            task_id: task_id.to_string(),
            reserved_bytes,
            extra_reserved: AtomicU64::new(0),
            identity,
        })
    }

    /// Opens or creates an isolated task staging directory by instance path.
    #[cfg(test)]
    pub fn create(
        instance_dir: &Path,
        task_id: &str,
        needed_bytes: u64,
    ) -> Result<Self, String> {
        let root_fd = open_directory_nofollow(instance_dir)
            .map_err(|e| format!("无法安全打开实例根目录: {e}"))?;
        Self::create_with_root(&root_fd, task_id, needed_bytes)
    }

    pub fn task_id(&self) -> &str { &self.task_id }
    pub fn descriptor(&self) -> io::Result<File> { self.file.try_clone() }

    /// Read-only availability check for public task projection. Never reopens a
    /// replacement directory as a lease, creates storage, isolates or hashes files.
    pub(super) fn directory_available_at(&self, root: &File) -> bool {
        let check = || -> io::Result<bool> {
            let mut directory = root.try_clone()?;
            for name in [".mcs", "mod-additions", "staging", self.task_id.as_str()] {
                let Some(child) = open_or_create_child_dir(&directory, name, false)? else { return Ok(false); };
                directory = child;
            }
            let meta = directory.metadata()?;
            Ok((meta.dev(), meta.ino()) == self.identity)
        };
        check().unwrap_or(false)
    }
    pub(super) fn available_at(&self, root: &File, files: &[super::types::InternalArtifact]) -> bool {
        let check = || -> io::Result<bool> {
            let mut directory = root.try_clone()?;
            for name in [".mcs", "mod-additions", "staging", self.task_id.as_str()] {
                let Some(child) = open_or_create_child_dir(&directory, name, false)? else { return Ok(false); };
                directory = child;
            }
            let meta = directory.metadata()?;
            if (meta.dev(), meta.ino()) != self.identity { return Ok(false); }
            if files.is_empty() || files.len() > super::types::MAX_PLAN_ITEMS { return Ok(false); }
            for artifact in files {
                let file = self.open_read(&artifact.file_name)?;
                if file.metadata()?.len() != artifact.size_bytes { return Ok(false); }
            }
            Ok(true)
        };
        check().unwrap_or(false)
    }

    /// Pinned filesystem path pointing to `/proc/self/fd/<raw_fd>`.
    pub fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.file.as_raw_fd()))
    }

    /// Pinned filesystem path for a specific staged file under this task directory.
    pub fn file_path(&self, name: &str) -> PathBuf {
        self.path().join(name)
    }

    /// Creates a new regular file with `O_CREAT | O_EXCL | O_NOFOLLOW` mode 0600.
    pub fn create_file(&self, name: &str) -> io::Result<File> {
        validate_component_name(name)?;
        open_relative(
            &self.file,
            name.as_ref(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    }

    /// Opens an existing staged file for reading with `O_NOFOLLOW | O_NONBLOCK` to prevent FIFO deadlocks.
    pub fn open_read(&self, name: &str) -> io::Result<File> {
        validate_component_name(name)?;
        let f = open_relative(
            &self.file,
            name.as_ref(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )?;
        require_single_link_regular(&f)?;
        Ok(f)
    }

    /// Unlinks a file inside this staging directory using `unlinkat`.
    pub fn unlink_file(&self, name: &str) -> io::Result<()> {
        validate_component_name(name)?;
        let cname = CString::new(name).map_err(io::Error::other)?;
        let ret = unsafe { libc::unlinkat(self.file.as_raw_fd(), cname.as_ptr(), 0) };
        if ret != 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Ensures that the specified staged file is an independent regular file (nlink == 1).
    ///
    /// If delivered via CAS hardlinks (`nlink > 1`), breaks the link by copying into a private
    /// in-directory temporary file with bounded `take(size + 1)` and growth detection,
    /// and atomically renaming over the original path.
    pub fn ensure_single_link_regular(&self, name: &str) -> Result<(), String> {
        validate_component_name(name).map_err(|e| e.to_string())?;
        let f = open_relative(
            &self.file,
            name.as_ref(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
        .map_err(|e| format!("无法打开暂存文件核对元数据: {e}"))?;

        let meta = f.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err("暂存对象不是普通文件".into());
        }
        if meta.nlink() == 0 { return Err("暂存文件已被移除".into()); }
        let file_size = meta.len();
        if file_size > MAX_SINGLE_FILE_BYTES {
            return Err(format!(
                "暂存文件大小超过限制 ({} MB > 256 MB)",
                file_size / (1024 * 1024)
            ));
        }

        if meta.nlink() > 1 {
            // CAS hardlink detected! Break the hardlink to isolate the file.
            let peak_reservation = QuotaReservation::try_reserve(file_size)?;
            self.extra_reserved.fetch_add(peak_reservation.take(), Ordering::SeqCst);
            let temp_name = format!(".iso-{}.tmp", super::types::secure_random_token());
            let mut temp_file = self
                .create_file(&temp_name)
                .map_err(|e| format!("创建隔离副本失败: {e}"))?;

            let mut reader = f.take(file_size.saturating_add(1));
            let mut buf = [0u8; 64 * 1024];
            let mut total_copied = 0u64;
            loop {
                let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                total_copied = total_copied.saturating_add(n as u64);
                if total_copied > file_size {
                    drop(temp_file);
                    let _ = self.unlink_file(&temp_name);
                    return Err(format!("检测到硬链接源文件在复制期间发生增长，拒绝隔离: {name}"));
                }
                temp_file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            }
            if total_copied != file_size {
                drop(temp_file);
                let _ = self.unlink_file(&temp_name);
                return Err(format!("检测到硬链接源文件在复制期间发生截断或变动: {name}"));
            }
            temp_file.sync_all().map_err(|e| e.to_string())?;
            drop(temp_file);

            let c_from = CString::new(temp_name.as_str()).map_err(|e| e.to_string())?;
            let c_to = CString::new(name).map_err(|e| e.to_string())?;
            let rename_ret = unsafe {
                libc::renameat(
                    self.file.as_raw_fd(),
                    c_from.as_ptr(),
                    self.file.as_raw_fd(),
                    c_to.as_ptr(),
                )
            };
            if rename_ret != 0 {
                let _ = self.unlink_file(&temp_name);
                return Err(format!("重命名隔离文件失败: {}", io::Error::last_os_error()));
            }

            // Verify the newly renamed file now strictly has nlink == 1
            let fresh = self
                .open_read(name)
                .map_err(|e| format!("无法打开新隔离文件进行验证: {e}"))?;
            let fresh_meta = fresh.metadata().map_err(|e| e.to_string())?;
            if fresh_meta.nlink() != 1 {
                return Err("无法建立单链接独立文件".into());
            }
        }

        Ok(())
    }

    /// Publication consumes files; Drop still cleans any remaining spool data.
    pub fn commit(&mut self) {}
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let mut live = live_staging().lock().unwrap_or_else(|e| e.into_inner());
        // Failed cleanup stays charged until process restart and startup reconciliation.
        let mut budget = MAX_SPOOL_ENTRIES;
        match remove_task(&self.parent_file, &self.task_id, &self.file, &mut budget) {
            Ok(_) => {
                GLOBAL_STAGING_RESERVED.fetch_sub(self.reserved_bytes + self.extra_reserved.load(Ordering::SeqCst), Ordering::SeqCst);
            }
            Err(error) => {
                tracing::warn!(task_id = %self.task_id, %error, "staging cleanup failed; retaining quota charge until restart reconciliation");
            }
        }
        live.remove(&self.identity);
    }
}

const MAX_SPOOL_ENTRIES: usize = 4096;

fn names(dir: &File, budget: &mut usize) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))? {
        if *budget == 0 {
            return Err(io::Error::other("暂存遍历达到全局条目安全上限"));
        }
        *budget -= 1;
        let name = entry?.file_name().into_string().map_err(|_| io::Error::other("非 UTF-8 暂存名称"))?;
        validate_component_name(&name)?;
        names.push(name);
    }
    Ok(names)
}

fn remove_task(parent: &File, name: &str, child: &File, budget: &mut usize) -> io::Result<u64> {
    if child.metadata()?.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other("拒绝清理其它用户拥有的暂存目录"));
    }
    let mut freed = 0u64;
    for entry in names(child, budget)? {
        let file = open_relative(child, entry.as_ref(), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)?;
        require_single_link_regular(&file)?;
        freed = freed.checked_add(file.metadata()?.len()).ok_or_else(|| io::Error::other("暂存大小溢出"))?;
        let cname = CString::new(entry).map_err(io::Error::other)?;
        if unsafe { libc::unlinkat(child.as_raw_fd(), cname.as_ptr(), 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let current = open_relative(parent, name.as_ref(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)?;
    let a = current.metadata()?;
    let b = child.metadata()?;
    if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
        return Err(io::Error::other("暂存目录身份改变"));
    }
    let cname = CString::new(name).map_err(io::Error::other)?;
    if unsafe { libc::unlinkat(parent.as_raw_fd(), cname.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
        return Err(io::Error::last_os_error());
    }
    parent.sync_all()?;
    Ok(freed)
}

/// Clean only the exact admitted stages of a finished, owner/incarnation-checked
/// Operation. No broad purge, no journal removal, no live-lease takeover.
pub(crate) fn cleanup_operation_tasks(root:&File,ids:&std::collections::BTreeSet<String>)->io::Result<()> {
    cleanup_claimed_tasks(root,ids,true)
}
pub(crate) fn cleanup_exact_operation_tasks(root:&File,ids:&std::collections::BTreeSet<String>)->io::Result<()> { cleanup_claimed_tasks(root,ids,false) }
fn cleanup_claimed_tasks(root:&File,ids:&std::collections::BTreeSet<String>,indexed:bool)->io::Result<()> {
    let live=live_staging().lock().unwrap_or_else(|e|e.into_inner());
    let Some(mcs)=open_or_create_child_dir(root,".mcs",false)? else { return Ok(()); };
    let Some(additions)=open_or_create_child_dir(&mcs,"mod-additions",false)? else { return Ok(()); };
    let Some(staging)=open_or_create_child_dir(&additions,"staging",false)? else { return Ok(()); };
    let mut budget=MAX_SPOOL_ENTRIES;
    if ids.len()>128 { return Err(io::Error::other("operation stage manifest exceeds limit")); }
    for id in ids {
        if !is_valid_task_id(id) { return Err(io::Error::other("invalid operation staging ID")); }
        // Acquisition allocates only this exact stage plus bounded file-index
        // spools. Never select an arbitrary prefix, mtime or another task's tree.
        let names=std::iter::once(id.clone()).chain((0..if indexed {super::types::MAX_PLAN_ITEMS}else{0}).map(|index|format!("{id}-{index}")));
        for name in names {
            let Some(child)=open_or_create_child_dir(&staging,&name,false)? else { continue; };
            let metadata=child.metadata()?;
            if live.contains(&(metadata.dev(),metadata.ino())) { return Err(io::Error::other("operation staging is still leased")); }
            remove_task(&staging,&name,&child,&mut budget)?;
        }
    }
    Ok(())
}

/// Called once, before any service admission. Never sweep a live service by disk age.
#[cfg(test)]
pub fn purge_abandoned_staging_with_root(root_fd: &File) -> io::Result<u64> {
    let mut budget = MAX_SPOOL_ENTRIES;
    purge_with_budget(root_fd, &mut budget)
}

fn purge_with_budget(root_fd: &File, budget: &mut usize) -> io::Result<u64> {
    let live = live_staging().lock().unwrap_or_else(|e| e.into_inner());
    if root_fd.metadata()?.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other("拒绝清理其它用户拥有的实例目录"));
    }
    if super::storage::load_commit_journal_with_root(root_fd)
        .map_err(io::Error::other)?.is_some_and(|j| j.in_progress) {
        return Err(io::Error::other("存在未决提交，拒绝清理暂存"));
    }
    let Some(mcs) = open_or_create_child_dir(root_fd, ".mcs", false)? else { return Ok(0) };
    let Some(additions) = open_or_create_child_dir(&mcs, "mod-additions", false)? else { return Ok(0) };
    let Some(staging) = open_or_create_child_dir(&additions, "staging", false)? else { return Ok(0) };
    let mut freed = 0;
    for name in names(&staging, budget)? {
        if !is_valid_task_id(&name) { return Err(io::Error::other("未知暂存目录")); }
        let child = open_or_create_child_dir(&staging, &name, false)?.ok_or_else(|| io::Error::other("暂存目录消失"))?;
        let metadata = child.metadata()?;
        if live.contains(&(metadata.dev(), metadata.ino())) {
            return Err(io::Error::other("拒绝清理活跃暂存租约"));
        }
        freed += remove_task(&staging, &name, &child, budget)?;
    }
    Ok(freed)
}

/// Reconcile every immediate instance directory, including unregistered orphan instances.
pub fn purge_instances(root: &Path) -> Result<(), String> {
    let root = open_directory_nofollow(root).map_err(|e| e.to_string())?;
    let mut budget = MAX_SPOOL_ENTRIES;
    for name in names(&root, &mut budget).map_err(|e| e.to_string())? {
        if name == ".mcs-supervisor.lock" {
            let lock = open_relative(&root, name.as_ref(), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC).map_err(|e| e.to_string())?;
            require_single_link_regular(&lock).map_err(|e| e.to_string())?;
            if lock.metadata().map_err(|e| e.to_string())?.uid() != unsafe { libc::geteuid() } { return Err("监督锁所有者不匹配".into()); }
            continue;
        }
        let child = open_or_create_child_dir(&root, &name, false).map_err(|e| e.to_string())?
            .ok_or_else(|| "实例目录消失".to_string())?;
        purge_with_budget(&child, &mut budget).map_err(|e| e.to_string())?;
    }
    Ok(())
}
