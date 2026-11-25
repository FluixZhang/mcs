//! The caller owns the stopped-instance lifecycle/write lease for apply through
//! commit or rollback. Paths are fixed and rooted at a pinned instance fd.
use super::*;
#[cfg(test)]
mod tests;
mod yaml;
const PATH: &str = "squaremap/config.yml";
const DIR: &str = "squaremap";
const NAME: &str = "config.yml";
fn write_lock(root: &Root) -> Result<File> {
    let d = open_at(&root.fd, ".", libc::O_RDONLY | libc::O_DIRECTORY)?;
    d.try_lock()
        .map_err(|_| Error(409, "squaremap 配置正在修改"))?;
    Ok(d)
}
pub(crate) struct Preview {
    pub view: Value,
    pub revision: String,
}
struct Plan {
    preview: Preview,
    file_revision: Option<String>,
    before: Option<String>,
    after: String,
    directory: Option<File>,
}
#[derive(Debug)]
pub(crate) struct Undo {
    change: Option<Change>,
}
#[derive(Debug)]
struct Change {
    original: Option<String>,
    installed: String,
    directory: File,
    created_dir: bool,
}
fn stale() -> Error {
    Error(409, "squaremap 配置已变化，请重新预览")
}
fn directory(root: &Root) -> Result<Option<File>> {
    match root.open(DIR) {
        Ok(d) if d.metadata()?.is_dir() => Ok(Some(d)),
        Ok(_) => Err(Error(403, "squaremap 路径不是目录")),
        Err(Error(404, _)) => Ok(None),
        Err(e) => Err(e),
    }
}
fn check_dir(root: &Root, pinned: &File) -> Result<()> {
    let d = root.open(DIR)?.metadata()?;
    let p = pinned.metadata()?;
    if (p.dev(), p.ino()) != (d.dev(), d.ino()) {
        return Err(stale());
    }
    Ok(())
}
fn parent_identity(root: &Root, d: Option<&File>) -> Result<String> {
    let identity = d
        .map(File::metadata)
        .transpose()?
        .map(|m| (m.dev(), m.ino()));
    // Ignore unrelated sibling churn (jar staging), not replacement of the parent.
    Ok(format!(
        "{}:{}:{}:{identity:?}",
        root.generation, root.ino, root.scope
    ))
}
fn plan(root: &Root) -> Result<Plan> {
    let directory = directory(root)?;
    let before = match directory.as_ref() {
        Some(_) => match root.open(PATH) {
            Ok(mut f) => {
                let (buf, m) = read_stable_limit(&mut f, 256 * 1024, "squaremap 配置过大")?;
                let rev = root.digest(PATH, &m, Some(&buf));
                let s =
                    String::from_utf8(buf).map_err(|_| Error(415, "squaremap 配置不是 UTF-8"))?;
                Some((s, rev))
            }
            Err(Error(404, _)) => None,
            Err(e) => return Err(e),
        },
        None => None,
    };
    let (before, file_revision) = before.map_or((None, None), |(s, r)| (Some(s), Some(r)));
    let revision = format!(
        "{}:{}",
        parent_identity(root, directory.as_ref())?,
        file_revision.as_deref().unwrap_or("absent")
    );
    let (after, changes) = yaml::patch(before.as_deref().unwrap_or(""))?;
    let action = if before.is_none() {
        "create"
    } else if changes.is_empty() {
        "unchanged"
    } else {
        "update"
    };
    if action != "unchanged" {
        let p = directory.as_ref().unwrap_or(&root.fd);
        check_permissions(p)?;
        if p.metadata()?.mode() & 0o222 == 0 {
            return Err(Error(403, "配置目录只读"));
        }
        if before.is_some() {
            root.editor_source(PATH, false)?;
        }
    }
    if let Some(d) = &directory {
        check_dir(root, d)?;
    }
    Ok(Plan {
        preview: Preview {
            view: json!({"path":PATH,"action":action,"changes":changes}),
            revision,
        },
        file_revision,
        before,
        after,
        directory,
    })
}
pub(crate) fn preview(root: &Root) -> Result<Preview> {
    Ok(plan(root)?.preview)
}
// Never unlink an existing or separately populated directory as cleanup.
fn remove_created_dir(root: &Root, d: &File) -> Result<()> {
    check_dir(root, d)?;
    if unsafe {
        libc::unlinkat(
            root.fd.as_raw_fd(),
            c"squaremap".as_ptr(),
            libc::AT_REMOVEDIR,
        )
    } != 0
    {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOTEMPTY) {
            return Ok(());
        }
        return Err(error.into());
    }
    root.fd.sync_all()?;
    Ok(())
}
pub(crate) fn apply(root: &Root, expected: &str) -> Result<Undo> {
    apply_with_sync(root, expected, |d| root.sync_committed(d))
}
fn apply_with_sync(
    root: &Root,
    expected: &str,
    sync: impl FnOnce(&File) -> Result<()>,
) -> Result<Undo> {
    let _guard = write_lock(root)?;
    let Plan {
        preview,
        file_revision,
        before,
        after,
        directory,
    } = plan(root)?;
    if preview.revision != expected {
        return Err(stale());
    }
    if before.as_ref() == Some(&after) {
        return Ok(Undo { change: None });
    }
    let created_dir = directory.is_none();
    let d = match directory {
        Some(d) => d,
        None => {
            if unsafe { libc::mkdirat(root.fd.as_raw_fd(), c"squaremap".as_ptr(), 0o700) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            root.open(DIR)?
        }
    };
    let result = publish(root, &d, file_revision.as_deref(), &after);
    let installed = match result {
        Ok(r) => r,
        Err(e) => {
            if created_dir {
                let _ = remove_created_dir(root, &d);
            }
            return Err(e);
        }
    };
    let undo = Undo {
        change: Some(Change {
            original: before,
            installed,
            directory: d,
            created_dir,
        }),
    };
    let c = undo.change.as_ref().unwrap();
    if sync(&c.directory).is_err() || (created_dir && root.fd.sync_all().is_err()) {
        undo_inner(root, undo)?;
        return Err(Error(503, "配置未能持久化，已撤销"));
    }
    Ok(undo)
}
fn publish(root: &Root, d: &File, expected: Option<&str>, text: &str) -> Result<String> {
    let mut t = Temp::new(d, &format!(".mcs-squaremap-{}", crate::operation_id("f")))?;
    t.file.write_all(text.as_bytes())?;
    check_editor_attributes(&t.file)?;
    if let Some(e) = expected {
        let old = root.editor_source(PATH, false)?;
        let m = old.metadata()?;
        if root.check(PATH, e, true)?.metadata()?.ino() != m.ino() {
            return Err(stale());
        }
        if m.gid() != t.file.metadata()?.gid()
            && unsafe { libc::fchown(t.file.as_raw_fd(), m.uid(), m.gid()) } != 0
        {
            return Err(Error(403, "无法保留配置归属"));
        }
        if unsafe { libc::fchmod(t.file.as_raw_fd(), m.mode() & 0o777) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    t.file.sync_all()?;
    check_dir(root, d)?;
    if let Some(e) = expected {
        // Linux rename has no revision predicate. Exchange instead of blindly
        // overwriting: the displaced entry remains recoverable while we verify
        // what actually occupied NAME, including a last-instant substitution.
        let (old, meta) = checked_source(root, e)?;
        exchange(d, &t.name)?;
        if !displaced_matches(d, &t.name, &old, &meta) {
            // Never let Temp::drop discard another writer's displaced file.
            t.committed = true;
            if same_entry(d, NAME, &t.file) {
                exchange(d, &t.name)?;
                t.committed = false;
            }
            return Err(stale());
        }
        // t.name now holds the verified original, unlinked on drop.
    } else {
        t.commit(d, NAME, true)?;
    }
    check_dir(root, d)?;
    if !same_entry(d, NAME, &t.file) {
        return Err(stale());
    }
    // Bind undo to the inode WE installed, never adopt a concurrent replacement.
    Ok(root.digest(
        PATH,
        &t.file.metadata().map_err(committed)?,
        Some(text.as_bytes()),
    ))
}
fn checked_source(root: &Root, expected: &str) -> Result<(String, std::fs::Metadata)> {
    let mut f = root.open(PATH)?;
    let (bytes, m) = read_stable_limit(&mut f, 256 * 1024, "squaremap 配置过大")?;
    if root.digest(PATH, &m, Some(&bytes)) != expected {
        return Err(stale());
    }
    Ok((String::from_utf8(bytes).map_err(|_| stale())?, m))
}
fn same_entry(d: &File, name: &str, f: &File) -> bool {
    let observed = open_at(d, name, libc::O_PATH).and_then(|entry| Ok(entry.metadata()?));
    matches!((observed,f.metadata()),(Ok(a),Ok(b)) if (a.dev(),a.ino())==(b.dev(),b.ino()))
}
fn displaced_matches(d: &File, name: &CStr, original: &str, expected: &std::fs::Metadata) -> bool {
    let Ok(name) = name.to_str() else {
        return false;
    };
    let Ok(pinned) = open_at(d, name, libc::O_PATH) else {
        return false;
    };
    let Ok(m) = pinned.metadata() else {
        return false;
    };
    // rename changes ctime; compare the other identity/permission fields and bytes.
    let id = |m: &std::fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.mode(),
            m.nlink(),
            m.uid(),
            m.gid(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
        )
    };
    if id(&m) != id(expected) {
        return false;
    }
    let Ok(mut f) = File::open(format!("/proc/self/fd/{}", pinned.as_raw_fd())) else {
        return false;
    };
    check_editor_attributes(&f).is_ok()
        && read_stable_limit(&mut f, 256 * 1024, "squaremap 配置过大")
            .is_ok_and(|(bytes, _)| bytes == original.as_bytes())
}
fn exchange(d: &File, other: &CStr) -> Result<()> {
    if unsafe {
        libc::renameat2(
            d.as_raw_fd(),
            other.as_ptr(),
            d.as_raw_fd(),
            c"config.yml".as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
pub(crate) fn rollback(root: &Root, undo: Undo) -> Result<()> {
    let _guard = write_lock(root)?;
    undo_inner(root, undo)
}
fn undo_inner(root: &Root, undo: Undo) -> Result<()> {
    let Some(Change {
        original,
        installed,
        directory,
        created_dir,
    }) = undo.change
    else {
        return Ok(());
    };
    check_dir(root, &directory)?;
    if let Some(text) = original {
        publish(root, &directory, Some(&installed), &text)?;
    } else {
        let (old, meta) = checked_source(root, &installed)?;
        let moved = cs(&format!(".mcs-squaremap-{}", crate::operation_id("undo")))?;
        let move_if_absent = |from: &CStr, to: &CStr| -> Result<()> {
            if unsafe {
                libc::renameat2(
                    directory.as_raw_fd(),
                    from.as_ptr(),
                    directory.as_raw_fd(),
                    to.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            } != 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok(())
        };
        move_if_absent(c"config.yml", &moved)?;
        if !displaced_matches(&directory, &moved, &old, &meta) {
            move_if_absent(&moved, c"config.yml")?;
            return Err(stale());
        }
        if unsafe { libc::unlinkat(directory.as_raw_fd(), moved.as_ptr(), 0) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    directory.sync_all()?;
    if created_dir {
        remove_created_dir(root, &directory)?;
    }
    Ok(())
}
