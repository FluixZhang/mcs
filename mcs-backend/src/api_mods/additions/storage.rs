//! Persistent storage for mod additions tasks, execution plans, and commit journals.
//!
//! Stores artifacts under `<instance_dir>/.mcs/mod-additions/` using pinned kernel descriptors
//! (`/proc/self/fd/<raw_fd>`), step-by-step traversal with `O_NOFOLLOW`, atomic file publishing,
//! and fail-closed crash detection (`pending_commit`).

use super::staging::validate_component_name;
use super::types::{CommitJournal, InternalPlan, Task};
use crate::instance::manager::{open_directory_nofollow, open_relative, require_single_link_regular};
use serde::{de::DeserializeOwned, Serialize};
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const TASK_CAP: usize = 128 * 1024; // 128 KiB
const PLAN_CAP: usize = 512 * 1024; // 512 KiB
const JOURNAL_CAP: usize = 128 * 1024; // 128 KiB
const JOURNAL_FILE: &str = "commit-journal.json";

static NEXT_PENDING: AtomicU64 = AtomicU64::new(0);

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

/// Pinned directory handle for `<instance_dir>/.mcs/mod-additions`.
pub struct StorageDir {
    file: File,
}

impl StorageDir {
    /// Opens or creates the pinned `.mcs/mod-additions` storage directory with a pinned root file descriptor.
    pub fn open_with_root(root: &File, create: bool) -> io::Result<Option<Self>> {
        let Some(mcs) = open_or_create_child_dir(root, ".mcs", create)? else {
            return Ok(None);
        };
        let Some(additions) = open_or_create_child_dir(&mcs, "mod-additions", create)? else {
            return Ok(None);
        };
        Ok(Some(Self { file: additions }))
    }

    /// Opens or creates the pinned `.mcs/mod-additions` storage directory.
    pub fn open(instance_dir: &Path, create: bool) -> io::Result<Option<Self>> {
        let root = open_directory_nofollow(instance_dir)?;
        Self::open_with_root(&root, create)
    }

    /// Pinned filesystem path for this directory.
    pub fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.file.as_raw_fd()))
    }

    /// Atomically writes a JSON payload via an isolated temporary file and renameat.
    pub fn write_json<T: Serialize>(&self, name: &str, value: &T, cap: usize) -> io::Result<()> {
        validate_component_name(name)?;
        let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
        if bytes.len() > cap {
            return Err(io::Error::other("存储对象超过预设大小上限"));
        }

        let temp_name = format!(
            ".pending-{}-{}",
            std::process::id(),
            NEXT_PENDING.fetch_add(1, Ordering::Relaxed)
        );
        let mut temp_file = open_relative(
            &self.file,
            temp_name.as_ref(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )?;

        let result = (|| -> io::Result<()> {
            require_single_link_regular(&temp_file)?;
            temp_file.write_all(&bytes)?;
            temp_file.sync_all()?;

            let c_from = CString::new(temp_name.as_str()).map_err(io::Error::other)?;
            let c_to = CString::new(name).map_err(io::Error::other)?;
            let rename_ret = unsafe {
                libc::renameat(
                    self.file.as_raw_fd(),
                    c_from.as_ptr(),
                    self.file.as_raw_fd(),
                    c_to.as_ptr(),
                )
            };
            if rename_ret != 0 {
                return Err(io::Error::last_os_error());
            }
            self.file.sync_all()
        })();

        if result.is_err() {
            if let Ok(cname) = CString::new(temp_name.as_str()) {
                unsafe {
                    libc::unlinkat(self.file.as_raw_fd(), cname.as_ptr(), 0);
                }
            }
        }

        result
    }

    /// Reads and deserializes a JSON payload with single-link regular file verification.
    pub fn read_json<T: DeserializeOwned>(&self, name: &str, cap: u64) -> io::Result<Option<T>> {
        validate_component_name(name)?;
        let file = match open_relative(
            &self.file,
            name.as_ref(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        ) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };

        require_single_link_regular(&file)?;
        let meta = file.metadata()?;
        if meta.len() > cap {
            return Err(io::Error::other("存储文件超过读取上限"));
        }

        let mut bytes = Vec::new();
        file.take(cap + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > cap {
            return Err(io::Error::other("存储文件读取字节超过上限"));
        }

        serde_json::from_slice(&bytes).map(Some).map_err(io::Error::other)
    }

    /// Safely unlinks a file inside this directory using `unlinkat`.
    pub fn delete_file(&self, name: &str) -> io::Result<()> {
        validate_component_name(name)?;
        let cname = CString::new(name).map_err(io::Error::other)?;
        let ret = unsafe { libc::unlinkat(self.file.as_raw_fd(), cname.as_ptr(), 0) };
        if ret != 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::NotFound {
                return Err(err);
            }
        }
        self.file.sync_all()
    }
}

// ---------------------------------------------------------------------------
// Task Persistence
// ---------------------------------------------------------------------------

pub fn save_task(instance_dir: &Path, task: &Task) -> Result<(), String> {
    let dir = StorageDir::open(instance_dir, true)
        .map_err(|e| format!("打开存储目录失败: {e}"))?
        .ok_or_else(|| "无法获取 mod-additions 存储目录".to_string())?;

    let file_name = format!("{}.json", task.id);
    dir.write_json(&file_name, task, TASK_CAP).map_err(|e| e.to_string())?;
    dir.write_json("latest-task.json", task, TASK_CAP).map_err(|e| e.to_string())?;

    Ok(())
}

pub fn load_task(instance_dir: &Path, task_id: &str) -> Result<Option<Task>, String> {
    let Some(dir) = StorageDir::open(instance_dir, false).map_err(|e| e.to_string())? else {
        return Ok(None);
    };

    let file_name = format!("{task_id}.json");
    dir.read_json(&file_name, TASK_CAP as u64).map_err(|e| e.to_string())
}

pub fn load_latest_task(instance_dir: &Path) -> Result<Option<Task>, String> {
    let Some(dir) = StorageDir::open(instance_dir, false).map_err(|e| e.to_string())? else {
        return Ok(None);
    };

    dir.read_json("latest-task.json", TASK_CAP as u64).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Plan Persistence & TTL Pruning
// ---------------------------------------------------------------------------

pub fn save_plan(instance_dir: &Path, plan: &InternalPlan) -> Result<(), String> {
    let dir = StorageDir::open(instance_dir, true)
        .map_err(|e| format!("打开存储目录失败: {e}"))?
        .ok_or_else(|| "无法获取 mod-additions 存储目录".to_string())?;

    let file_name = format!("plan-{}.json", plan.plan.plan_id);
    dir.write_json(&file_name, plan, PLAN_CAP).map_err(|e| e.to_string())
}

pub fn load_plan(instance_dir: &Path, plan_id: &str) -> Result<Option<InternalPlan>, String> {
    let Some(dir) = StorageDir::open(instance_dir, false).map_err(|e| e.to_string())? else {
        return Ok(None);
    };

    let file_name = format!("plan-{plan_id}.json");
    dir.read_json(&file_name, PLAN_CAP as u64).map_err(|e| e.to_string())
}

pub fn prune_plans_with_root(root: &File, now_ms: u64) -> Result<(), String> {
    let Some(dir) = StorageDir::open_with_root(root, false).map_err(|e| e.to_string())? else { return Ok(()) };
    for (index, entry) in std::fs::read_dir(dir.path()).map_err(|e| e.to_string())?.enumerate() {
        if index >= 4096 { return Err("计划目录超过有界清理条目上限".into()); }
        let name = entry.map_err(|e| e.to_string())?.file_name().into_string().map_err(|_| "计划目录含非法名称")?;
        if name.starts_with("plan-") && name.ends_with(".json") {
            if let Some(plan) = dir.read_json::<InternalPlan>(&name, PLAN_CAP as u64).map_err(|e| e.to_string())? {
                if plan.plan.expires_at_ms <= now_ms || plan.committed {
                    dir.delete_file(&name).map_err(|e| e.to_string())?;
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Commit Journal & Crash Recovery
// ---------------------------------------------------------------------------

pub fn save_commit_journal(instance_dir: &Path, journal: &CommitJournal) -> Result<(), String> {
    let dir = StorageDir::open(instance_dir, true)
        .map_err(|e| format!("打开存储目录失败: {e}"))?
        .ok_or_else(|| "无法获取 mod-additions 存储目录".to_string())?;

    dir.write_json(JOURNAL_FILE, journal, JOURNAL_CAP)
        .map_err(|e| e.to_string())
}

pub fn load_commit_journal(instance_dir: &Path) -> Result<Option<CommitJournal>, String> {
    let Some(dir) = StorageDir::open(instance_dir, false).map_err(|e| e.to_string())? else {
        return Ok(None);
    };

    dir.read_json(JOURNAL_FILE, JOURNAL_CAP as u64)
        .map_err(|e| e.to_string())
}

// Test-only, task-scoped one-shot failure. No process-wide fault switch, and
// dropping the guard (including unwinding) removes only its own registration.
#[cfg(test)]
pub(super) mod journal_write_fault {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock, atomic::{AtomicUsize, Ordering}};

    fn faults() -> &'static Mutex<HashMap<String, Arc<AtomicUsize>>> {
        static FAULTS: OnceLock<Mutex<HashMap<String, Arc<AtomicUsize>>>> = OnceLock::new();
        FAULTS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub struct Guard { task: String, remaining: Arc<AtomicUsize> }
    impl Guard {
        pub fn triggered(&self) -> bool { self.remaining.load(Ordering::SeqCst) == 0 }
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            let mut faults = faults().lock().unwrap();
            if faults.get(&self.task).is_some_and(|current| Arc::ptr_eq(current, &self.remaining)) { faults.remove(&self.task); }
        }
    }
    pub fn fail_on_write(task: &str, nth: usize) -> Guard {
        assert!(nth > 0);
        let remaining = Arc::new(AtomicUsize::new(nth));
        let mut faults = faults().lock().unwrap();
        assert!(!faults.contains_key(task), "duplicate journal fault registration");
        faults.insert(task.into(), remaining.clone());
        Guard { task: task.into(), remaining }
    }
    #[test]
    fn fault_is_task_scoped_once_and_unwinding_clears_registration() {
        let guard = fail_on_write("fault-scope-a", 1);
        assert!(check("fault-scope-b").is_ok());
        assert!(!guard.triggered());
        assert!(check("fault-scope-a").is_err());
        assert!(guard.triggered());
        assert!(check("fault-scope-a").is_ok());
        drop(guard);
        assert!(std::panic::catch_unwind(|| {
            let _guard = fail_on_write("fault-unwind", 1);
            panic!("fixture unwind");
        }).is_err());
        assert!(check("fault-unwind").is_ok());
        let replacement = fail_on_write("fault-unwind", 1);
        assert!(check("fault-unwind").is_err());
        assert!(replacement.triggered());
    }

    pub fn check(task: &str) -> Result<(), String> {
        let remaining = faults().lock().unwrap().get(task).cloned();
        if remaining.is_some_and(|count| count.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)) == Ok(1)) {
            return Err(format!("injected journal write failure for {task}"));
        }
        Ok(())
    }
}

pub fn save_commit_journal_with_root(root: &File, journal: &CommitJournal) -> Result<(), String> {
    #[cfg(test)]
    journal_write_fault::check(&journal.task_id)?;
    let dir = StorageDir::open_with_root(root, true)
        .map_err(|e| format!("打开存储目录失败: {e}"))?
        .ok_or_else(|| "无法获取 mod-additions 存储目录".to_string())?;

    dir.write_json(JOURNAL_FILE, journal, JOURNAL_CAP)
        .map_err(|e| e.to_string())
}

pub fn load_commit_journal_with_root(root: &File) -> Result<Option<CommitJournal>, String> {
    let Some(dir) = StorageDir::open_with_root(root, false).map_err(|e| e.to_string())? else {
        return Ok(None);
    };

    dir.read_json(JOURNAL_FILE, JOURNAL_CAP as u64)
        .map_err(|e| e.to_string())
}

pub fn clear_commit_journal(instance_dir: &Path) -> Result<(), String> {
    let dir = StorageDir::open(instance_dir, false)
        .map_err(|e| format!("打开存储目录失败: {e}"))?
        .ok_or_else(|| "存储目录不存在，无法清除提交日志".to_string())?;
    dir.delete_file(JOURNAL_FILE)
        .map_err(|e| format!("清除提交日志失败: {e}"))
}

pub fn clear_commit_journal_with_root(root: &File) -> Result<(), String> {
    let dir = StorageDir::open_with_root(root, false)
        .map_err(|e| format!("打开存储目录失败: {e}"))?
        .ok_or_else(|| "存储目录不存在，无法清除提交日志".to_string())?;
    dir.delete_file(JOURNAL_FILE)
        .map_err(|e| format!("清除提交日志失败: {e}"))
}

/// Checks whether an in-progress commit was interrupted (e.g. by application crash or restart).
///
/// Designed to be called by startup preflight to prevent launching an instance with
/// corrupted/incomplete mod additions.
///
/// MUST BE FAIL-CLOSED: if reading the journal yields an error, startup is blocked!
pub fn pending_commit_with_root(root: &File) -> Result<bool, String> {
    let Some(dir) = StorageDir::open_with_root(root, false)
        .map_err(|e| format!("无法安全打开模组操作目录检查提交日志: {e}"))?
    else {
        return Ok(false);
    };

    match dir.read_json::<CommitJournal>(JOURNAL_FILE, JOURNAL_CAP as u64) {
        Ok(Some(journal)) => Ok(journal.in_progress),
        Ok(None) => Ok(false),
        Err(e) => {
            Err(format!(
                "模组提交日志损坏或不可读，检测到未完成的潜在未决提交: {e}；请先核对或恢复模组文件"
            ))
        }
    }
}

pub fn pending_commit(instance_dir: &Path) -> Result<bool, String> {
    let root = match open_directory_nofollow(instance_dir) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("无法打开实例根目录: {e}")),
    };
    pending_commit_with_root(&root)
}
