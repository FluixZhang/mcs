mod download;
use super::defaults;
use crate::config::traits::ConfigStore;
use crate::fetcher::cache::{ArtifactCacheStore, DiskCasArtifactCache};
use crate::fetcher::curseforge::{build_versions, CurseForgeArtifactFetcher};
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
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 生产级统一外部资源与元数据拉取器 (门面模式，聚合各子 Fetcher 与 CAS 缓存)
pub struct UnifiedArtifactFetcher {
    client: reqwest::Client,
    config_store: Arc<dyn ConfigStore>,
    cache_store: Option<Arc<dyn ArtifactCacheStore>>,
    secret_store: DynSecretStore,
    foundation_data_root: Option<PathBuf>,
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
            .redirect(super::sources::metadata_redirects())
            .timeout(std::time::Duration::from_secs(defaults::HTTP_CLIENT_TIMEOUT_SECS))
            .build()
            .expect("fetcher HTTP client");

        Self {
            client,
            config_store,
            cache_store,
            secret_store,
            foundation_data_root: None,
        }
    }

    pub(crate) fn with_foundation_data_root(mut self, root: PathBuf) -> Self {
        self.foundation_data_root = Some(root);
        self
    }
    pub(crate) fn store(&self) -> &dyn ConfigStore { self.config_store.as_ref() }

    async fn get_config_str(&self, key: &str, default: &str) -> String {
        self.config_store
            .get("fetcher", key)
            .await
            .ok()
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .filter(|s| crate::config::validator::service_setting_valid(key, s))
            .unwrap_or_else(|| default.to_string())
    }

    /// 获取 CurseForge API 密钥 (优先 ConfigStore，其次从 SecretStore 环境变量加载)
    pub(crate) async fn cf_key_for(&self, base: &str) -> Result<String, FetcherError> {
        if !super::sources::official_cf(base) { return Ok(String::new()); }
        self.get_curseforge_api_key().await
    }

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
    fn foundation_data_root(&self) -> Option<&Path> { self.foundation_data_root.as_deref() }

    async fn fetch_foundation_artifact(
        &self, url: &str, expected_hash: Option<(&str, &str)>, name: &str, dest: &Path,
        options: ArtifactDownloadOptions,
    ) -> Result<PathBuf, FetcherError> {
        self.download_artifact(url, expected_hash, name, dest, None, options, false).await
    }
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
                let api_key = self.cf_key_for(&base_url).await?;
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
                let api_key = self.cf_key_for(&base_url).await?;
                let clean_id = raw_id.trim_start_matches("curseforge:");
                let mod_id: u64 = clean_id.parse().map_err(|_| {
                    FetcherError::NotFound(format!("Invalid CurseForge mod ID '{}'", raw_id))
                })?;

                let mod_info = CurseForgeArtifactFetcher::get_mod(&self.client, &base_url, &api_key, mod_id).await?;
                let desc_html = CurseForgeArtifactFetcher::get_mod_description(&self.client, &base_url, &api_key, mod_id).await.unwrap_or_default();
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

                // 收集所有被客户端文件明确关联的服务端包 ID，批量拉取其真实元数据。
                // 绝不伪造文件名/大小/URL：仅当平台确实关联且元数据可得时才挂载 server 资源。
                let linked_server_ids: Vec<u64> = files
                    .iter()
                    .filter_map(|f| f.server_pack_file_id)
                    .collect();
                let servers: HashMap<u64, CurseForgeFileMeta> = if linked_server_ids.is_empty() {
                    HashMap::new()
                } else {
                    // 服务端包元数据拉取失败不得导致整个版本详情失败：降级为空，仅保留关联 ID。
                    match CurseForgeArtifactFetcher::batch_get_files(
                        &self.client,
                        &base_url,
                        &api_key,
                        &linked_server_ids,
                    )
                    .await
                    {
                        Ok(fetched) => fetched.into_iter().map(|f| (f.id, f)).collect(),
                        Err(e) => {
                            tracing::warn!(
                                "Failed to batch-resolve CurseForge server pack files: {e}"
                            );
                            HashMap::new()
                        }
                    }
                };

                // 每个逻辑客户端发布版本暴露其原始主文件 + 实际关联的服务端包资源，
                // 已被关联的服务端包不会作为独立版本重复列出。
                let versions = build_versions(&files, &servers);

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
                    description_markdown: desc_html,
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

    async fn resolve_mod_platforms(
        &self, inputs: &[crate::mod_enrichment::EnrichInput], cache_root: &Path,
    ) -> Result<Vec<crate::mod_enrichment::Enrichment>, FetcherError> {
        use crate::mod_enrichment::*;
        struct Keys(Option<String>);
        impl ApiKeyProvider for Keys { fn curseforge_api_key(&self) -> Option<String> { self.0.clone() } }
        let mut config = EnrichmentConfig::from_env(cache_root);
        config.enabled = true;
        config.modrinth_base_url = self.get_config_str("modrinth_base_url", defaults::MODRINTH_BASE_URL).await;
        config.curseforge_base_url = self.get_config_str("curseforge_base_url", defaults::CURSEFORGE_BASE_URL).await;
        config.user_agent = self.get_config_str("user_agent", defaults::USER_AGENT).await;
        let key = self.cf_key_for(&config.curseforge_base_url).await.ok();
        let service = EnrichmentService::new(config).map_err(|e| FetcherError::CacheError(e.to_string()))?
            .with_api_keys(Arc::new(Keys(key)));
        service.enrich_batch(inputs, EnrichOptions::default()).await.map_err(|e| FetcherError::CacheError(e.to_string()))
    }

    async fn fetch_modrinth_exact_file(
        &self,
        sha1: &str,
        expected_size: u64,
        progress: Option<AcquisitionProgress>,
    ) -> Result<Option<FetchedModrinthFile>, FetcherError> {
        let base_url = self.get_config_str("modrinth_base_url", defaults::MODRINTH_BASE_URL).await;
        let user_agent = self.get_config_str("user_agent", defaults::USER_AGENT).await;
        // Never follow a metadata/CDN redirect to an unvalidated destination.
        let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none())
            .no_proxy().connect_timeout(std::time::Duration::from_secs(30)).build()?;
        let limits = crate::installer::file_limits::FileLimits::from_store(self.config_store.as_ref()).await;
        let config = self.config_store.get_all("fetcher").await.unwrap_or_default();
        let idle = config.get("download_idle_timeout_secs").and_then(|v| v.as_u64()).filter(|v| (5..=1800).contains(v)).unwrap_or(120);
        let retries = config.get("download_retry_count").and_then(|v| v.as_u64()).filter(|v| *v <= 8).unwrap_or(3);
        let policy = crate::fetcher::modrinth::ExactFilePolicy { idle: std::time::Duration::from_secs(idle), retries: retries as usize, ..Default::default() };
        ModrinthArtifactFetcher::fetch_exact_file_with_policy(&client, &base_url, &user_agent, sha1, expected_size, limits.manual_file, limits.metadata, progress, policy).await
    }

    async fn resolve_curseforge_projects(
        &self,
        project_ids: &[u64],
    ) -> Result<Vec<CurseForgeProjectMeta>, FetcherError> {
        let base_url = self.get_config_str("curseforge_base_url", defaults::CURSEFORGE_BASE_URL).await;
        let api_key = self.cf_key_for(&base_url).await?;
        CurseForgeArtifactFetcher::batch_get_projects(&self.client, &base_url, &api_key, project_ids).await
    }

    async fn resolve_curseforge_files(
        &self,
        file_ids: &[u64],
    ) -> Result<Vec<CurseForgeFileMeta>, FetcherError> {
        let base_url = self
            .get_config_str("curseforge_base_url", defaults::CURSEFORGE_BASE_URL)
            .await;
        let api_key = self.cf_key_for(&base_url).await?;
        CurseForgeArtifactFetcher::batch_get_files(&self.client, &base_url, &api_key, file_ids).await
    }

    async fn resolve_curseforge_mod_files(
        &self,
        mod_id: u64,
    ) -> Result<Vec<CurseForgeFileMeta>, FetcherError> {
        let base_url = self
            .get_config_str("curseforge_base_url", defaults::CURSEFORGE_BASE_URL)
            .await;
        let api_key = self.cf_key_for(&base_url).await?;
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
        self.fetch_artifact_with_options(url, expected_hash, original_name, dest_path, progress_callback, ArtifactDownloadOptions::default()).await
    }

    async fn fetch_artifact_with_options(
        &self, url: &str, expected_hash: Option<(&str, &str)>, original_name: &str,
        dest_path: &Path, progress: Option<Box<dyn Fn(u64, u64) + Send + Sync>>, options: ArtifactDownloadOptions,
    ) -> Result<PathBuf, FetcherError> {
        self.download_artifact(url, expected_hash, original_name, dest_path, progress, options, true).await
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
