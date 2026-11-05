use super::defaults;
use crate::config::traits::ConfigStore;
use crate::fetcher::cache::{ArtifactCacheStore, DiskCasArtifactCache};
use crate::fetcher::curseforge::CurseForgeArtifactFetcher;
use crate::fetcher::modrinth::ModrinthArtifactFetcher;
use crate::fetcher::paper::PaperArtifactFetcher;
use crate::fetcher::traits::ArtifactFetcher;
use crate::fetcher::types::*;
use crate::fetcher::vanilla::VanillaArtifactFetcher;
use crate::modpack::*;
use crate::secret::{DynSecretStore, EnvSecretStore};
use async_trait::async_trait;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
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
    secret_store: DynSecretStore,
}

/// 兼容别名
pub type ReqwestModpackFetcher = UnifiedArtifactFetcher;

impl UnifiedArtifactFetcher {
    pub fn new(
        config_store: Arc<dyn ConfigStore>,
        cache_store: Option<Arc<dyn ArtifactCacheStore>>,
    ) -> Self {
        Self::with_secret_store(config_store, cache_store, Arc::new(EnvSecretStore::new()))
    }

    pub fn with_secret_store(
        config_store: Arc<dyn ConfigStore>,
        cache_store: Option<Arc<dyn ArtifactCacheStore>>,
        secret_store: DynSecretStore,
    ) -> Self {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(defaults::HTTP_CLIENT_TIMEOUT_SECS))
            .build()
            .unwrap_or_default();

        Self {
            client,
            config_store,
            cache_store,
            secret_store,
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

    /// 获取 CurseForge API 密钥 (优先 ConfigStore，其次从 SecretStore 环境变量加载)
    async fn get_curseforge_api_key(&self) -> Result<String, FetcherError> {
        // 1. ConfigStore
        if let Ok(val) = self.config_store.get("fetcher", "curseforge_api_key").await {
            if let Some(s) = val.as_str() {
                if !s.trim().is_empty() {
                    return Ok(s.to_string());
                }
            }
        }

        // 2. SecretStore 从环境变量获取
        let sec = self.secret_store.get_secret("curseforge_api_key")?;
        Ok(sec.expose_secret().to_string())
    }

    async fn get_delivery_strategy(&self) -> DeliveryStrategy {
        let val = self.get_config_str("delivery_strategy", defaults::DELIVERY_STRATEGY).await;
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
                defaults::MOJANG_MANIFEST_URL,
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
            .get_config_str("papermc_api_base_url", defaults::PAPERMC_API_BASE_URL)
            .await;
        PaperArtifactFetcher::resolve_build_meta(&self.client, &base_url, mc_version, requested_build).await
    }

    async fn search_modpacks(
        &self,
        query: &ModpackSearchQuery,
    ) -> Result<ModpackSearchResult, FetcherError> {
        let provider = query.provider.unwrap_or(ModpackProvider::Modrinth);

        match provider {
            ModpackProvider::Modrinth => {
                let base_url = self
                    .get_config_str("modrinth_base_url", defaults::MODRINTH_BASE_URL)
                    .await;
                let user_agent = self
                    .get_config_str("user_agent", defaults::USER_AGENT)
                    .await;
                ModrinthArtifactFetcher::search(&self.client, &base_url, &user_agent, query).await
            }
            ModpackProvider::CurseForge => {
                let base_url = self
                    .get_config_str("curseforge_base_url", defaults::CURSEFORGE_BASE_URL)
                    .await;
                let api_key = self.get_curseforge_api_key().await?;
                CurseForgeArtifactFetcher::search(&self.client, &base_url, &api_key, query).await
            }
            ModpackProvider::Local => Ok(ModpackSearchResult {
                total: 0,
                offset: query.offset,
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
                    .get_config_str("modrinth_base_url", defaults::MODRINTH_BASE_URL)
                    .await;
                let user_agent = self
                    .get_config_str("user_agent", defaults::USER_AGENT)
                    .await;
                ModrinthArtifactFetcher::get_detail(&self.client, &base_url, &user_agent, raw_id).await
            }
            ModpackProvider::CurseForge => {
                let base_url = self
                    .get_config_str("curseforge_base_url", defaults::CURSEFORGE_BASE_URL)
                    .await;
                let api_key = self.get_curseforge_api_key().await?;
                let clean_id = raw_id.trim_start_matches("curseforge:");
                let mod_id: u64 = clean_id.parse().map_err(|_| {
                    FetcherError::NotFound(format!("Invalid CurseForge mod ID '{}'", raw_id))
                })?;

                let mod_info = CurseForgeArtifactFetcher::get_mod(&self.client, &base_url, &api_key, mod_id).await?;
                let files = CurseForgeArtifactFetcher::get_mod_files(&self.client, &base_url, &api_key, mod_id).await?;

                let name = mod_info.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let slug = mod_info.get("slug").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let summary = mod_info.get("summary").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let icon_url = mod_info
                    .get("logo")
                    .and_then(|l| l.get("thumbnailUrl"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let download_count = mod_info.get("downloadCount").and_then(|v| v.as_u64()).unwrap_or(0);

                let mut versions = Vec::new();
                for f in &files {
                    let mut hashes = HashMap::new();
                    if let Some(h) = &f.sha1 {
                        hashes.insert("sha1".to_string(), h.clone());
                    }

                    let server_pack_kind = if f.is_server_pack {
                        ServerPackKind::StandaloneServerPack
                    } else if let Some(sp_id) = f.server_pack_file_id {
                        ServerPackKind::LinkedServerPack {
                            companion_file_id: sp_id.to_string(),
                            companion_download_url: None,
                            companion_filename: "server_pack.zip".into(),
                            companion_size: 0,
                        }
                    } else {
                        ServerPackKind::ClientManifestOnly {
                            mod_count: 0,
                            has_loader_installer: false,
                        }
                    };

                    let primary_file = ModpackFile {
                        file_id: f.id.to_string(),
                        filename: f.file_name.clone(),
                        size_bytes: f.size_bytes,
                        download_url: f.download_url.clone(),
                        is_download_restricted: f.download_url.is_none(),
                        hashes,
                        server_pack_kind,
                    };

                    versions.push(ModpackVersionSummary {
                        version_id: f.id.to_string(),
                        version_name: f.display_name.clone(),
                        version_number: f.file_name.clone(),
                        channel: ReleaseChannel::Release,
                        game_versions: f.game_versions.clone(),
                        loaders: vec![],
                        published_at: "".to_string(),
                        download_count: 0,
                        primary_file,
                    });
                }

                Ok(ModpackDetail {
                    summary: ModpackSummary {
                        id: format!("curseforge:{}", mod_id),
                        provider: ModpackProvider::CurseForge,
                        raw_id: mod_id.to_string(),
                        slug,
                        name,
                        summary,
                        icon_url,
                        banner_url: None,
                        authors: vec![],
                        download_count,
                        follows_count: None,
                        categories: vec![],
                        game_versions: vec![],
                        loaders: vec![],
                        updated_at: "".to_string(),
                    },
                    description_markdown: "".to_string(),
                    website_url: None,
                    wiki_url: None,
                    issues_url: None,
                    source_url: None,
                    client_side: "optional".to_string(),
                    server_side: "required".to_string(),
                    versions,
                })
            }
            _ => Err(FetcherError::CacheError(format!(
                "Provider {:?} detail not fully implemented yet",
                provider
            ))),
        }
    }

    async fn resolve_curseforge_files(
        &self,
        file_ids: &[u64],
    ) -> Result<Vec<CurseForgeFileMeta>, FetcherError> {
        let base_url = self
            .get_config_str("curseforge_base_url", defaults::CURSEFORGE_BASE_URL)
            .await;
        let api_key = self.get_curseforge_api_key().await?;
        CurseForgeArtifactFetcher::batch_get_files(&self.client, &base_url, &api_key, file_ids).await
    }

    async fn resolve_curseforge_mod_files(
        &self,
        mod_id: u64,
    ) -> Result<Vec<CurseForgeFileMeta>, FetcherError> {
        let base_url = self
            .get_config_str("curseforge_base_url", defaults::CURSEFORGE_BASE_URL)
            .await;
        let api_key = self.get_curseforge_api_key().await?;
        CurseForgeArtifactFetcher::get_mod_files(&self.client, &base_url, &api_key, mod_id).await
    }

    async fn fetch_artifact(
        &self,
        url: &str,
        expected_hash: Option<(&str, &str)>,
        original_name: &str,
        dest_path: &Path,
    ) -> Result<PathBuf, FetcherError> {
        self.fetch_artifact_with_progress(url, expected_hash, original_name, dest_path, None).await
    }

    async fn fetch_artifact_with_progress(
        &self,
        url: &str,
        expected_hash: Option<(&str, &str)>,
        original_name: &str,
        dest_path: &Path,
        progress_callback: Option<Box<dyn Fn(u64, u64) + Send + Sync>>,
    ) -> Result<PathBuf, FetcherError> {
        let strategy = self.get_delivery_strategy().await;

        // 1. 若配置了哈希，优先检查 CAS 缓存池
        if let (Some((algo, hash)), Some(ref cache)) = (expected_hash, &self.cache_store) {
            let key = format!("{}:{}", algo.to_lowercase(), hash.to_lowercase());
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

        let total_size = res.content_length().unwrap_or(0);
        let mut downloaded_bytes: u64 = 0;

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

            downloaded_bytes += chunk.len() as u64;
            if let Some(ref cb) = progress_callback {
                cb(downloaded_bytes, total_size);
            }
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
                    return Err(FetcherError::CacheError(format!(
                        "Unsupported hash algorithm: {}",
                        other
                    )));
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
            let key = format!("{}:{}", algo.to_lowercase(), hash.to_lowercase());
            let cached_path = cache.put(&key, &temp_file, original_name).await?;
            DiskCasArtifactCache::deliver_file(&cached_path, dest_path, strategy).await?;
        } else {
            // 没有配置缓存直接改名交付
            tokio::fs::rename(&temp_file, dest_path).await?;
        }

        Ok(dest_path.to_path_buf())
    }

    async fn is_cached(&self, algo: &str, hash: &str) -> bool {
        if let Some(ref cache) = self.cache_store {
            let key = format!("{}:{}", algo.to_lowercase(), hash.to_lowercase());
            match cache.get(&key).await {
                Ok(Some(path)) => path.exists(),
                _ => false,
            }
        } else {
            false
        }
    }
}

mod hex {
    pub fn encode<T: AsRef<[u8]>>(data: T) -> String {
        data.as_ref().iter().map(|b| format!("{:02x}", b)).collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigValue, ConfigurableComponent, InMemoryConfigStore};
    use crate::fetcher::schema::ArtifactFetcherConfigDef;

    const STRING_DEFAULTS: &[(&str, &str)] = &[
        ("mojang_manifest_url", defaults::MOJANG_MANIFEST_URL),
        ("papermc_api_base_url", defaults::PAPERMC_API_BASE_URL),
        ("modrinth_base_url", defaults::MODRINTH_BASE_URL),
        ("curseforge_base_url", defaults::CURSEFORGE_BASE_URL),
        ("user_agent", defaults::USER_AGENT),
        ("delivery_strategy", defaults::DELIVERY_STRATEGY),
    ];

    #[tokio::test]
    async fn schema_defaults_match_runtime_fallbacks() {
        let store = Arc::new(InMemoryConfigStore::new());
        let fetcher = UnifiedArtifactFetcher::new(store.clone(), None);

        // A missing namespace must still use the same defaults as the schema.
        for &(key, default) in STRING_DEFAULTS {
            assert_eq!(fetcher.get_config_str(key, default).await, default, "{key}");
        }

        store
            .register_schema("fetcher", ArtifactFetcherConfigDef.config_schema())
            .await
            .unwrap();
        for &(key, default) in STRING_DEFAULTS {
            assert_eq!(
                store.get("fetcher", key).await.unwrap(),
                ConfigValue::String(default.into()),
                "{key}"
            );
            assert_eq!(fetcher.get_config_str(key, default).await, default, "{key}");
        }
        for (key, expected) in [
            (
                "curseforge_api_key",
                ConfigValue::String(defaults::CURSEFORGE_API_KEY.into()),
            ),
            (
                "request_timeout_secs",
                ConfigValue::Integer(defaults::REQUEST_TIMEOUT_SECS),
            ),
            (
                "download_concurrency",
                ConfigValue::Integer(defaults::DOWNLOAD_CONCURRENCY),
            ),
            (
                "cache_enabled",
                ConfigValue::Boolean(defaults::CACHE_ENABLED),
            ),
            (
                "cache_max_size_gb",
                ConfigValue::Integer(defaults::CACHE_MAX_SIZE_GB),
            ),
        ] {
            assert_eq!(store.get("fetcher", key).await.unwrap(), expected, "{key}");
        }
        assert_eq!(
            defaults::USER_AGENT,
            format!("mcs-platform/{}", env!("CARGO_PKG_VERSION"))
        );
        // These distinct timeouts are intentionally preserved, not unified.
        assert_eq!(defaults::REQUEST_TIMEOUT_SECS, 30);
        assert_eq!(defaults::HTTP_CLIENT_TIMEOUT_SECS, 120);
    }

    #[tokio::test]
    async fn config_store_overrides_and_reset_remain_live() {
        let store = Arc::new(InMemoryConfigStore::new());
        store
            .register_schema("fetcher", ArtifactFetcherConfigDef.config_schema())
            .await
            .unwrap();
        let fetcher = UnifiedArtifactFetcher::new(store.clone(), None);
        for &(key, default) in STRING_DEFAULTS {
            let value = if key == "delivery_strategy" {
                "copy_only"
            } else {
                "https://mirror.example/custom"
            };
            store
                .set("fetcher", key, ConfigValue::String(value.into()))
                .await
                .unwrap();
            assert_eq!(fetcher.get_config_str(key, default).await, value, "{key}");
            if key == "delivery_strategy" {
                assert!(matches!(
                    fetcher.get_delivery_strategy().await,
                    DeliveryStrategy::CopyOnly
                ));
            }
            store.reset("fetcher", key).await.unwrap();
            assert_eq!(fetcher.get_config_str(key, default).await, default, "{key}");
        }
        assert!(matches!(
            fetcher.get_delivery_strategy().await,
            DeliveryStrategy::HardlinkWithCopyFallback
        ));
    }

    #[tokio::test]
    async fn non_string_config_still_falls_back() {
        let store = Arc::new(InMemoryConfigStore::new());
        let mut schema = ArtifactFetcherConfigDef.config_schema();
        // Simulate a store returning an unexpected value type.
        for field in &mut schema {
            field.default_value = ConfigValue::Integer(1);
        }
        store.register_schema("fetcher", schema).await.unwrap();
        let fetcher = UnifiedArtifactFetcher::new(store, None);
        for &(key, default) in STRING_DEFAULTS {
            assert_eq!(fetcher.get_config_str(key, default).await, default, "{key}");
        }
        assert!(matches!(
            fetcher.get_delivery_strategy().await,
            DeliveryStrategy::HardlinkWithCopyFallback
        ));
    }

    #[tokio::test]
    async fn curseforge_key_keeps_config_store_priority_and_secret_fallback() {
        let store = Arc::new(InMemoryConfigStore::new());
        store
            .register_schema("fetcher", ArtifactFetcherConfigDef.config_schema())
            .await
            .unwrap();
        let secrets = EnvSecretStore::new().with_override("curseforge_api_key", "secret-key");
        let fetcher =
            UnifiedArtifactFetcher::with_secret_store(store.clone(), None, Arc::new(secrets));
        assert_eq!(
            fetcher.get_curseforge_api_key().await.unwrap(),
            "secret-key"
        );
        store
            .set(
                "fetcher",
                "curseforge_api_key",
                ConfigValue::String("configured-key".into()),
            )
            .await
            .unwrap();
        assert_eq!(
            fetcher.get_curseforge_api_key().await.unwrap(),
            "configured-key"
        );
        store
            .set(
                "fetcher",
                "curseforge_api_key",
                ConfigValue::String("  ".into()),
            )
            .await
            .unwrap();
        assert_eq!(
            fetcher.get_curseforge_api_key().await.unwrap(),
            "secret-key"
        );
    }
}
