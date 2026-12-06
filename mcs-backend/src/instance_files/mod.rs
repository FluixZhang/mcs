//! FD-relative instance files. Never resolve user paths through canonicalize/open.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, CString},
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::MetadataExt,
    },
};
mod delete;
mod image;
pub(crate) mod squaremap_config;
pub mod nbt;
mod viewers;
pub mod transfer;
pub const TEXT_LIMIT: u64 = 1024 * 1024;
pub const UPLOAD_LIMIT: u64 = 64 * 1024 * 1024;
#[derive(Debug)]
pub struct Error(pub u16, pub &'static str);
pub type Result<T> = std::result::Result<T, Error>;
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self(
            match e.kind() {
                std::io::ErrorKind::NotFound => 404,
                std::io::ErrorKind::AlreadyExists => 409,
                _ => 403,
            },
            "文件不可访问或已变化",
        )
    }
}
pub const NBT_BACKUP_LIMIT: u64 = 20 * 1024 * 1024 - 8192;
pub fn valid(path: &str) -> Result<()> {
    if path.len() > 4096
        || path.split('/').count() > 32
        || path.contains(['\\', '\0'])
        || (!path.is_empty()
            && path
                .split('/')
                .any(|c| c.is_empty() || c == "." || c == ".." || c.chars().any(char::is_control)))
    {
        return Err(Error(400, "路径不合法"));
    }
    Ok(())
}
/// Business read-only policy, scoped to exact instance-root entries and descendants.
/// Reading/downloading is independent; filesystem and lifecycle guards still apply.
pub const READ_ONLY_PATHS: &[(&str, &str)] = &[
    (".mcs", "平台内部元数据、安装记录和操作审计由系统维护；直接修改会破坏任务状态及文件一致性，请使用对应管理功能。"),
    ("libraries", "运行依赖由服务端安装器管理；修改或删除可能导致类加载失败，请通过安装或修复流程维护。"),
    ("mods", "模组文件由模组管理维护，需要依赖检查、Bridge保护及操作审计；请在模组管理页面启用、停用或删除。"),
    ("world", "世界存档包含区块、玩家和实体数据；直接修改可能损坏存档，请通过世界管理进行备份、恢复或重置。"),
    ("server.properties", "服务配置需要专用校验；请到服务配置页面修改。世界名称 level-name 固定为 world，启动前会校验配置。"),
];
pub fn readonly_reason(path: &str) -> Option<&'static str> {
    let top = path.split('/').next().unwrap_or("");
    READ_ONLY_PATHS.iter().find_map(|(name, reason)| (*name == top).then_some(*reason))
}
pub fn protected(path: &str) -> bool { readonly_reason(path).is_some() }
pub fn writable(path: &str) -> bool { !path.is_empty() && !protected(path) }
fn cs(s: &str) -> Result<CString> {
    CString::new(s).map_err(|_| Error(400, "路径不合法"))
}
fn open_at(parent: &File, name: &str, flags: i32) -> Result<File> {
    let n = cs(name)?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            n.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            0o600,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}
pub struct Root {
    pub fd: File,
    dev: u64,
    ino: u64,
    generation: u64,
    scope: String,
}
impl Root {
    pub fn new(fd: File) -> Result<Self> {
        let m = fd.metadata()?;
        if !m.is_dir() {
            return Err(Error(403, "目录不可访问"));
        }
        let generation = pin_generation(&fd)?;
        Ok(Self { fd, dev: m.dev(), ino: m.ino(), generation, scope: String::new() })
    }
    pub fn scoped(mut self, id: &str, created_at: &str) -> Self {
        self.scope = format!("{id}:{created_at}");
        self
    }
    pub fn open(&self, path: &str) -> Result<File> {
        valid(path)?;
        self.open_internal(path)
    }
    pub(crate) fn open_view(&self, path: &str) -> Result<File> {
        let file = self.open(path)?;
        if path == "server.properties" && !file.metadata()?.is_file() {
            return Err(Error(403, "配置路径不是普通文件"));
        }
        Ok(file)
    }
    fn open_internal(&self, path: &str) -> Result<File> {
        let mut f = self.fd.try_clone()?;
        if path.is_empty() {
            return Ok(f);
        }
        let parts: Vec<_> = path.split('/').collect();
        for (i, p) in parts.iter().enumerate() {
            f = open_at(
                &f,
                p,
                if i + 1 < parts.len() {
                    libc::O_RDONLY | libc::O_DIRECTORY
                } else {
                    libc::O_PATH
                },
            )?;
            let m = f.metadata()?;
            if m.dev() != self.dev
                || (!m.is_dir() && !m.is_file())
                || (m.is_file() && m.nlink() != 1)
            {
                return Err(Error(403, "链接、特殊文件或跨设备路径不可访问"));
            }
        }
        // Reopen a kernel-pinned, validated descriptor, never a user pathname.
        f = File::open(format!("/proc/self/fd/{}", f.as_raw_fd()))?;
        Ok(f)
    }
    pub fn parent(&self, path: &str) -> Result<(File, String, String)> {
        valid(path)?;
        if path.is_empty() || protected(path) {
            return Err(Error(403, "受保护路径"));
        }
        self.edit_parent(path)
    }
    // Caller has already authorized this exact destination for its operation.
    fn edit_parent(&self, path: &str) -> Result<(File, String, String)> {
        let (p, n) = path.rsplit_once('/').unwrap_or(("", path));
        let f = self.open(p)?;
        if !f.metadata()?.is_dir() {
            return Err(Error(400, "父路径不是目录"));
        }
        check_permissions(&f)?;
        Ok((f, p.into(), n.into()))
    }
    fn digest(&self, path: &str, m: &std::fs::Metadata, bytes: Option<&[u8]>) -> String {
        let mut h = Sha256::new();
        h.update(revision_key());
        h.update(self.generation.to_be_bytes());
        h.update(self.scope.as_bytes());
        h.update(format!(
            "{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
            self.dev,
            self.ino,
            path,
            m.dev(),
            m.ino(),
            m.ctime(),
            m.ctime_nsec(),
            m.mtime(),
            m.mtime_nsec(),
            m.len()
        ));
        if let Some(b) = bytes {
            h.update(b)
        }
        format!("{:x}", h.finalize())
    }
    pub fn revision(&self, path: &str, f: &mut File, text: bool) -> Result<String> {
        let before = f.metadata()?;
        if !text {
            return Ok(self.digest(path, &before, None));
        }
        let (bytes, m) = read_stable(f)?;
        Ok(self.digest(path, &m, Some(&bytes)))
    }
    pub fn check(&self, path: &str, expected: &str, text: bool) -> Result<File> {
        if expected.is_empty() {
            return Err(Error(428, "需要revision"));
        }
        let mut f = self.open(path)?;
        if self.revision(path, &mut f, text)? != expected {
            return Err(Error(409, "文件或目录已变化，请刷新"));
        }
        Ok(f)
    }
    pub fn text(&self, path: &str) -> Result<(String, String)> {
        let mut f = self.open_view(path)?;
        let (bytes, m) = read_stable(&mut f)?;
        let revision = self.digest(path, &m, Some(&bytes));
        let content = String::from_utf8(bytes).map_err(|_| Error(415, "仅支持UTF-8文本"))?;
        validate_text(&content)?;
        if content.split('\n').any(|line| line.len() > 16 * 1024) {
            return Err(Error(413, "单行文本超过 16 KiB，请下载后使用专用工具"));
        }
        Ok((content, revision))
    }
    pub fn names(&self, path: &str, limit: usize) -> Result<(Vec<String>, bool)> {
        self.names_budget(
            path,
            limit,
            &std::sync::atomic::AtomicBool::new(false),
            std::time::Instant::now(),
        )
    }
    pub fn names_budget(
        &self,
        path: &str,
        limit: usize,
        cancel: &std::sync::atomic::AtomicBool,
        start: std::time::Instant,
    ) -> Result<(Vec<String>, bool)> {
        let f = self.open_view(path)?;
        if !f.metadata()?.is_dir() {
            return Err(Error(400, "不是目录"));
        }
        let fd = unsafe {
            libc::openat(
                f.as_raw_fd(),
                c".".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let dir = unsafe { libc::fdopendir(fd) };
        if dir.is_null() {
            unsafe { libc::close(fd) };
            return Err(Error(403, "目录不可访问"));
        }
        let mut names = Vec::new();
        let mut partial = false;
        loop {
            if cancel.load(std::sync::atomic::Ordering::Relaxed)
                || start.elapsed() > std::time::Duration::from_secs(5)
            {
                partial = true;
                break;
            }
            let e = unsafe { libc::readdir(dir) };
            if e.is_null() {
                break;
            }
            let bytes = unsafe { CStr::from_ptr((*e).d_name.as_ptr()) }.to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            if names.len() >= limit {
                partial = true;
                break;
            }
            match std::str::from_utf8(bytes) {
                Ok(n) => names.push(n.into()),
                Err(_) => {
                    partial = true;
                    break;
                }
            }
        }
        unsafe { libc::closedir(dir) };
        names.sort();
        Ok((names, partial))
    }
    pub fn entry(&self, path: &str, stopped: bool) -> Value {
        let name = path.rsplit('/').next().unwrap_or("");
        match self.open_view(path) {
            Ok(mut f) => {
                let m = match f.metadata() {
                    Ok(m) => m,
                    Err(_) => return locked(path, name),
                };
                let dir = m.is_dir();
                let write = stopped
                    && self.write_allowed(path)
                    && m.mode() & 0o7000 == 0;
                let rev = self.revision(path, &mut f, false).ok();
                json!({"path":path,"name":name,"kind":if dir{"directory"}else{"file"},"size":m.len(),"mtime":m.mtime(),"revision":rev,"readonly_reason":readonly_reason(path),"default_viewer":if dir{"info"}else{viewers::default_viewer(path)},"viewers":viewers::options(path,m.len(),dir),"capabilities":{"browse":dir,"read":!dir&&m.len()<=TEXT_LIMIT,"preview_image":path!="server.properties"&&!dir&&m.len()<=image::IMAGE_LIMIT,"download":!dir,"editable":write&&!dir&&m.len()<=TEXT_LIMIT,"create":write&&dir,"delete":write,"move":write},"reason":readonly_reason(path).unwrap_or(if write{""}else{"实例未停止或文件权限不允许修改"})})
            }
            Err(_) => locked(path, name),
        }
    }
    pub fn list(&self, path: &str, stopped: bool) -> Result<Value> {
        let (names, mut partial) = self.names(path, 10000)?;
        let mut entries = Vec::new();
        let mut bytes = 0;
        for n in names {
            let entry = self.entry(&join(path, &n), stopped);
            bytes += serde_json::to_vec(&entry)
                .map_err(|_| Error(503, "序列化失败"))?
                .len();
            if bytes > 4 * 1024 * 1024 {
                partial = true;
                break;
            }
            entries.push(entry);
        }
        let mut f = self.open_view(path)?;
        let rev = self.revision(path, &mut f, false)?;
        let mut own = self.entry(path, stopped);
        if path.is_empty() {
            own["capabilities"]["create"] = json!(stopped);
            own["reason"] = json!(if stopped { "" } else { "实例未停止，仅可查看" });
        }
        Ok(
            json!({"path":path,"revision":rev,"entries":entries,"incomplete":partial,"capabilities":own["capabilities"],"reason":own["reason"]}),
        )
    }
    pub fn write_allowed(&self, path: &str) -> bool {
        writable(path)
    }
    fn ensure_write(&self, path: &str) -> Result<()> {
        valid(path)?;
        if !self.write_allowed(path) {
            return Err(Error(403, "此路径仅允许专用流程修改"));
        }
        Ok(())
    }
    fn empty_dir(&self, path: &str, f: &File) -> Result<()> {
        if f.metadata()?.is_dir() {
            let (names, partial) = self.names(path, 1)?;
            if partial || !names.is_empty() {
                return Err(Error(409, "跨目录移动非空目录请使用剪切和粘贴"));
            }
        }
        Ok(())
    }
    pub fn create(
        &self,
        path: &str,
        expected: &str,
        directory: bool,
        mut source: Option<&mut File>,
    ) -> Result<String> {
        self.ensure_write(path)?;
        let (parent, pp, name) = self.parent(path)?;
        self.check(&pp, expected, false)?;
        let n = cs(&name)?;
        if directory {
            if unsafe { libc::mkdirat(parent.as_raw_fd(), n.as_ptr(), 0o700) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        } else {
            let temp = format!(".mcs-upload-{}", crate::operation_id("f"));
            let mut guard = Temp::new(&parent, &temp)?;
            if let Some(src) = source.as_mut() {
                src.seek(SeekFrom::Start(0))?;
                let copied = std::io::copy(&mut src.take(UPLOAD_LIMIT + 1), &mut guard.file)?;
                if copied > UPLOAD_LIMIT {
                    return Err(Error(413, "上传超过64MiB"));
                }
            }
            guard.file.sync_all()?;
            guard.commit(&parent, &name, true)?;
        }
        self.sync_committed(&parent)?;
        let mut f = self.open(path).map_err(committed)?;
        self.revision(path, &mut f, false).map_err(committed)
    }
    pub fn move_file(
        &self,
        path: &str,
        to: &str,
        expected: &str,
        dest_revision: &str,
    ) -> Result<String> {
        self.ensure_write(path)?;
        self.ensure_write(to)?;
        if to.starts_with(&format!("{path}/")) || path == to {
            return Err(Error(400, "不能原地重命名或移动，也不能移入自身子目录"));
        }
        let f = self.check(path, expected, false)?;
        check_permissions(&f)?;
        let (p, pp, n) = self.parent(path)?;
        let (d, dp, dn) = self.parent(to)?;
        // Renaming a directory entry in place neither traverses nor rewrites its children.
        // Cross-directory merges are handled by the previewed transfer workflow instead.
        if pp != dp {
            self.empty_dir(path, &f)?;
        }
        self.check(&dp, dest_revision, false)?;
        let n = cs(&n)?;
        let dn = cs(&dn)?;
        if unsafe {
            libc::renameat2(
                p.as_raw_fd(),
                n.as_ptr(),
                d.as_raw_fd(),
                dn.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        self.sync_committed(&p)?;
        self.sync_committed(&d)?;
        let mut f = self.open(to).map_err(committed)?;
        self.revision(to, &mut f, false).map_err(committed)
    }
    pub fn edit(&self, path: &str, expected: &str, content: &str) -> Result<String> {
        self.editor_source(path, false)?;
        self.replace_text(path, expected, content)
    }
    pub fn edit_world_text(&self, path: &str, expected: &str, content: &str) -> Result<String> {
        self.editor_source(path, true)?;
        self.replace_text(path, expected, content)
    }
    pub fn authorize_editor(&self, path: &str, world: bool) -> Result<()> {
        valid(path)?;
        if world {
            if !path.starts_with("world/") { return Err(Error(403, "仅允许编辑世界目录内的文件")); }
        } else { self.ensure_write(path)?; }
        Ok(())
    }
    pub fn editor_source(&self, path: &str, world: bool) -> Result<File> {
        self.authorize_editor(path, world)?;
        if world && path.rsplit('/').next() == Some("session.lock") {
            return Err(Error(403, "世界会话锁仅可查看"));
        }
        let (parent, _, _) = self.edit_parent(path)?;
        if parent.metadata()?.mode() & 0o222 == 0 { return Err(Error(403, "目录只读")); }
        let f = self.open(path)?;
        let m = f.metadata()?;
        check_permissions(&f)?;
        check_editor_attributes(&f)?;
        if !m.is_file() || m.mode() & 0o200 == 0 || m.uid() != unsafe { libc::geteuid() } {
            return Err(Error(403, "需要可写的普通文件"));
        }
        Ok(f)
    }
    fn replace_text(&self, path: &str, expected: &str, content: &str) -> Result<String> {
        validate_text(content)?;
        let old = self.check(path, expected, true)?;
        if old.metadata()?.mode() & 0o7000 != 0 {
            return Err(Error(403, "特殊权限文件只读"));
        }
        let (before, actual_revision) = self.text(path)?;
        if actual_revision != expected {
            return Err(Error(409, "文件已变化，请刷新"));
        }
        if newline(&before) == "mixed"
            || newline(content) == "mixed"
            || before.starts_with('\u{feff}') != content.starts_with('\u{feff}')
            || (before.contains('\n')
                && content.contains('\n')
                && newline(&before) != newline(content))
        {
            return Err(Error(415, "必须保留BOM与换行格式，混合换行只读"));
        }
        if content.split('\n').any(|line| line.len() > 16 * 1024) { return Err(Error(413, "单行文本超过 16 KiB")); }
        self.backup(path, expected, before.as_bytes())?;
        self.replace_existing(path, expected, content.as_bytes(), &old, true)
    }
    pub fn edit_nbt(&self, edit: &nbt::Edit, world: bool) -> Result<String> {
        let prepared = self.prepare_nbt_edit_target(
            edit,
            world,
            &std::sync::atomic::AtomicBool::new(false),
            std::time::Instant::now(),
        )?;
        let mut old = self.editor_source(&prepared.target_path, world)?;
        let (original, meta) = read_stable_limit(&mut old, NBT_BACKUP_LIMIT, "NBT 文件超过编辑备份限额")?;
        if self.digest(&prepared.target_path, &meta, None) != prepared.target_revision { return Err(Error(409, "文件已变化，请刷新")); }
        self.check(&prepared.target_path, &prepared.target_revision, false)?;
        self.backup(&prepared.target_path, &prepared.target_revision, &original)?;
        let rev = self.replace_existing(&prepared.target_path, &prepared.target_revision, &prepared.bytes, &old, false)?;
        if let Some(ext_path) = prepared.remove_external {
            if let Ok(mut ext_file) = self.editor_source(&ext_path, world) {
                if let Ok((ext_bytes, ext_meta)) = read_stable_limit(&mut ext_file, NBT_BACKUP_LIMIT, "NBT 文件超过编辑备份限额") {
                    let ext_rev = self.digest(&ext_path, &ext_meta, None);
                    let _ = self.backup(&ext_path, &ext_rev, &ext_bytes);
                    if let Ok((parent, _, name)) = self.edit_parent(&ext_path) {
                        if let Ok(c_name) = cs(&name) {
                            if unsafe { libc::unlinkat(parent.as_raw_fd(), c_name.as_ptr(), 0) } == 0 {
                                let _ = parent.sync_all();
                            }
                        }
                    }
                }
            }
        }
        Ok(rev)
    }
    fn replace_existing(&self, path: &str, expected: &str, bytes: &[u8], old: &File, text: bool) -> Result<String> {
        let (p, parent_path, n) = self.edit_parent(path)?;
        let temp = format!(".mcs-edit-{}", crate::operation_id("f"));
        let mut guard = Temp::new(&p, &temp)?;
        guard.file.write_all(bytes)?;
        let previous = old.metadata()?;
        // A parent default ACL may have been inherited by this fresh inode.
        check_editor_attributes(&guard.file)?;
        let staged = guard.file.metadata()?;
        if (previous.uid(), previous.gid()) != (staged.uid(), staged.gid()) &&
            unsafe { libc::fchown(guard.file.as_raw_fd(), previous.uid(), previous.gid()) } != 0 {
            return Err(Error(403, "无法保留原文件归属"));
        }
        if unsafe { libc::fchmod(guard.file.as_raw_fd(), previous.mode() & 0o777) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        guard.file.sync_all()?;
        let parent = self.open(&parent_path)?.metadata()?;
        let pinned = p.metadata()?;
        if parent.dev() != pinned.dev() || parent.ino() != pinned.ino() { return Err(Error(409, "父目录已变化")); }
        self.check(path, expected, text)?;
        guard.commit(&p, &n, false)?;
        self.sync_committed(&p)?;
        let mut f = self.open(path).map_err(committed)?;
        self.revision(path, &mut f, text).map_err(committed)
    }
    fn sync_committed(&self, directory: &File) -> Result<()> {
        #[cfg(test)]
        {
            let mut failure = FAIL_FINAL_SYNC.lock().unwrap();
            if *failure == Some((self.dev, self.ino)) {
                *failure = None;
                return Err(committed(()));
            }
        }
        directory.sync_all().map_err(committed)
    }
    #[cfg(test)]
    pub(crate) fn fail_next_finalize(&self) {
        *FAIL_FINAL_SYNC.lock().unwrap() = Some((self.dev, self.ino));
    }
    fn private_dir(&self, name: &str) -> Result<File> {
        for (parent, child) in [("", ".mcs"), (".mcs", name)] {
            let p = self.open_internal(parent)?;
            let n = cs(child)?;
            let rc = unsafe { libc::mkdirat(p.as_raw_fd(), n.as_ptr(), 0o700) };
            if rc != 0
                && std::io::Error::last_os_error().kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        let p = self.open_internal(&format!(".mcs/{name}"))?;
        let m = p.metadata()?;
        if !m.is_dir() || m.mode() & 0o077 != 0 || m.uid() != unsafe { libc::geteuid() } {
            return Err(Error(403, "内部目录权限不安全"));
        }
        Ok(p)
    }
    pub fn staging(&self) -> Result<File> {
        let p = self.private_dir("file-staging")?;
        Ok(tempfile::tempfile_in(format!(
            "/proc/self/fd/{}",
            p.as_raw_fd()
        ))?)
    }
    fn backup(&self, path: &str, revision: &str, content: &[u8]) -> Result<()> {
        // Self-describing bundles: first line JSON manifest, then exact original
        // source bytes. FIFO retention, <=3 versions/path, <=20MiB/instance.
        let p = self.private_dir("file-editor")?;
        let key = format!("{:x}", Sha256::digest(path.as_bytes()));
        let operation = crate::operation_id("backup");
        let header = format!(
            "{}\n",
            json!({"path":path,"revision":revision,"operation_id":operation,"bytes":content.len(),"sha256":format!("{:x}",Sha256::digest(content))})
        );
        if header.len() > 8192 { return Err(Error(413, "备份清单超过限额")); }
        let size = (header.len() + content.len()) as u64;
        let mut files = Vec::new();
        let mut total = 0u64;
        for e in std::fs::read_dir(format!("/proc/self/fd/{}", p.as_raw_fd()))? {
            let e = e?;
            let name = e
                .file_name()
                .into_string()
                .map_err(|_| Error(403, "备份目录存在未知文件"))?;
            if !name.ends_with(".bak") || files.len() >= 1024 {
                return Err(Error(413, "备份目录超过限制"));
            }
            let f = open_at(&p, &name, libc::O_RDONLY)?;
            let m = f.metadata()?;
            if !m.is_file() || m.nlink() != 1 || m.mode() & 0o077 != 0 {
                return Err(Error(403, "备份文件不安全"));
            }
            total = total.saturating_add(m.len());
            files.push((m.mtime(), m.mtime_nsec(), name, m.len()));
        }
        files.sort();
        let mut count = files.len();
        let mut same = files.iter().filter(|x| x.2.starts_with(&key)).count();
        for (_, _, name, len) in files {
            if count < 1024 && total.saturating_add(size) <= 20 * 1024 * 1024 && (!name.starts_with(&key) || same < 3) {
                continue;
            }
            let n = cs(&name)?;
            if unsafe { libc::unlinkat(p.as_raw_fd(), n.as_ptr(), 0) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            count -= 1;
            total = total.saturating_sub(len);
            if name.starts_with(&key) {
                same -= 1
            }
        }
        if total.saturating_add(size) > 20 * 1024 * 1024 {
            return Err(Error(413, "备份配额不足"));
        }
        let name = format!("{key}-{operation}.bak");
        let temp = format!(".backup-{operation}");
        let mut g = Temp::new(&p, &temp)?;
        g.file.write_all(header.as_bytes())?;
        g.file.write_all(content)?;
        g.file.sync_all()?;
        g.commit(&p, &name, true)?;
        p.sync_all()?;
        Ok(())
    }
    /// Accounting must not consume/evict the bounded interactive revision leases.
    pub fn backup_bytes_at(fd: File) -> Result<u64> {
        let metadata = fd.metadata()?;
        if !metadata.is_dir() {
            return Err(Error(403, "实例目录不可访问"));
        }
        let root = Self {
            fd, dev: metadata.dev(), ino: metadata.ino(), generation: 0,
            scope: String::new(),
        };
        root.backup_bytes()
    }
    pub fn backup_bytes(&self) -> Result<u64> {
        let dir = match self.open_internal(".mcs/file-editor") {
            Ok(dir) => dir,
            Err(Error(404, _)) => return Ok(0),
            Err(error) => return Err(error),
        };
        let mut total = 0u64;
        for (index, entry) in std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))?.enumerate() {
            if index >= 1024 {
                return Err(Error(413, "备份条目超过限制"));
            }
            let name = entry?.file_name().into_string()
                .map_err(|_| Error(403, "备份目录不可访问"))?;
            let file = open_at(&dir, &name, libc::O_PATH)?;
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.nlink() != 1 || metadata.dev() != self.dev {
                return Err(Error(403, "备份目录不安全"));
            }
            total = total.saturating_add(metadata.len());
        }
        Ok(total)
    }
}
pub fn join(p: &str, n: &str) -> String {
    if p.is_empty() {
        n.into()
    } else {
        format!("{p}/{n}")
    }
}
pub fn newline(s: &str) -> &'static str {
    let crlf = s.matches("\r\n").count();
    let lf = s.matches('\n').count();
    if (crlf > 0 && crlf != lf) || s.replace("\r\n", "").contains('\r') {
        "mixed"
    } else if crlf > 0 {
        "crlf"
    } else {
        "lf"
    }
}
pub fn validate_text(s: &str) -> Result<()> {
    if s.len() as u64 > TEXT_LIMIT || s.lines().count() > 50000 {
        return Err(Error(413, "文本超过限制"));
    }
    if s.chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(Error(415, "不支持二进制文本"));
    }
    Ok(())
}
fn locked(p: &str, n: &str) -> Value {
    json!({"path":p,"name":n,"kind":"restricted","size":0,"revision":null,"capabilities":{"browse":false,"read":false,"preview_image":false,"download":false,"editable":false,"create":false,"delete":false,"move":false},"reason":"受保护或不可访问"})
}
struct Temp {
    parent: File,
    name: CString,
    file: File,
    committed: bool,
}
impl Temp {
    fn new(p: &File, n: &str) -> Result<Self> {
        Ok(Self {
            parent: p.try_clone()?,
            name: cs(n)?,
            file: open_at(p, n, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?,
            committed: false,
        })
    }
    fn commit(&mut self, p: &File, n: &str, noreplace: bool) -> Result<()> {
        let n = cs(n)?;
        if unsafe {
            libc::renameat2(
                self.parent.as_raw_fd(),
                self.name.as_ptr(),
                p.as_raw_fd(),
                n.as_ptr(),
                if noreplace { libc::RENAME_NOREPLACE } else { 0 },
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        self.committed = true;
        Ok(())
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        if !self.committed {
            unsafe { libc::unlinkat(self.parent.as_raw_fd(), self.name.as_ptr(), 0) };
        }
    }
}
fn read_stable(f: &mut File) -> Result<(Vec<u8>, std::fs::Metadata)> {
    read_stable_limit(f, TEXT_LIMIT, "文本超过1MiB")
}
pub(crate) fn read_stable_limit(f: &mut File, limit: u64, too_large: &'static str) -> Result<(Vec<u8>, std::fs::Metadata)> {
    let before = f.metadata()?;
    if !before.is_file() {
        return Err(Error(415, "不是普通文本文件"));
    }
    if before.len() > limit {
        return Err(Error(413, too_large));
    }
    f.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    (&mut *f).take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(Error(413, too_large));
    }
    if stamp(&before) != stamp(&f.metadata()?) || bytes.len() as u64 != before.len() {
        return Err(Error(409, "读取期间文件已变化"));
    }
    Ok((bytes, before))
}
fn stamp(m: &std::fs::Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        m.dev(),
        m.ino(),
        m.len(),
        m.ctime(),
        m.ctime_nsec(),
        m.mtime(),
        m.mtime_nsec(),
    )
}
fn revision_key() -> &'static [u8; 32] {
    static KEY: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    KEY.get_or_init(|| {
        let mut key = [0; 32];
        File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut key))
            .expect("OS randomness unavailable");
        key
    })
}
// Replacing the inode must not discard an access ACL, security capability, or
// user metadata, nor grant an inherited ACL when restoring the mode. We don't
// implement xattr copying; fail closed on files that require it.
fn check_editor_attributes(f: &File) -> Result<()> {
    let count = unsafe { libc::flistxattr(f.as_raw_fd(), std::ptr::null_mut(), 0) };
    if count == 0 { return Ok(()); }
    if count < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOTSUP) {
        return Ok(());
    }
    Err(Error(403, "扩展权限或属性文件仅可查看"))
}
fn check_permissions(f: &File) -> Result<()> {
    let m = f.metadata()?;
    if m.mode() & 0o7000 != 0 {
        return Err(Error(403, "特殊权限文件只读"));
    }
    Ok(())
}
fn committed<T>(_: T) -> Error {
    Error(202, "文件已提交但持久性或新版本未确认，请刷新核对")
}
// Bounded incarnation leases prevent inode reuse while a revision is live.
// Eviction invalidates that root's old revisions; restart rotates the key.
fn pin_generation(fd: &File) -> Result<u64> {
    type Lease = (u64, u64, u64, File);
    static LEASES: std::sync::Mutex<std::collections::VecDeque<Lease>> =
        std::sync::Mutex::new(std::collections::VecDeque::new());
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let m = fd.metadata()?;
    let mut leases = LEASES.lock().map_err(|_| Error(503, "身份缓存不可用"))?;
    if let Some(index) = leases.iter().position(|l| l.0 == m.dev() && l.1 == m.ino()) {
        let lease = leases.remove(index).unwrap();
        let generation = lease.2;
        leases.push_back(lease);
        return Ok(generation);
    }
    let generation = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if leases.len() >= 128 {
        leases.pop_front();
    }
    leases.push_back((m.dev(), m.ino(), generation, fd.try_clone()?));
    Ok(generation)
}
#[cfg(test)]
static FAIL_FINAL_SYNC: std::sync::Mutex<Option<(u64, u64)>> = std::sync::Mutex::new(None);
#[cfg(test)]
mod tests;
