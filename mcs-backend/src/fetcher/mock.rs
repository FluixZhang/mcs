use crate::fetcher::traits::ModpackFetcher;
use crate::fetcher::types::*;
use crate::modpack::*;
use async_trait::async_trait;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;

/// 测试用模拟 Fetcher (支持离线注入搜索结果与虚拟下载)
#[derive(Debug, Default, Clone)]
pub struct MockModpackFetcher {
    mock_search: Arc<RwLock<Option<ModpackSearchResult>>>,
    mock_details: Arc<RwLock<HashMap<String, ModpackDetail>>>,
    simulate_checksum_mismatch: Arc<RwLock<bool>>,
}

impl MockModpackFetcher {
    pub fn new() -> Self {
        Self {
            mock_search: Arc::new(RwLock::new(None)),
            mock_details: Arc::new(RwLock::new(HashMap::new())),
            simulate_checksum_mismatch: Arc::new(RwLock::new(false)),
        }
    }

    pub async fn set_search_result(&self, res: ModpackSearchResult) {
        *self.mock_search.write().await = Some(res);
    }

    pub async fn register_detail(&self, raw_id: &str, detail: ModpackDetail) {
        self.mock_details.write().await.insert(raw_id.to_string(), detail);
    }

    pub async fn set_simulate_checksum_mismatch(&self, mismatch: bool) {
        *self.simulate_checksum_mismatch.write().await = mismatch;
    }
}

#[async_trait]
impl ModpackFetcher for MockModpackFetcher {
    async fn search_modpacks(
        &self,
        query: &ModpackSearchQuery,
    ) -> Result<ModpackSearchResult, FetcherError> {
        let lock = self.mock_search.read().await;
        if let Some(ref res) = *lock {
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

    async fn fetch_artifact(
        &self,
        _url: &str,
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
        tokio::fs::write(dest_path, b"mock artifact content").await?;
        Ok(dest_path.to_path_buf())
    }
}
