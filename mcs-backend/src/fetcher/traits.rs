use crate::fetcher::types::*;
use crate::modpack::{ModpackDetail, ModpackProvider, ModpackSearchQuery, ModpackSearchResult};
use async_trait::async_trait;
use std::path::{Path, PathBuf};

/// 统一外部资产与元数据拉取器接口
#[async_trait]
pub trait ArtifactFetcher: Send + Sync {
    /// Service-owned data root for the shared server foundation cache. Never infer it from an instance path.
    fn foundation_data_root(&self) -> Option<&Path> { None }

    /// Download a foundation file without populating the mod/modpack CAS.
    async fn fetch_foundation_artifact(
        &self, url: &str, expected_hash: Option<(&str, &str)>, name: &str, dest: &Path,
        options: ArtifactDownloadOptions,
    ) -> Result<PathBuf, FetcherError> {
        self.fetch_artifact_with_options(url, expected_hash, name, dest, None, options).await
    }
    /// Exact-hash platform details. The caller persists every returned match,
    /// including a platform consulted only for missing server/client metadata.
    async fn resolve_mod_platforms(
        &self, inputs: &[crate::mod_enrichment::EnrichInput], _cache_root: &Path,
    ) -> Result<Vec<crate::mod_enrichment::Enrichment>, FetcherError> {
        Ok(vec![crate::mod_enrichment::Enrichment::default(); inputs.len()])
    }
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

    /// Cross-platform acquisition by exact SHA-1. A successful result must still
    /// be checked against the original platform requirement by the caller.
    async fn fetch_modrinth_exact_file(
        &self,
        _sha1: &str,
        _expected_size: u64,
        _progress: Option<AcquisitionProgress>,
    ) -> Result<Option<FetchedModrinthFile>, FetcherError> {
        Ok(None)
    }

    /// Resolve authoritative project slugs/names for official browser download links.
    /// Providers without this capability return no identities, never guessed slugs.
    async fn resolve_curseforge_projects(
        &self,
        _project_ids: &[u64],
    ) -> Result<Vec<CurseForgeProjectMeta>, FetcherError> {
        Ok(Vec::new())
    }

    /// 批量查询 CurseForge 文件元数据 (包含下载链接与哈希)
    async fn resolve_curseforge_files(
        &self,
        file_ids: &[u64],
    ) -> Result<Vec<CurseForgeFileMeta>, FetcherError>;

    /// 查询 CurseForge 模组/整合包的所有文件元数据
    async fn resolve_curseforge_mod_files(
        &self,
        mod_id: u64,
    ) -> Result<Vec<CurseForgeFileMeta>, FetcherError>;

    /// 安全拉取单个远程制品文件 (自动透传 CAS 缓存、哈希校验与 Hardlink 极速交付)
    async fn fetch_artifact(
        &self,
        url: &str,
        expected_hash: Option<(&str, &str)>, // (algo, hash) 如 ("sha1", "7849fc...")
        original_name: &str,
        dest_path: &Path,
    ) -> Result<PathBuf, FetcherError>;

    /// 带细粒度字节流进度的远程制品文件拉取 (可在控制台或 Web 展现单个文件的下载进度)
    async fn fetch_artifact_with_progress(
        &self,
        url: &str,
        expected_hash: Option<(&str, &str)>,
        original_name: &str,
        dest_path: &Path,
        _progress_callback: Option<Box<dyn Fn(u64, u64) + Send + Sync>>,
    ) -> Result<PathBuf, FetcherError> {
        self.fetch_artifact(url, expected_hash, original_name, dest_path).await
    }
    /// Bounded acquisition; production enforces the ceiling while streaming and
    /// on CAS hits. The default keeps offline/mock implementations compatible.
    async fn fetch_artifact_with_options(
        &self, url: &str, expected_hash: Option<(&str, &str)>, original_name: &str,
        dest_path: &Path, progress: Option<Box<dyn Fn(u64, u64) + Send + Sync>>, options: ArtifactDownloadOptions,
    ) -> Result<PathBuf, FetcherError> {
        let result = self.fetch_artifact_with_progress(url, expected_hash, original_name, dest_path, progress).await?;
        if tokio::fs::metadata(&result).await?.len() > options.max_bytes {
            let _ = tokio::fs::remove_file(&result).await;
            return Err(FetcherError::CacheError(format!("文件超过下载上限 {} MB", options.max_bytes / 1024 / 1024)));
        }
        Ok(result)
    }

    /// 检查指定哈希的制品是否已命中本地 CAS 缓存池
    async fn is_cached(&self, _algo: &str, _hash: &str) -> bool {
        false
    }
}

/// 兼容别名
pub type ModpackFetcher = dyn ArtifactFetcher;
