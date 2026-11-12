use crate::fetcher::traits::ArtifactFetcher;
use crate::fetcher::types::*;
use crate::modpack::*;
use async_trait::async_trait;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;

/// 测试用模拟 Fetcher (支持离线注入搜索结果、Vanilla/Paper元数据、CurseForge文件与虚拟下载)
#[derive(Debug, Default, Clone)]
pub struct MockModpackFetcher {
    mock_search: Arc<RwLock<Option<ModpackSearchResult>>>,
    mock_details: Arc<RwLock<HashMap<String, ModpackDetail>>>,
    mock_vanilla: Arc<RwLock<HashMap<String, VanillaServerMeta>>>,
    mock_paper: Arc<RwLock<HashMap<String, PaperServerMeta>>>,
    mock_cf_files: Arc<RwLock<HashMap<u64, CurseForgeFileMeta>>>,
    mock_platforms: Arc<RwLock<HashMap<String, crate::mod_enrichment::Enrichment>>>,
    mock_exact_modrinth: Arc<RwLock<HashMap<String, FetchedModrinthFile>>>,
    mock_artifacts: Arc<RwLock<HashMap<String, Vec<u8>>>>,
    simulate_checksum_mismatch: Arc<RwLock<bool>>,
}

impl MockModpackFetcher {
    pub fn new() -> Self {
        Self {
            mock_search: Arc::new(RwLock::new(None)),
            mock_details: Arc::new(RwLock::new(HashMap::new())),
            mock_vanilla: Arc::new(RwLock::new(HashMap::new())),
            mock_paper: Arc::new(RwLock::new(HashMap::new())),
            mock_cf_files: Arc::new(RwLock::new(HashMap::new())),
            mock_platforms: Arc::new(RwLock::new(HashMap::new())),
            mock_exact_modrinth: Arc::new(RwLock::new(HashMap::new())),
            mock_artifacts: Arc::new(RwLock::new(HashMap::new())),
            simulate_checksum_mismatch: Arc::new(RwLock::new(false)),
        }
    }

    pub async fn register_artifact(&self, url: &str, bytes: Vec<u8>) {
        self.mock_artifacts.write().await.insert(url.into(), bytes);
    }
    pub async fn register_exact_modrinth_file(&self, file: FetchedModrinthFile) {
        self.mock_exact_modrinth.write().await.insert(file.identity.sha1.clone(), file);
    }

    pub async fn register_platform_metadata(&self, sha1: &str, metadata: crate::mod_enrichment::Enrichment) {
        self.mock_platforms.write().await.insert(sha1.into(), metadata);
    }
    pub async fn set_search_result(&self, res: ModpackSearchResult) {
        *self.mock_search.write().await = Some(res);
    }

    pub async fn register_detail(&self, raw_id: &str, detail: ModpackDetail) {
        self.mock_details.write().await.insert(raw_id.to_string(), detail);
    }

    pub async fn register_vanilla_meta(&self, mc_version: &str, meta: VanillaServerMeta) {
        self.mock_vanilla.write().await.insert(mc_version.to_string(), meta);
    }

    pub async fn register_paper_meta(&self, mc_version: &str, meta: PaperServerMeta) {
        self.mock_paper.write().await.insert(mc_version.to_string(), meta);
    }

    pub async fn register_curseforge_file(&self, file_meta: CurseForgeFileMeta) {
        self.mock_cf_files.write().await.insert(file_meta.id, file_meta);
    }

    pub async fn set_simulate_checksum_mismatch(&self, mismatch: bool) {
        *self.simulate_checksum_mismatch.write().await = mismatch;
    }
}

#[async_trait]
impl ArtifactFetcher for MockModpackFetcher {
    async fn fetch_modrinth_exact_file(&self, sha1: &str, _size: u64, progress: Option<AcquisitionProgress>) -> Result<Option<FetchedModrinthFile>, FetcherError> {
        if let Some(log) = progress { log("模拟查询/下载返回，交由原需求校验".into()); }
        Ok(self.mock_exact_modrinth.read().await.get(sha1).cloned())
    }
    async fn resolve_mod_platforms(
        &self, inputs: &[crate::mod_enrichment::EnrichInput], _cache_root: &Path,
    ) -> Result<Vec<crate::mod_enrichment::Enrichment>, FetcherError> {
        let metadata = self.mock_platforms.read().await;
        Ok(inputs.iter().map(|i| metadata.get(i.hashes.sha1.as_deref().unwrap_or("")).cloned().unwrap_or_default()).collect())
    }
    async fn resolve_vanilla_server(
        &self,
        mc_version: &str,
    ) -> Result<VanillaServerMeta, FetcherError> {
        let lock = self.mock_vanilla.read().await;
        if let Some(meta) = lock.get(mc_version) {
            Ok(meta.clone())
        } else {
            Err(FetcherError::NotFound(format!(
                "MockFetcher: no vanilla meta for mc_version '{}'",
                mc_version
            )))
        }
    }

    async fn resolve_paper_build(
        &self,
        mc_version: &str,
        requested_build: Option<u32>,
    ) -> Result<PaperServerMeta, FetcherError> {
        let lock = self.mock_paper.read().await;
        if let Some(meta) = lock.get(mc_version) {
            let mut res = meta.clone();
            if let Some(b) = requested_build {
                res.build_id = b;
            }
            Ok(res)
        } else {
            Err(FetcherError::NotFound(format!(
                "MockFetcher: no paper meta for mc_version '{}'",
                mc_version
            )))
        }
    }

    async fn search_modpacks(
        &self,
        query: &ModpackSearchQuery,
    ) -> Result<ModpackSearchResult, FetcherError> {
        let lock = self.mock_search.read().await;
        if let Some(res) = lock.as_ref() {
            Ok(res.clone())
        } else {
            Ok(ModpackSearchResult {
                total: 0,
                offset: query.offset,
                limit: query.limit,
                hits: vec![],
            })
        }
    }

    async fn get_modpack_detail(
        &self,
        _provider: ModpackProvider,
        raw_id: &str,
    ) -> Result<ModpackDetail, FetcherError> {
        let lock = self.mock_details.read().await;
        if let Some(detail) = lock.get(raw_id) {
            Ok(detail.clone())
        } else {
            Err(FetcherError::CacheError(format!(
                "MockFetcher: no detail for raw_id '{}'",
                raw_id
            )))
        }
    }

    async fn resolve_curseforge_files(
        &self,
        file_ids: &[u64],
    ) -> Result<Vec<CurseForgeFileMeta>, FetcherError> {
        let lock = self.mock_cf_files.read().await;
        let mut results = Vec::new();
        for id in file_ids {
            if let Some(meta) = lock.get(id) {
                results.push(meta.clone());
            }
        }
        Ok(results)
    }

    async fn resolve_curseforge_mod_files(
        &self,
        mod_id: u64,
    ) -> Result<Vec<CurseForgeFileMeta>, FetcherError> {
        let lock = self.mock_cf_files.read().await;
        let mut results = Vec::new();
        for meta in lock.values() {
            if meta.mod_id == mod_id {
                results.push(meta.clone());
            }
        }
        Ok(results)
    }

    async fn fetch_artifact(
        &self,
        url: &str,
        expected_hash: Option<(&str, &str)>,
        _original_name: &str,
        dest_path: &Path,
    ) -> Result<PathBuf, FetcherError> {
        if *self.simulate_checksum_mismatch.read().await {
            return Err(FetcherError::ChecksumMismatch {
                expected: expected_hash.map(|(_, h)| h.to_string()).unwrap_or_default(),
                actual: "bad_mock_hash".into(),
            });
        }

        if let Some(parent) = dest_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let p = Path::new(url);
        let bytes = self.mock_artifacts.read().await.get(url).cloned();
        if let Some(bytes) = bytes {
            tokio::fs::write(dest_path, bytes).await?;
        } else if p.exists() {
            tokio::fs::copy(p, dest_path).await?;
        } else {
            tokio::fs::write(dest_path, b"mock artifact content").await?;
        }
        Ok(dest_path.to_path_buf())
    }
}
