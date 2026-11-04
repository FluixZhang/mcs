use crate::jvm::types::*;
use crate::modpack::ModLoaderType;
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc::Sender;

/// JVM 运行时持久化与缓存抽象
#[async_trait]
pub trait JvmStore: Send + Sync {
    async fn list_all(&self) -> Result<Vec<JvmRuntime>, JvmError>;
    async fn get_by_id(&self, id: &str) -> Result<Option<JvmRuntime>, JvmError>;
    async fn save(&self, jvm: &JvmRuntime) -> Result<(), JvmError>;
    async fn remove(&self, id: &str) -> Result<bool, JvmError>;
}

/// Java 特征与版本探测抽象
#[async_trait]
pub trait JvmProbe: Send + Sync {
    /// 对指定可执行文件进行探测并解析出完整元数据
    async fn probe(&self, java_bin: &Path) -> Result<JvmRuntime, JvmError>;
}

/// Minecraft 版本与 Java 匹配规则推断抽象
pub trait JvmRuleEngine: Send + Sync {
    /// 根据游戏版本与加载器计算 Java 要求
    fn resolve_requirement(
        &self,
        mc_version: &str,
        loader: Option<ModLoaderType>,
    ) -> Result<JvmRequirement, JvmError>;
}

/// 远程 JVM 发布元数据索引提供者抽象
#[async_trait]
pub trait JvmReleaseProvider: Send + Sync {
    /// 查询指定主版本、操作系统与 CPU 架构的发布资产
    async fn query_release(
        &self,
        major_version: u32,
        os: &str,
        arch: &str,
    ) -> Result<JvmRemoteAsset, JvmError>;
}

/// 远程 JVM 压缩包下载与解压管道抽象
#[async_trait]
pub trait JvmDownloader: Send + Sync {
    /// 下载并在目标目录下解压，返回最终可执行的 bin/java 路径
    async fn download_and_extract(
        &self,
        asset: &JvmRemoteAsset,
        target_dir: &Path,
        progress_tx: Option<Sender<DownloadProgress>>,
    ) -> Result<PathBuf, JvmError>;
}
