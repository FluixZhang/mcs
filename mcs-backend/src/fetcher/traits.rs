use crate::fetcher::types::*;
use crate::modpack::{ModpackDetail, ModpackProvider, ModpackSearchQuery, ModpackSearchResult};
use async_trait::async_trait;
use std::path::{Path, PathBuf};

/// 统一外部资产与元数据拉取器接口
#[async_trait]
pub trait ArtifactFetcher: Send + Sync {
    /// 查询原版 Vanilla 官方 server.jar 元数据 (通过 Mojang Manifest)
    async fn resolve_vanilla_server(
        &self,
        mc_version: &str,
    ) -> Result<VanillaServerMeta, FetcherError>;

    /// 查询 PaperMC 官方构建元数据 (通过 PaperMC API v3)
    async fn resolve_paper_build(
        &self,
        mc_version: &str,
        requested_build: Option<u32>,
    ) -> Result<PaperServerMeta, FetcherError>;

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

/// 兼容别名
pub type ModpackFetcher = dyn ArtifactFetcher;
