use crate::fetcher::types::*;
use async_trait::async_trait;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;

/// 制品二进制 CAS 内容寻址缓存接口
#[async_trait]
pub trait ArtifactCacheStore: Send + Sync {
    /// 检查并获取指定哈希键的本地缓存路径
    async fn get(&self, key: &str) -> Result<Option<PathBuf>, FetcherError>;

    /// 将临时下载好的文件原子提交入 CAS 缓存池中
    async fn put(
        &self,
        key: &str,
        temp_file: &Path,
        original_filename: &str,
    ) -> Result<PathBuf, FetcherError>;

    /// 标记刷新访问时间
    async fn touch(&self, key: &str) -> Result<(), FetcherError>;

    /// 获取当前缓存总占用大小 (字节)
    async fn current_size(&self) -> Result<u64, FetcherError>;
}

/// 纯内存实现的制品缓存（用于单元测试）
#[derive(Debug, Default, Clone)]
pub struct InMemoryArtifactCache {
    storage: Arc<RwLock<HashMap<String, (PathBuf, CacheEntry)>>>,
}

impl InMemoryArtifactCache {
    pub fn new() -> Self {
        Self {
            storage: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

#[async_trait]
impl ArtifactCacheStore for InMemoryArtifactCache {
    async fn get(&self, key: &str) -> Result<Option<PathBuf>, FetcherError> {
        let lock = self.storage.read().await;
        Ok(lock.get(key).map(|(p, _)| p.clone()))
    }

    async fn put(
        &self,
        key: &str,
        temp_file: &Path,
        original_filename: &str,
    ) -> Result<PathBuf, FetcherError> {
        let size = tokio::fs::metadata(temp_file)
            .await
            .map(|m| m.len())
            .unwrap_or(0);

        let entry = CacheEntry {
            key: key.to_string(),
            file_size: size,
            original_filename: original_filename.to_string(),
            created_at: "now".into(),
            last_accessed_at: "now".into(),
            access_count: 1,
            is_pinned: false,
        };

        let mut lock = self.storage.write().await;
        lock.insert(key.to_string(), (temp_file.to_path_buf(), entry));
        Ok(temp_file.to_path_buf())
    }

    async fn touch(&self, key: &str) -> Result<(), FetcherError> {
        let mut lock = self.storage.write().await;
        if let Some((_, entry)) = lock.get_mut(key) {
            entry.access_count += 1;
        }
        Ok(())
    }

    async fn current_size(&self) -> Result<u64, FetcherError> {
        let lock = self.storage.read().await;
        let total: u64 = lock.values().map(|(_, e)| e.file_size).sum();
        Ok(total)
    }
}

/// 真实的磁盘 CAS (Content-Addressable Storage) 内容寻址缓存
#[derive(Debug, Clone)]
pub struct DiskCasArtifactCache {
    root_dir: PathBuf,
}

impl DiskCasArtifactCache {
    pub fn new(root_dir: PathBuf) -> Self {
        Self { root_dir }
    }

    /// 根据 key 计算双层分桶相对路径
    /// 例如: "sha1:7849fc32..." -> "artifacts/sha1/78/49/7849fc32...bin"
    pub fn resolve_bucket_path(&self, key: &str) -> PathBuf {
        let parts: Vec<&str> = key.splitn(2, ':').collect();
        let (algo, hash) = if parts.len() == 2 {
            (parts[0], parts[1])
        } else {
            ("raw", key)
        };

        let clean_hash = hash.to_lowercase();
        let bucket1 = if clean_hash.len() >= 2 { &clean_hash[0..2] } else { "00" };
        let bucket2 = if clean_hash.len() >= 4 { &clean_hash[2..4] } else { "00" };

        self.root_dir
            .join("artifacts")
            .join(algo)
            .join(bucket1)
            .join(bucket2)
            .join(format!("{}.bin", clean_hash))
    }

    /// 将缓存文件交付到目标实例位置 (优先 Hardlink，失败自动回退 Copy)
    pub async fn deliver_file(
        source_cached: &Path,
        dest_path: &Path,
        strategy: DeliveryStrategy,
    ) -> Result<(), FetcherError> {
        if let Some(parent) = dest_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        // 如果目标文件已存在，先移除
        if dest_path.exists() {
            let _ = tokio::fs::remove_file(dest_path).await;
        }

        if strategy == DeliveryStrategy::HardlinkWithCopyFallback {
            if std::fs::hard_link(source_cached, dest_path).is_ok() {
                return Ok(());
            }
        }

        tokio::fs::copy(source_cached, dest_path).await?;
        Ok(())
    }
}

#[async_trait]
impl ArtifactCacheStore for DiskCasArtifactCache {
    async fn get(&self, key: &str) -> Result<Option<PathBuf>, FetcherError> {
        let dest = self.resolve_bucket_path(key);
        if dest.exists() {
            Ok(Some(dest))
        } else {
            Ok(None)
        }
    }

    async fn put(
        &self,
        key: &str,
        temp_file: &Path,
        _original_filename: &str,
    ) -> Result<PathBuf, FetcherError> {
        let target_path = self.resolve_bucket_path(key);
        if let Some(parent) = target_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        // 尝试原子重命名，若跨文件系统则复制
        if tokio::fs::rename(temp_file, &target_path).await.is_err() {
            tokio::fs::copy(temp_file, &target_path).await?;
            let _ = tokio::fs::remove_file(temp_file).await;
        }

        Ok(target_path)
    }

    async fn touch(&self, _key: &str) -> Result<(), FetcherError> {
        // 生产可使用 filetime 更新 mtime
        Ok(())
    }

    async fn current_size(&self) -> Result<u64, FetcherError> {
        let artifacts_dir = self.root_dir.join("artifacts");
        if !artifacts_dir.exists() {
            return Ok(0);
        }

        let mut total: u64 = 0;
        let mut dirs = vec![artifacts_dir];
        while let Some(current) = dirs.pop() {
            if let Ok(mut entries) = tokio::fs::read_dir(current).await {
                while let Ok(Some(entry)) = entries.next_entry().await {
                    if let Ok(meta) = entry.metadata().await {
                        if meta.is_dir() {
                            dirs.push(entry.path());
                        } else {
                            total += meta.len();
                        }
                    }
                }
            }
        }
        Ok(total)
    }
}
