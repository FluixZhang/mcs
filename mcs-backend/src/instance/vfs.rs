use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use thiserror::Error;
use tokio::fs::{self, File};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};
use tracing::debug;

#[derive(Debug, Error)]
pub enum VfsError {
    #[error("Path traversal attack detected: '{requested}' escapes instance sandbox")]
    PathTraversal { requested: String },

    #[error("Symlink escape detected: '{path}' targets outside instance sandbox ('{target}')")]
    SymlinkEscape { path: String, target: String },

    #[error("Protected file/directory cannot be modified: '{path}'")]
    ProtectedPath { path: String },

    #[error("File not found: '{path}'")]
    NotFound { path: String },

    #[error("Path is a directory, expected file: '{path}'")]
    IsADirectory { path: String },

    #[error("Path is a file, expected directory: '{path}'")]
    NotADirectory { path: String },

    #[error(
        "File size exceeds maximum readable threshold ({} > {})",
        crate::foundation_cache::format_bytes(*size),
        crate::foundation_cache::format_bytes(*limit)
    )]
    FileTooLarge { size: u64, limit: u64 },

    #[error("Target path already exists: '{path}'")]
    AlreadyExists { path: String },

    #[error("IO error on '{path}': {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

/// 文件条目元数据
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VfsEntry {
    pub name: String,
    pub relative_path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size_bytes: u64,
    pub modified_timestamp_secs: u64,
    pub extension: Option<String>,
    pub is_editable_text: bool,
}

/// 针对单实例的虚拟文件系统门面
#[derive(Debug, Clone)]
pub struct InstanceVfs {
    /// 规范化后的实例物理根目录
    canonical_root: PathBuf,
}

impl InstanceVfs {
    /// 基于实例根目录构造 VFS 实例。根目录必须存在。
    pub fn new<P: AsRef<Path>>(root: P) -> Result<Self, VfsError> {
        let path = root.as_ref();
        let canonical_root = std::fs::canonicalize(path).map_err(|e| VfsError::Io {
            path: path.display().to_string(),
            source: e,
        })?;

        Ok(Self { canonical_root })
    }

    /// 获取规范化根目录路径
    pub fn root(&self) -> &Path {
        &self.canonical_root
    }

    /// 核心安全解析：将用户传入的相对路径解析为物理路径，并严密校验沙箱边界与符号链接
    pub fn resolve_path<P: AsRef<Path>>(&self, relative_path: P) -> Result<PathBuf, VfsError> {
        let rel = relative_path.as_ref();

        // 1. 防范绝对路径与空路径规范化
        let stripped = if rel.is_absolute() {
            rel.strip_prefix("/").unwrap_or(rel)
        } else {
            rel
        };

        // 2. 防范明显的 .. 路径穿越攻击
        for component in stripped.components() {
            match component {
                std::path::Component::ParentDir => {
                    return Err(VfsError::PathTraversal {
                        requested: rel.display().to_string(),
                    });
                }
                std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                    return Err(VfsError::PathTraversal {
                        requested: rel.display().to_string(),
                    });
                }
                _ => {}
            }
        }

        let full_target = self.canonical_root.join(stripped);

        // 3. 检查路径是否已经存在。如果已存在，通过 canonicalize 彻底展开符号链接核验
        if full_target.exists() || full_target.is_symlink() {
            let canonical = std::fs::canonicalize(&full_target).map_err(|e| VfsError::Io {
                path: full_target.display().to_string(),
                source: e,
            })?;

            if !canonical.starts_with(&self.canonical_root) {
                return Err(VfsError::SymlinkEscape {
                    path: rel.display().to_string(),
                    target: canonical.display().to_string(),
                });
            }
            Ok(canonical)
        } else {
            // 如果尚不存在（比如新建文件/写入新文件），对其父目录进行边界核验
            if let Some(parent) = full_target.parent() {
                if parent.exists() {
                    let canonical_parent = std::fs::canonicalize(parent).map_err(|e| VfsError::Io {
                        path: parent.display().to_string(),
                        source: e,
                    })?;
                    if !canonical_parent.starts_with(&self.canonical_root) {
                        return Err(VfsError::SymlinkEscape {
                            path: rel.display().to_string(),
                            target: canonical_parent.display().to_string(),
                        });
                    }
                }
            }
            Ok(full_target)
        }
    }

    /// 校验是否为受系统保护的路径（如内部元数据目录 .mcs 等）
    fn check_protected<P: AsRef<Path>>(&self, path: P) -> Result<(), VfsError> {
        let p = path.as_ref();
        let rel = p.strip_prefix(&self.canonical_root).unwrap_or(p);
        let first_comp = rel.components().next();
        if let Some(std::path::Component::Normal(name)) = first_comp {
            let name_str = name.to_string_lossy();
            if name_str.starts_with(".mcs") {
                return Err(VfsError::ProtectedPath {
                    path: rel.display().to_string(),
                });
            }
        }
        Ok(())
    }

    /// 1. 列出指定相对路径目录下的所有文件条目
    pub async fn list_dir<P: AsRef<Path>>(&self, relative_path: P) -> Result<Vec<VfsEntry>, VfsError> {
        let target = self.resolve_path(&relative_path)?;

        if !target.is_dir() {
            return Err(VfsError::NotADirectory {
                path: relative_path.as_ref().display().to_string(),
            });
        }

        let mut read_dir = fs::read_dir(&target).await.map_err(|e| VfsError::Io {
            path: target.display().to_string(),
            source: e,
        })?;

        let mut entries = Vec::new();
        while let Some(entry) = read_dir.next_entry().await.map_err(|e| VfsError::Io {
            path: target.display().to_string(),
            source: e,
        })? {
            let path = entry.path();
            let file_name = entry.file_name().to_string_lossy().to_string();

            // 过滤内部元数据目录如 .mcs
            if file_name.starts_with(".mcs") {
                continue;
            }

            let symlink = entry.file_type().await.map(|ft| ft.is_symlink()).unwrap_or(false);
            let metadata = entry.metadata().await.map_err(|e| VfsError::Io {
                path: path.display().to_string(),
                source: e,
            })?;

            let is_dir = metadata.is_dir();
            let size_bytes = if is_dir { 0 } else { metadata.len() };
            let modified_timestamp_secs = metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);

            let extension = path.extension().and_then(|s| s.to_str()).map(|s| s.to_lowercase());
            let is_editable_text = !is_dir && is_text_editable_extension(extension.as_deref());

            let rel_from_root = path
                .strip_prefix(&self.canonical_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .to_string();

            entries.push(VfsEntry {
                name: file_name,
                relative_path: rel_from_root,
                is_dir,
                is_symlink: symlink,
                size_bytes,
                modified_timestamp_secs,
                extension,
                is_editable_text,
            });
        }

        // 排序：目录在前，按名称字母顺序升序排列
        entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        });

        Ok(entries)
    }

    /// 2. 读取文本文件内容（带大小限制保护，默认最大 5MB）
    pub async fn read_text<P: AsRef<Path>>(
        &self,
        relative_path: P,
        max_bytes_limit: Option<u64>,
    ) -> Result<String, VfsError> {
        let target = self.resolve_path(&relative_path)?;

        if target.is_dir() {
            return Err(VfsError::IsADirectory {
                path: relative_path.as_ref().display().to_string(),
            });
        }

        let metadata = fs::metadata(&target).await.map_err(|e| VfsError::Io {
            path: target.display().to_string(),
            source: e,
        })?;

        let limit = max_bytes_limit.unwrap_or(5 * 1024 * 1024); // 默认 5MB
        if metadata.len() > limit {
            return Err(VfsError::FileTooLarge {
                size: metadata.len(),
                limit,
            });
        }

        let bytes = fs::read(&target).await.map_err(|e| VfsError::Io {
            path: target.display().to_string(),
            source: e,
        })?;

        // 尝试以 UTF-8 读取，如果包含非 UTF-8 字符则有损转换
        Ok(String::from_utf8_lossy(&bytes).to_string())
    }

    /// 3. 读取日志文件末尾的 N 行（针对大型 latest.log 等日志）
    pub async fn read_tail_lines<P: AsRef<Path>>(
        &self,
        relative_path: P,
        max_lines: usize,
    ) -> Result<Vec<String>, VfsError> {
        let target = self.resolve_path(&relative_path)?;
        if target.is_dir() {
            return Err(VfsError::IsADirectory {
                path: relative_path.as_ref().display().to_string(),
            });
        }

        let mut file = File::open(&target).await.map_err(|e| VfsError::Io {
            path: target.display().to_string(),
            source: e,
        })?;

        let metadata = file.metadata().await.map_err(|e| VfsError::Io {
            path: target.display().to_string(),
            source: e,
        })?;

        let file_len = metadata.len();
        if file_len == 0 {
            return Ok(Vec::new());
        }

        // 最多读取末尾 1MB 数据进行行分割
        let read_size = file_len.min(1024 * 1024);
        let seek_pos = file_len - read_size;
        file.seek(SeekFrom::Start(seek_pos)).await.map_err(|e| VfsError::Io {
            path: target.display().to_string(),
            source: e,
        })?;

        let mut buffer = vec![0u8; read_size as usize];
        file.read_exact(&mut buffer).await.map_err(|e| VfsError::Io {
            path: target.display().to_string(),
            source: e,
        })?;

        let text = String::from_utf8_lossy(&buffer);
        let lines: Vec<&str> = text.lines().collect();

        let start_idx = if lines.len() > max_lines {
            lines.len() - max_lines
        } else {
            0
        };

        Ok(lines[start_idx..].iter().map(|s| s.to_string()).collect())
    }

    /// 4. 原子安全写入文本内容（先写临时文件再 rename）
    pub async fn write_text<P: AsRef<Path>>(&self, relative_path: P, content: &str) -> Result<(), VfsError> {
        let target = self.resolve_path(&relative_path)?;
        self.check_protected(&target)?;

        if let Some(parent) = target.parent() {
            if !parent.exists() {
                fs::create_dir_all(parent).await.map_err(|e| VfsError::Io {
                    path: parent.display().to_string(),
                    source: e,
                })?;
            }
        }

        let temp_file_name = format!(
            ".tmp_{}_{}",
            target.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        );
        let temp_target = target.with_file_name(temp_file_name);

        let mut file = File::create(&temp_target).await.map_err(|e| VfsError::Io {
            path: temp_target.display().to_string(),
            source: e,
        })?;

        file.write_all(content.as_bytes()).await.map_err(|e| VfsError::Io {
            path: temp_target.display().to_string(),
            source: e,
        })?;
        file.flush().await.map_err(|e| VfsError::Io {
            path: temp_target.display().to_string(),
            source: e,
        })?;
        drop(file);

        fs::rename(&temp_target, &target).await.map_err(|e| VfsError::Io {
            path: target.display().to_string(),
            source: e,
        })?;

        debug!("VFS write_text atomically succeeded for {:?}", target);
        Ok(())
    }

    /// 5. 安全创建目录
    pub async fn create_dir<P: AsRef<Path>>(&self, relative_path: P) -> Result<(), VfsError> {
        let target = self.resolve_path(&relative_path)?;
        self.check_protected(&target)?;

        if target.exists() {
            if target.is_dir() {
                return Ok(());
            } else {
                return Err(VfsError::AlreadyExists {
                    path: relative_path.as_ref().display().to_string(),
                });
            }
        }

        fs::create_dir_all(&target).await.map_err(|e| VfsError::Io {
            path: target.display().to_string(),
            source: e,
        })?;

        Ok(())
    }

    /// 6. 安全重命名或移动文件（支持模组 .jar ↔ .jar.disabled）
    pub async fn rename<P1: AsRef<Path>, P2: AsRef<Path>>(
        &self,
        from_rel: P1,
        to_rel: P2,
    ) -> Result<(), VfsError> {
        let from_target = self.resolve_path(&from_rel)?;
        let to_target = self.resolve_path(&to_rel)?;

        self.check_protected(&from_target)?;
        self.check_protected(&to_target)?;

        if !from_target.exists() && !from_target.is_symlink() {
            return Err(VfsError::NotFound {
                path: from_rel.as_ref().display().to_string(),
            });
        }

        if let Some(parent) = to_target.parent() {
            if !parent.exists() {
                fs::create_dir_all(parent).await.map_err(|e| VfsError::Io {
                    path: parent.display().to_string(),
                    source: e,
                })?;
            }
        }

        fs::rename(&from_target, &to_target).await.map_err(|e| VfsError::Io {
            path: format!("{} -> {}", from_target.display(), to_target.display()),
            source: e,
        })?;

        Ok(())
    }

    /// 7. 安全删除文件或目录
    pub async fn delete<P: AsRef<Path>>(&self, relative_path: P) -> Result<(), VfsError> {
        let target = self.resolve_path(&relative_path)?;
        self.check_protected(&target)?;

        // 禁止删除实例根目录本身
        if target == self.canonical_root {
            return Err(VfsError::ProtectedPath {
                path: "/".to_string(),
            });
        }

        if !target.exists() && !target.is_symlink() {
            return Err(VfsError::NotFound {
                path: relative_path.as_ref().display().to_string(),
            });
        }

        if target.is_dir() {
            fs::remove_dir_all(&target).await.map_err(|e| VfsError::Io {
                path: target.display().to_string(),
                source: e,
            })?;
        } else {
            fs::remove_file(&target).await.map_err(|e| VfsError::Io {
                path: target.display().to_string(),
                source: e,
            })?;
        }

        Ok(())
    }
}

/// 判断文件扩展名是否适合作为文本可视化/代码编辑
fn is_text_editable_extension(ext: Option<&str>) -> bool {
    match ext {
        Some(e) => matches!(
            e,
            "properties"
                | "toml"
                | "json"
                | "yml"
                | "yaml"
                | "txt"
                | "cfg"
                | "conf"
                | "ini"
                | "log"
                | "md"
                | "sh"
                | "bat"
                | "disabled" // 支持查看 .jar.disabled 模组的元数据或配置
        ),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_vfs_basic_file_ops_and_sandboxing() {
        let temp = tempdir().unwrap();
        let root = temp.path().join("instance_sandbox");
        fs::create_dir_all(&root).await.unwrap();

        let vfs = InstanceVfs::new(&root).expect("VFS init must succeed");

        // 1. 测试安全写入文件
        vfs.write_text("server.properties", "server-port=25565\nonline-mode=true\n")
            .await
            .expect("write text should succeed");

        // 2. 测试安全读取文件
        let content = vfs.read_text("server.properties", None).await.unwrap();
        assert!(content.contains("server-port=25565"));

        // 3. 测试目录列表
        let entries = vfs.list_dir("").await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "server.properties");
        assert!(!entries[0].is_dir);
        assert!(entries[0].is_editable_text);

        // 4. 测试目录创建与嵌套
        vfs.create_dir("mods").await.unwrap();
        vfs.write_text("mods/test-mod.jar", "fake jar content").await.unwrap();

        let mods_entries = vfs.list_dir("mods").await.unwrap();
        assert_eq!(mods_entries.len(), 1);
        assert_eq!(mods_entries[0].name, "test-mod.jar");

        // 5. 测试模组安全重命名为 disabled
        vfs.rename("mods/test-mod.jar", "mods/test-mod.jar.disabled").await.unwrap();
        let mods_after = vfs.list_dir("mods").await.unwrap();
        assert_eq!(mods_after[0].name, "test-mod.jar.disabled");

        // 6. 测试防范路径穿越攻击
        let traversal_res = vfs.read_text("../../etc/passwd", None).await;
        assert!(matches!(traversal_res, Err(VfsError::PathTraversal { .. })));

        let traversal_win = vfs.read_text("mods/../../etc/shadow", None).await;
        assert!(matches!(traversal_win, Err(VfsError::PathTraversal { .. })));

        // 7. 测试软链接逃逸防御
        let outside_secret = temp.path().join("host_secret.txt");
        fs::write(&outside_secret, "sensitive host data").await.unwrap();

        #[cfg(unix)]
        {
            let evil_link = root.join("evil_link");
            std::os::unix::fs::symlink(&outside_secret, &evil_link).unwrap();

            let symlink_res = vfs.read_text("evil_link", None).await;
            assert!(matches!(symlink_res, Err(VfsError::SymlinkEscape { .. })));
        }

        // 8. 测试日志尾部行读取
        vfs.write_text("logs/latest.log", "Line 1\nLine 2\nLine 3\nLine 4\nLine 5\n")
            .await
            .unwrap();
        let tail_lines = vfs.read_tail_lines("logs/latest.log", 3).await.unwrap();
        assert_eq!(tail_lines, vec!["Line 3", "Line 4", "Line 5"]);

        // 9. 测试保护路径不可误删
        let protected_res = vfs.delete(".mcs/internal_lock").await;
        assert!(matches!(protected_res, Err(VfsError::ProtectedPath { .. })));

        // 10. 测试删除与清理
        vfs.delete("mods/test-mod.jar.disabled").await.unwrap();
        let mods_empty = vfs.list_dir("mods").await.unwrap();
        assert!(mods_empty.is_empty());
    }
}
