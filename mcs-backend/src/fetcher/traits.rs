use crate::fetcher::types::*;
use crate::modpack::{ModpackDetail, ModpackProvider, ModpackSearchQuery, ModpackSearchResult};
use async_trait::async_trait;
use std::path::{Path, PathBuf};

/// 整合包元数据检索与资产拉取抽象
#[async_trait]
pub trait ModpackFetcher: Send + Sync {
    /// 统一搜索整合包 (支持 Modrinth 与 CurseForge)
    async fn search_modpacks(
        &self,
        query: &ModpackSearchQuery,
    ) -> Result<ModpackSearchResult, FetcherError>;

    /// 获取整合包详细信息 (包含版本列表与文件)
    async fn get_modpack_detail(
        &self,
        provider: ModpackProvider,
        raw_id: &str,
    ) -> Result<ModpackDetail, FetcherError>;

    /// 安全拉取单个远程制品文件 (自动透传 CAS 缓存、哈希校验与 Hardlink 极速交付)
    async fn fetch_artifact(
        &self,
        url: &str,
        expected_hash: Option<(&str, &str)>, // (algo, hash) 如 ("sha1", "7849fc...")
        original_name: &str,
        dest_path: &Path,
    ) -> Result<PathBuf, FetcherError>;
}
