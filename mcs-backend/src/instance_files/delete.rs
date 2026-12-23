//! Bounded, two-pass deletion. Never discover new children during commit.
use super::*;
use std::time::{Duration, Instant};

struct Node {
    path: String,
    revision: String,
    children: Vec<Node>,
}

// NO_XDEV rejects bind mounts too (st_dev alone does not). Fail closed on a
// kernel without openat2. Only reopen a validated O_PATH fd for actual I/O.
fn confined(parent: &File, path: &str, flags: i32) -> Result<File> {
    let path = cs(path)?;
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (flags | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_XDEV | libc::RESOLVE_NO_SYMLINKS;
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            parent.as_raw_fd(),
            path.as_ptr(),
            &how,
            std::mem::size_of_val(&how),
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(unsafe { File::from_raw_fd(fd as i32) })
}

fn mutable_parent(dir: &File) -> Result<()> {
    check_permissions(dir)?;
    if unsafe {
        libc::faccessat(
            dir.as_raw_fd(),
            c".".as_ptr(),
            libc::W_OK | libc::X_OK,
            libc::AT_EACCESS,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

impl Root {
    fn delete_plan(&self, path: &str, count: &mut usize, start: Instant) -> Result<Node> {
        self.ensure_write(path)?;
        *count += 1;
        if *count > transfer::NODE_LIMIT {
            return Err(Error(413, "递归删除条目超过限制"));
        }
        if start.elapsed() > Duration::from_secs(5) {
            return Err(Error(408, "递归删除预检超时"));
        }
        let file = confined(&self.fd, path, libc::O_PATH)?;
        let meta = file.metadata()?;
        if !(meta.is_dir() || meta.is_file() && meta.nlink() == 1) {
            return Err(Error(403, "链接或特殊文件不能删除"));
        }
        check_permissions(&file)?;
        let revision = self.digest(path, &meta, None);
        let mut children = Vec::new();
        // As for ordinary file operations, also require an accessible entry.
        let readable = File::open(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
        if meta.is_dir() {
            for entry in std::fs::read_dir(format!("/proc/self/fd/{}", readable.as_raw_fd()))? {
                if children.is_empty() {
                    mutable_parent(&file)?;
                }
                let name = entry?
                    .file_name()
                    .into_string()
                    .map_err(|_| Error(409, "目录含无效文件名"))?;
                children.push(self.delete_plan(&join(path, &name), count, start)?);
            }
        }
        Ok(Node {
            path: path.into(),
            revision,
            children,
        })
    }

    fn delete_node(&self, node: &Node, changed: &mut bool) -> Result<()> {
        let (dir, name) = node.path.rsplit_once('/').unwrap_or((".", &node.path));
        let parent = confined(&self.fd, dir, libc::O_RDONLY | libc::O_DIRECTORY)?;
        mutable_parent(&parent)?;
        let file = confined(&parent, name, libc::O_PATH)?;
        let meta = file.metadata()?;
        if self.digest(&node.path, &meta, None) != node.revision {
            return Err(Error(409, "删除目标已变化，请刷新"));
        }
        for child in &node.children {
            self.delete_node(child, changed)?;
        }
        // Removing children changes the directory revision. Verify the name
        // still identifies our pinned directory; rmdir rejects new children.
        if !node.children.is_empty() {
            let resolved_parent = confined(&self.fd, dir, libc::O_RDONLY | libc::O_DIRECTORY)?;
            if resolved_parent.metadata()?.ino() != parent.metadata()?.ino() {
                return Err(Error(409, "父目录已变化"));
            }
            mutable_parent(&parent)?;
            let current = confined(&parent, name, libc::O_PATH)?;
            if current.metadata()?.ino() != meta.ino() {
                return Err(Error(409, "目录已变化"));
            }
            check_permissions(&current)?;
        }
        let name = cs(name)?;
        let flags = if meta.is_dir() { libc::AT_REMOVEDIR } else { 0 };
        if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        *changed = true;
        self.sync_committed(&parent)
    }

    pub fn delete(&self, path: &str, expected: &str) -> Result<()> {
        self.ensure_write(path)?;
        if expected.is_empty() {
            return Err(Error(428, "需要revision"));
        }
        let target = confined(&self.fd, path, libc::O_PATH)?;
        let meta = target.metadata()?;
        // Fail closed on links and special files before comparing revisions: the
        // refusal must not depend on whether the supplied revision happened to match.
        if !(meta.is_dir() || meta.is_file() && meta.nlink() == 1) {
            return Err(Error(403, "链接或特殊文件不能删除"));
        }
        if self.digest(path, &meta, None) != expected {
            return Err(Error(409, "删除目标已变化，请刷新"));
        }
        let parent = path.rsplit_once('/').map_or(".", |(dir, _)| dir);
        mutable_parent(&confined(
            &self.fd,
            parent,
            libc::O_RDONLY | libc::O_DIRECTORY,
        )?)?;
        let plan = self.delete_plan(path, &mut 0, Instant::now())?;
        if plan.revision != expected {
            return Err(Error(409, "删除目标已变化，请刷新"));
        }
        self.commit_delete(&plan)
    }

    fn commit_delete(&self, plan: &Node) -> Result<()> {
        let mut changed = false;
        self.delete_node(plan, &mut changed).map_err(|err| {
            if changed {
                Error(202, "已删除部分或全部内容，请刷新核对，勿直接重试")
            } else {
                err
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn change_during_commit_preserves_changed_leaf_and_reports_partial_outcome() {
        let temp = tempfile::tempdir().unwrap();
        let tree = temp.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        for leaf in ["a", "b"] {
            std::fs::write(tree.join(leaf), b"before").unwrap();
        }
        let root = Root::new(File::open(temp.path()).unwrap()).unwrap();
        let plan = root.delete_plan("tree", &mut 0, Instant::now()).unwrap();
        // A content change leaves the containing directory revision untouched.
        let changed = temp.path().join(&plan.children[1].path);
        std::fs::write(&changed, b"changed after preflight").unwrap();
        assert_eq!(root.commit_delete(&plan).unwrap_err().0, 202);
        assert!(!temp.path().join(&plan.children[0].path).exists());
        assert_eq!(std::fs::read(changed).unwrap(), b"changed after preflight");
    }

    #[test]
    fn over_budget_tree_is_not_partially_deleted() {
        let temp = tempfile::tempdir().unwrap();
        let tree = temp.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        for index in 0..transfer::NODE_LIMIT {
            File::create(tree.join(index.to_string())).unwrap();
        }
        let root = Root::new(File::open(temp.path()).unwrap()).unwrap();
        let revision = root.entry("tree", true)["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(root.delete("tree", &revision).unwrap_err().0, 413);
        assert_eq!(tree.read_dir().unwrap().count(), transfer::NODE_LIMIT);
    }
}
