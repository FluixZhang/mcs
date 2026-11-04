use crate::config::traits::ConfigStore;
use crate::fetcher::cache::{ArtifactCacheStore, DiskCasArtifactCache};
use crate::fetcher::curseforge::CurseForgeArtifactFetcher;
use crate::fetcher::modrinth::ModrinthArtifactFetcher;
use crate::fetcher::paper::PaperArtifactFetcher;
use crate::fetcher::traits::ArtifactFetcher;
use crate::fetcher::types::*;
use crate::fetcher::vanilla::VanillaArtifactFetcher;
use crate::modpack::*;
use async_trait::async_trait;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::info;

/// 生产级统一外部资源与元数据拉取器 (门面模式，聚合各子 Fetcher 与 CAS 缓存)
pub struct UnifiedArtifactFetcher {
    client: reqwest::Client,
    config_store: Arc<dyn ConfigStore>,
    cache_store: Option<Arc<dyn ArtifactCacheStore>>,
}

/// 兼容别名
pub type ReqwestModpackFetcher = UnifiedArtifactFetcher;

impl UnifiedArtifactFetcher {
    pub fn new(
        config_store: Arc<dyn ConfigStore>,
        cache_store: Option<Arc<dyn ArtifactCacheStore>>,
    ) -> Self {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap_or_default();

        Self {
            client,
            config_store,
            cache_store,
        }
    }

    async fn get_config_str(&self, key: &str, default: &str) -> String {
        self.config_store
            .get("fetcher", key)
            .await
            .ok()
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| default.to_string())
    }

    async fn get_delivery_strategy(&self) -> DeliveryStrategy {
        let val = self.get_config_str("delivery_strategy", "hardlink_with_copy").await;
        if val == "copy_only" {
            DeliveryStrategy::CopyOnly
        } else {
            DeliveryStrategy::HardlinkWithCopyFallback
        }
    }
}

#[async_trait]
impl ArtifactFetcher for UnifiedArtifactFetcher {
    async fn resolve_vanilla_server(
        &self,
        mc_version: &str,
    ) -> Result<VanillaServerMeta, FetcherError> {
        let manifest_url = self
            .get_config_str(
                "mojang_manifest_url",
                "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json",
            )
            .await;
        VanillaArtifactFetcher::resolve_server_meta(&self.client, &manifest_url, mc_version).await
    }

    async fn resolve_paper_build(
        &self,
        mc_version: &str,
        requested_build: Option<u32>,
    ) -> Result<PaperServerMeta, FetcherError> {
        let base_url = self
            .get_config_str("papermc_api_base_url", "https://fill.papermc.io/v3")
            .await;
        PaperArtifactFetcher::resolve_build_meta(&self.client, &base_url, mc_version, requested_build)
            .await
    }

    async fn search_modpacks(
        &self,
        query: &ModpackSearchQuery,
    ) -> Result<ModpackSearchResult, FetcherError> {
        let provider = query.provider.unwrap_or(ModpackProvider::Modrinth);

        match provider {
            ModpackProvider::Modrinth => {
                let base_url = self
                    .get_config_str("modrinth_base_url", "https://api.modrinth.com/v2")
                    .await;
                let user_agent = self
                    .get_config_str("user_agent", "mcs-platform/0.1.0")
                    .await;
                ModrinthArtifactFetcher::search(&self.client, &base_url, &user_agent, query).await
            }
            ModpackProvider::CurseForge => {
                let base_url = self
                    .get_config_str("curseforge_base_url", "https://api.curseforge.com/v1")
                    .await;
                let api_key = self.get_config_str("curseforge_api_key", "").await;
                CurseForgeArtifactFetcher::search(&self.client, &base_url, &api_key, query).await
            }
            ModpackProvider::Local => Ok(ModpackSearchResult {
                total: 0,
                offset: 0,
                limit: query.limit,
                hits: vec![],
            }),
        }
    }

    async fn get_modpack_detail(
        &self,
        provider: ModpackProvider,
        raw_id: &str,
    ) -> Result<ModpackDetail, FetcherError> {
        match provider {
            ModpackProvider::Modrinth => {
                let base_url = self
                    .get_config_str("modrinth_base_url", "https://api.modrinth.com/v2")
                    .await;
                let user_agent = self
                    .get_config_str("user_agent", "mcs-platform/0.1.0")
                    .await;
                ModrinthArtifactFetcher::get_detail(&self.client, &base_url, &user_agent, raw_id).await
            }
            _ => Err(FetcherError::CacheError(format!(
                "Provider {:?} detail not fully implemented yet",
                provider
            ))),
        }
    }

    async fn fetch_artifact(
        &self,
        url: &str,
        expected_hash: Option<(&str, &str)>,
        original_name: &str,
        dest_path: &Path,
    ) -> Result<PathBuf, FetcherError> {
        let strategy = self.get_delivery_strategy().await;

        // 1. 若配置了哈希，优先检查 CAS 缓存池
        if let (Some((algo, hash)), Some(ref cache)) = (expected_hash, &self.cache_store) {
            let key = format!("{}:{}", algo, hash.to_lowercase());
            if let Ok(Some(cached_path)) = cache.get(&key).await {
                info!("CAS Cache HIT for {} ({})", original_name, key);
                DiskCasArtifactCache::deliver_file(&cached_path, dest_path, strategy).await?;
                return Ok(dest_path.to_path_buf());
            }
        }

        // 2. 缓存未命中：发起真实下载至临时文件
        info!("CAS Cache MISS: downloading {} from {}", original_name, url);
        let temp_file = dest_path.with_extension("download.tmp");
        if let Some(parent) = temp_file.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let res = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| FetcherError::HttpError {
                url: url.to_string(),
                message: e.to_string(),
            })?;

        if !res.status().is_success() {
            let status = res.status().as_u16();
            let body = res.text().await.unwrap_or_default();
            return Err(FetcherError::HttpStatusError {
                url: url.to_string(),
                status,
                body,
            });
        }

        let mut file = File::create(&temp_file)?;
        let mut stream = res.bytes_stream();

        let mut sha256_hasher = Sha256::new();
        let mut sha1_hasher = sha1::Sha1::new();

        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.map_err(|e| FetcherError::HttpError {
                url: url.to_string(),
                message: e.to_string(),
            })?;

            sha256_hasher.update(&chunk);
            sha1_hasher.update(&chunk);
            file.write_all(&chunk)?;
        }
        file.flush()?;
        drop(file);

        // 3. 校验哈希
        if let Some((algo, expected)) = expected_hash {
            let actual = match algo.to_lowercase().as_str() {
                "sha256" => hex::encode(sha256_hasher.finalize()),
                "sha1" => hex::encode(sha1_hasher.finalize()),
                other => {
                    let _ = tokio::fs::remove_file(&temp_file).await;
                    return Err(FetcherError::CacheError(format!("Unsupported hash algorithm: {}", other)));
                }
            };

            if !actual.eq_ignore_ascii_case(expected) {
                let _ = tokio::fs::remove_file(&temp_file).await;
                return Err(FetcherError::ChecksumMismatch {
                    expected: expected.to_string(),
                    actual,
                });
            }
        }

        // 4. 若开启了缓存，原子入库
        if let (Some((algo, hash)), Some(ref cache)) = (expected_hash, &self.cache_store) {
            let key = format!("{}:{}", algo, hash.to_lowercase());
            let cached_path = cache.put(&key, &temp_file, original_name).await?;
            DiskCasArtifactCache::deliver_file(&cached_path, dest_path, strategy).await?;
        } else {
            // 没有配置缓存直接改名交付
            tokio::fs::rename(&temp_file, dest_path).await?;
        }

        Ok(dest_path.to_path_buf())
    }
}

mod hex {
    pub fn encode<T: AsRef<[u8]>>(data: T) -> String {
        data.as_ref().iter().map(|b| format!("{:02x}", b)).collect()
    }
}
