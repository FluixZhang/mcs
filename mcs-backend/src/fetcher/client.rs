use crate::config::traits::ConfigStore;
use crate::fetcher::cache::{ArtifactCacheStore, DiskCasArtifactCache};
use crate::fetcher::traits::ModpackFetcher;
use crate::fetcher::types::*;
use crate::modpack::*;
use async_trait::async_trait;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::info;

/// 生产级 ModpackFetcher 实现 (基于 reqwest + ConfigStore + CAS 缓存)
pub struct ReqwestModpackFetcher {
    client: reqwest::Client,
    config_store: Arc<dyn ConfigStore>,
    cache_store: Option<Arc<dyn ArtifactCacheStore>>,
}

impl ReqwestModpackFetcher {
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
impl ModpackFetcher for ReqwestModpackFetcher {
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

                // 构建 facets
                let mut facets: Vec<Vec<String>> = vec![vec!["project_type:modpack".to_string()]];
                if let Some(ref l) = query.loader {
                    facets.push(vec![format!("categories:{:?}", l).to_lowercase()]);
                }
                if let Some(ref v) = query.game_version {
                    facets.push(vec![format!("versions:{}", v)]);
                }

                let facets_json = serde_json::to_string(&facets).unwrap_or_default();
                let url = format!(
                    "{}/search?query={}&facets={}&offset={}&limit={}",
                    base_url,
                    urlencoding_simple(query.keyword.as_deref().unwrap_or("")),
                    urlencoding_simple(&facets_json),
                    query.offset,
                    query.limit.clamp(1, 50)
                );

                let res = self
                    .client
                    .get(&url)
                    .header("User-Agent", user_agent)
                    .send()
                    .await
                    .map_err(|e| FetcherError::HttpError {
                        url: url.clone(),
                        message: e.to_string(),
                    })?;

                if !res.status().is_success() {
                    let status = res.status().as_u16();
                    let body = res.text().await.unwrap_or_default();
                    return Err(FetcherError::HttpStatusError { url, status, body });
                }

                let payload: serde_json::Value = res.json().await?;
                let total = payload.get("total_hits").and_then(|v| v.as_u64()).unwrap_or(0);
                let hits_array = payload.get("hits").and_then(|v| v.as_array());

                let mut hits = Vec::new();
                if let Some(arr) = hits_array {
                    for item in arr {
                        let raw_id = item.get("project_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let slug = item.get("slug").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let name = item.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let summary = item.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let icon_url = item.get("icon_url").and_then(|v| v.as_str()).map(|s| s.to_string());
                        let download_count = item.get("downloads").and_then(|v| v.as_u64()).unwrap_or(0);
                        let follows_count = item.get("follows").and_then(|v| v.as_u64());

                        let categories: Vec<String> = item
                            .get("categories")
                            .and_then(|v| v.as_array())
                            .map(|arr| arr.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                            .unwrap_or_default();

                        let game_versions: Vec<String> = item
                            .get("versions")
                            .and_then(|v| v.as_array())
                            .map(|arr| arr.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                            .unwrap_or_default();

                        let mut loaders = Vec::new();
                        for cat in &categories {
                            match cat.to_lowercase().as_str() {
                                "neoforge" => loaders.push(ModLoaderType::NeoForge),
                                "forge" => loaders.push(ModLoaderType::Forge),
                                "fabric" => loaders.push(ModLoaderType::Fabric),
                                "quilt" => loaders.push(ModLoaderType::Quilt),
                                _ => {}
                            }
                        }

                        let author_name = item.get("author").and_then(|v| v.as_str()).unwrap_or("Unknown").to_string();

                        hits.push(ModpackSummary {
                            id: format!("modrinth:{}", slug),
                            provider: ModpackProvider::Modrinth,
                            raw_id,
                            slug,
                            name,
                            summary,
                            icon_url,
                            banner_url: None,
                            authors: vec![ModpackAuthor {
                                name: author_name,
                                url: None,
                            }],
                            download_count,
                            follows_count,
                            categories,
                            game_versions,
                            loaders,
                            updated_at: item.get("date_modified").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        });
                    }
                }

                Ok(ModpackSearchResult {
                    total,
                    offset: query.offset,
                    limit: query.limit,
                    hits,
                })
            }
            ModpackProvider::CurseForge => {
                let base_url = self
                    .get_config_str("curseforge_base_url", "https://api.curseforge.com/v1")
                    .await;
                let api_key = self.get_config_str("curseforge_api_key", "").await;

                let url = format!(
                    "{}/mods/search?gameId=432&classId=4471&searchFilter={}&index={}&pageSize={}",
                    base_url,
                    urlencoding_simple(query.keyword.as_deref().unwrap_or("")),
                    query.offset,
                    query.limit.clamp(1, 50)
                );

                let mut req = self.client.get(&url);
                if !api_key.is_empty() {
                    req = req.header("x-api-key", api_key);
                }

                let res = req.send().await.map_err(|e| FetcherError::HttpError {
                    url: url.clone(),
                    message: e.to_string(),
                })?;

                if !res.status().is_success() {
                    let status = res.status().as_u16();
                    let body = res.text().await.unwrap_or_default();
                    return Err(FetcherError::HttpStatusError { url, status, body });
                }

                let payload: serde_json::Value = res.json().await?;
                let hits_array = payload.get("data").and_then(|v| v.as_array());

                let mut hits = Vec::new();
                if let Some(arr) = hits_array {
                    for item in arr {
                        let id_num = item.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                        let slug = item.get("slug").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let summary = item.get("summary").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let icon_url = item.get("logo").and_then(|l| l.get("thumbnailUrl")).and_then(|v| v.as_str()).map(|s| s.to_string());
                        let download_count = item.get("downloadCount").and_then(|v| v.as_u64()).unwrap_or(0);

                        hits.push(ModpackSummary {
                            id: format!("curseforge:{}", id_num),
                            provider: ModpackProvider::CurseForge,
                            raw_id: id_num.to_string(),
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
                            updated_at: item.get("dateModified").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        });
                    }
                }

                Ok(ModpackSearchResult {
                    total: hits.len() as u64,
                    offset: query.offset,
                    limit: query.limit,
                    hits,
                })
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

                let proj_url = format!("{}/project/{}", base_url, raw_id);
                let res = self
                    .client
                    .get(&proj_url)
                    .header("User-Agent", &user_agent)
                    .send()
                    .await
                    .map_err(|e| FetcherError::HttpError {
                        url: proj_url.clone(),
                        message: e.to_string(),
                    })?;

                let proj: serde_json::Value = res.json().await?;
                let slug = proj.get("slug").and_then(|v| v.as_str()).unwrap_or(raw_id).to_string();
                let name = proj.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let summary = proj.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let body = proj.get("body").and_then(|v| v.as_str()).unwrap_or("").to_string();

                // 获取版本列表
                let vers_url = format!("{}/project/{}/version", base_url, raw_id);
                let vers_res = self
                    .client
                    .get(&vers_url)
                    .header("User-Agent", &user_agent)
                    .send()
                    .await
                    .map_err(|e| FetcherError::HttpError {
                        url: vers_url.clone(),
                        message: e.to_string(),
                    })?;

                let vers_arr: serde_json::Value = vers_res.json().await?;
                let mut versions = Vec::new();

                if let Some(arr) = vers_arr.as_array() {
                    for v in arr {
                        let version_id = v.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        let version_name = v.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        let version_number = v.get("version_number").and_then(|x| x.as_str()).unwrap_or("").to_string();

                        let files = v.get("files").and_then(|x| x.as_array());
                        let primary = files
                            .and_then(|f_arr| f_arr.first())
                            .cloned()
                            .unwrap_or_default();

                        let filename = primary.get("filename").and_then(|x| x.as_str()).unwrap_or("modpack.mrpack").to_string();
                        let download_url = primary.get("url").and_then(|x| x.as_str()).map(|s| s.to_string());
                        let size_bytes = primary.get("size").and_then(|x| x.as_u64()).unwrap_or(0);

                        let mut hashes = std::collections::HashMap::new();
                        if let Some(h_obj) = primary.get("hashes").and_then(|x| x.as_object()) {
                            for (algo, val) in h_obj {
                                if let Some(s) = val.as_str() {
                                    hashes.insert(algo.clone(), s.to_string());
                                }
                            }
                        }

                        let p_file = ModpackFile {
                            file_id: version_id.clone(),
                            filename,
                            size_bytes,
                            download_url,
                            is_download_restricted: false,
                            hashes,
                            server_pack_kind: ServerPackKind::ClientManifestOnly {
                                mod_count: 0,
                                has_loader_installer: false,
                            },
                        };

                        versions.push(ModpackVersionSummary {
                            version_id,
                            version_name,
                            version_number,
                            channel: ReleaseChannel::Release,
                            game_versions: vec![],
                            loaders: vec![],
                            published_at: v.get("date_published").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                            download_count: v.get("downloads").and_then(|x| x.as_u64()).unwrap_or(0),
                            primary_file: p_file,
                        });
                    }
                }

                Ok(ModpackDetail {
                    summary: ModpackSummary {
                        id: format!("modrinth:{}", slug),
                        provider: ModpackProvider::Modrinth,
                        raw_id: raw_id.to_string(),
                        slug,
                        name,
                        summary,
                        icon_url: proj.get("icon_url").and_then(|x| x.as_str()).map(|s| s.to_string()),
                        banner_url: None,
                        authors: vec![],
                        download_count: proj.get("downloads").and_then(|x| x.as_u64()).unwrap_or(0),
                        follows_count: proj.get("followers").and_then(|x| x.as_u64()),
                        categories: vec![],
                        game_versions: vec![],
                        loaders: vec![],
                        updated_at: proj.get("updated").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    },
                    description_markdown: body,
                    website_url: None,
                    wiki_url: None,
                    issues_url: None,
                    source_url: None,
                    client_side: "optional".into(),
                    server_side: "required".into(),
                    versions,
                })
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

fn urlencoding_simple(s: &str) -> String {
    let mut encoded = String::new();
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(b as char);
            }
            _ => {
                encoded.push_str(&format!("%{:02X}", b));
            }
        }
    }
    encoded
}

mod hex {
    pub fn encode<T: AsRef<[u8]>>(data: T) -> String {
        data.as_ref().iter().map(|b| format!("{:02x}", b)).collect()
    }
}
