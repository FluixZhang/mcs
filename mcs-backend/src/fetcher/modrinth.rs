use crate::fetcher::types::*;
use crate::modpack::*;

mod acquisition;
pub(crate) use acquisition::Policy as ExactFilePolicy;

fn exact_file_url(version: &serde_json::Value, sha1: &str, expected_size: u64) -> Result<String, FetcherError> {
    let files = version.get("files").and_then(|v| v.as_array())
        .ok_or_else(|| FetcherError::CacheError("Modrinth 返回的版本对象缺少 files 数组".into()))?;
    for file in files {
        let file_sha1 = file.get("hashes").and_then(|h| h.get("sha1")).and_then(|v| v.as_str());
        let size = file.get("size").and_then(|v| v.as_u64());
        if file_sha1.is_some_and(|h| h.eq_ignore_ascii_case(sha1)) && size == Some(expected_size) {
            let Some(url) = file.get("url").and_then(|v| v.as_str()) else { continue };
            if !url.starts_with("https://cdn.modrinth.com/") {
                return Err(FetcherError::CacheError("拒绝非官方 cdn.modrinth.com 下载地址".into()));
            }
            return Ok(url.to_owned());
        }
    }
    Err(FetcherError::CacheError("Modrinth 文件对象中的 SHA-1 或大小与整合包要求不符".into()))
}

fn verify_exact_bytes(bytes: &[u8], sha1: &str, expected_size: u64) -> Result<(), FetcherError> {
    use sha1::{Digest, Sha1};
    if bytes.len() as u64 != expected_size {
        return Err(FetcherError::ChecksumMismatch {
            expected: crate::foundation_cache::format_bytes(expected_size),
            actual: crate::foundation_cache::format_bytes(bytes.len() as u64),
        });
    }
    let actual = format!("{:x}", Sha1::digest(bytes));
    if !actual.eq_ignore_ascii_case(sha1) {
        return Err(FetcherError::ChecksumMismatch { expected: sha1.to_ascii_lowercase(), actual });
    }
    Ok(())
}
pub struct ModrinthArtifactFetcher;

impl ModrinthArtifactFetcher {
    pub async fn fetch_exact_file(
        client: &reqwest::Client,
        base_url: &str,
        user_agent: &str,
        sha1: &str,
        expected_size: u64,
        max_file_bytes: u64,
        max_metadata_bytes: u64,
        progress: Option<AcquisitionProgress>,
    ) -> Result<Option<FetchedModrinthFile>, FetcherError> {
        Self::fetch_exact_file_with_policy(client, base_url, user_agent, sha1, expected_size, max_file_bytes, max_metadata_bytes, progress, ExactFilePolicy::default()).await
    }

    pub(crate) async fn fetch_exact_file_with_policy(
        client: &reqwest::Client, base_url: &str, user_agent: &str, sha1: &str,
        expected_size: u64, max_file_bytes: u64, max_metadata_bytes: u64,
        progress: Option<AcquisitionProgress>, policy: ExactFilePolicy,
    ) -> Result<Option<FetchedModrinthFile>, FetcherError> {
        if sha1.len() != 40 || !sha1.bytes().all(|c| c.is_ascii_hexdigit()) || expected_size == 0 || expected_size > max_file_bytes {
            return Err(FetcherError::CacheError("缺少有效的 SHA-1 或文件大小超限，无法安全同步".into()));
        }
        let url = format!("{}/version_file/{}?algorithm=sha1", base_url.trim_end_matches('/'), sha1.to_ascii_lowercase());
        let Some(version) = acquisition::metadata(client, &url, user_agent, max_metadata_bytes, policy, &progress).await? else { return Ok(None) };
        let file_url = exact_file_url(&version, sha1, expected_size)?;
        let project_id = version.get("project_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).ok_or_else(|| FetcherError::CacheError("Modrinth 文件缺少项目关联".into()))?;
        let version_id = version.get("id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).ok_or_else(|| FetcherError::CacheError("Modrinth 文件缺少版本关联".into()))?;
        if let Some(log) = &progress { log(format!("Modrinth 已匹配准确文件（{}），开始下载", crate::foundation_cache::format_bytes(expected_size))); }
        let bytes = acquisition::download(client, &file_url, user_agent, sha1, expected_size, policy, &progress).await?;
        Ok(Some(FetchedModrinthFile { bytes, identity: ModrinthFileIdentity {
            project_id: project_id.into(), version_id: version_id.into(), sha1: sha1.to_ascii_lowercase(), size: expected_size,
            environment: version.pointer("/minecraft_mod/environment").and_then(|v| v.as_str()).or_else(|| version.get("environment").and_then(|v| v.as_str())).map(str::to_string),
        } }))
    }


    pub async fn search(
        client: &reqwest::Client,
        base_url: &str,
        user_agent: &str,
        query: &ModpackSearchQuery,
    ) -> Result<ModpackSearchResult, FetcherError> {
        let mut facets: Vec<Vec<String>> = vec![vec!["project_type:modpack".to_string()]];
        if let Some(ref l) = query.loader {
            facets.push(vec![format!("categories:{:?}", l).to_lowercase()]);
        }
        if let Some(ref v) = query.game_version {
            facets.push(vec![format!("versions:{}", v)]);
        }

        let facets_json = serde_json::to_string(&facets).unwrap_or_default();
        let index_param = match query.sort_by {
            ModpackSortBy::Downloads => "downloads",
            ModpackSortBy::Updated => "updated",
            ModpackSortBy::Newest => "newest",
            ModpackSortBy::Relevance => "relevance",
        };

        let url = format!(
            "{}/search?query={}&facets={}&index={}&offset={}&limit={}",
            base_url.trim_end_matches('/'),
            urlencoding_simple(query.keyword.as_deref().unwrap_or("")),
            urlencoding_simple(&facets_json),
            index_param,
            query.offset,
            query.limit.clamp(1, 50)
        );

        let mut attempts = 0;
        let res = loop {
            attempts += 1;
            match client
                .get(&url)
                .header("User-Agent", user_agent)
                .send()
                .await
            {
                Ok(r) => break Ok(r),
                Err(_e) if attempts <= 3 => {
                    tokio::time::sleep(std::time::Duration::from_millis(500 * attempts)).await;
                    continue;
                }
                Err(e) => {
                    break Err(FetcherError::HttpError {
                        url: url.clone(),
                        message: e.to_string(),
                    });
                }
            }
        }?;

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

    pub async fn get_detail(
        client: &reqwest::Client,
        base_url: &str,
        user_agent: &str,
        raw_id: &str,
    ) -> Result<ModpackDetail, FetcherError> {
        let proj_url = format!("{}/project/{}", base_url.trim_end_matches('/'), raw_id);
        let res = client
            .get(&proj_url)
            .header("User-Agent", user_agent)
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

        let vers_url = format!("{}/project/{}/version", base_url.trim_end_matches('/'), raw_id);
        let vers_res = client
            .get(&vers_url)
            .header("User-Agent", user_agent)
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
                versions.push(Self::parse_version(v));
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

    /// 将单个 Modrinth version 对象映射为统一版本摘要，并展开其全部 files 为 resources。
    ///
    /// Modrinth 没有原生 per-file 服务端标志，因此不会按文件名推断 `server` 角色；
    /// `primary` 标记决定默认资源，其余文件作为 `additional` 资源保留。
    pub fn parse_version(v: &serde_json::Value) -> ModpackVersionSummary {
        let version_id = v.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let version_name = v.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let version_number = v.get("version_number").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let channel_str = v.get("version_type").and_then(|x| x.as_str()).unwrap_or("release");
        let channel = match channel_str {
            "beta" => ReleaseChannel::Beta,
            "alpha" => ReleaseChannel::Alpha,
            _ => ReleaseChannel::Release,
        };
        let published_at = v.get("date_published").and_then(|x| x.as_str()).unwrap_or("").to_string();

        let file_values: Vec<&serde_json::Value> = v
            .get("files")
            .and_then(|x| x.as_array())
            .map(|arr| arr.iter().collect())
            .unwrap_or_default();

        // 主文件：优先平台 primary 标记；若都未标记则回退首个文件（与官方文档一致）。
        let primary_idx = file_values
            .iter()
            .position(|f| f.get("primary").and_then(|p| p.as_bool()).unwrap_or(false))
            .unwrap_or(0);

        let mut resources = Vec::with_capacity(file_values.len());
        let mut primary_file: Option<ModpackFile> = None;
        for (idx, f) in file_values.iter().enumerate() {
            let is_primary = !file_values.is_empty() && idx == primary_idx;
            let resource = modrinth_file_to_resource(f, channel_str, &published_at, is_primary);
            if is_primary || primary_file.is_none() {
                primary_file = Some(modpack_file_from_resource(&resource));
            }
            resources.push(resource);
        }
        let primary_file = primary_file.unwrap_or_else(|| ModpackFile {
            file_id: version_id.clone(),
            filename: "modpack.mrpack".to_string(),
            size_bytes: 0,
            download_url: None,
            is_download_restricted: false,
            hashes: std::collections::HashMap::new(),
            server_pack_kind: ServerPackKind::ClientManifestOnly {
                mod_count: 0,
                has_loader_installer: false,
            },
        });

        let g_vers: Vec<String> = v
            .get("game_versions")
            .and_then(|x| x.as_array())
            .map(|arr| arr.iter().filter_map(|s| s.as_str().map(|x| x.to_string())).collect())
            .unwrap_or_default();

        let l_list: Vec<ModLoaderType> = v
            .get("loaders")
            .and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| {
                        match s.as_str()?.to_lowercase().as_str() {
                            "neoforge" => Some(ModLoaderType::NeoForge),
                            "forge" => Some(ModLoaderType::Forge),
                            "fabric" => Some(ModLoaderType::Fabric),
                            "quilt" => Some(ModLoaderType::Quilt),
                            _ => None,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        ModpackVersionSummary {
            version_id,
            version_name,
            version_number,
            channel,
            game_versions: g_vers,
            loaders: l_list,
            published_at,
            download_count: v.get("downloads").and_then(|x| x.as_u64()).unwrap_or(0),
            primary_file,
            resources,
        }
    }
}

/// 将 Modrinth file JSON 对象映射为版本资源（保留原始 file_type，缺失即 null）。
fn modrinth_file_to_resource(
    f: &serde_json::Value,
    channel: &str,
    published_at: &str,
    primary: bool,
) -> VersionResource {
    let file_id = f.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let filename = f.get("filename").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let size_bytes = f.get("size").and_then(|x| x.as_u64());
    let download_url = f.get("url").and_then(|x| x.as_str()).map(|s| s.to_string());
    let file_type = f.get("file_type").and_then(|x| x.as_str()).map(|s| s.to_string());

    let mut hashes = std::collections::HashMap::new();
    if let Some(h_obj) = f.get("hashes").and_then(|x| x.as_object()) {
        for (algo, val) in h_obj {
            if let Some(s) = val.as_str() {
                hashes.insert(algo.clone(), s.to_string());
            }
        }
    }

    VersionResource {
        file_id,
        filename,
        size_bytes,
        download_url,
        hashes,
        role: if primary {
            VersionResourceRole::Default
        } else {
            VersionResourceRole::Additional
        },
        primary,
        // Modrinth 无原生 per-file 服务端标志，禁止按文件名推断。
        is_server_pack: false,
        recommended: primary,
        file_type,
        channel: Some(channel.to_string()),
        upload_date: if published_at.is_empty() {
            None
        } else {
            Some(published_at.to_string())
        },
        // Modrinth 仅提供 version 级下载计数，不提供 per-file 计数。
        download_count: None,
        is_download_restricted: false,
    }
}

fn modpack_file_from_resource(r: &VersionResource) -> ModpackFile {
    ModpackFile {
        file_id: r.file_id.clone(),
        filename: r.filename.clone(),
        size_bytes: r.size_bytes.unwrap_or(0),
        download_url: r.download_url.clone(),
        is_download_restricted: r.download_url.is_none(),
        hashes: r.hashes.clone(),
        server_pack_kind: ServerPackKind::ClientManifestOnly {
            mod_count: 0,
            has_loader_installer: false,
        },
    }
}

pub(crate) fn urlencoding_simple(s: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_with_multiple_files_exposes_all_resources() {
        let v = serde_json::json!({
            "id": "FLkaba1E",
            "name": "15.0.0-beta.3 for 26.3",
            "version_number": "15.0.0-beta.3",
            "version_type": "beta",
            "date_published": "2026-11-01T10:43:19.109719Z",
            "downloads": 65892u64,
            "game_versions": ["26.3"],
            "loaders": ["fabric"],
            "files": [
                {
                    "id": "wFY7IeBi",
                    "hashes": {"sha1": "59aae710ad53181bb0da71998e049fb748d3f513", "sha512": "7d48d0"},
                    "url": "https://cdn.modrinth.com/data/1KVo5zza/versions/FLkaba1E/Fabulously.Optimized-v15.0.0-beta.3.mrpack",
                    "filename": "Fabulously.Optimized-v15.0.0-beta.3.mrpack",
                    "primary": true,
                    "size": 173981u64,
                    "file_type": null
                },
                {
                    "id": "Ex1kRGxR",
                    "hashes": {"sha1": "37264762c75ebfc5903d6a350d8d09aa58ab4def"},
                    "url": "https://cdn.modrinth.com/data/1KVo5zza/versions/FLkaba1E/cosign-bundle.zip",
                    "filename": "cosign-bundle.zip",
                    "primary": false,
                    "size": 7465u64,
                    "file_type": "sources-jar"
                }
            ]
        });

        let summary = ModrinthArtifactFetcher::parse_version(&v);
        assert_eq!(summary.resources.len(), 2, "all version files must be exposed");

        assert_eq!(summary.resources[0].role, VersionResourceRole::Default);
        assert!(summary.resources[0].primary);
        assert!(summary.resources[0].recommended);
        assert_eq!(summary.resources[0].filename, "Fabulously.Optimized-v15.0.0-beta.3.mrpack");
        assert_eq!(summary.resources[0].channel.as_deref(), Some("beta"));
        assert_eq!(summary.resources[0].download_count, None, "no per-file downloads on Modrinth");
        assert!(summary.resources[0].file_type.is_none());
        assert!(!summary.resources[0].is_server_pack);

        assert_eq!(summary.resources[1].role, VersionResourceRole::Additional);
        assert!(!summary.resources[1].primary);
        assert!(!summary.resources[1].recommended);
        assert_eq!(summary.resources[1].filename, "cosign-bundle.zip");
        assert_eq!(summary.resources[1].file_type.as_deref(), Some("sources-jar"));
        // 不按文件名/类型推断服务端角色。
        assert!(!summary.resources[1].is_server_pack);

        // primary_file 向后兼容仍为 primary 标记的文件。
        assert_eq!(summary.primary_file.filename, "Fabulously.Optimized-v15.0.0-beta.3.mrpack");
        assert_eq!(summary.channel, ReleaseChannel::Beta);
    }

    #[test]
    fn exact_byte_validation_accepts_only_original_hash_and_size() {
        let hash = "fc19318dd13128ce14344d066510a982269c241b"; // SHA-1("good")
        assert!(verify_exact_bytes(b"good", hash, 4).is_ok());
        assert!(matches!(verify_exact_bytes(b"evil", hash, 4), Err(FetcherError::ChecksumMismatch { .. })));
        assert!(matches!(verify_exact_bytes(b"good!", hash, 4), Err(FetcherError::ChecksumMismatch { .. })));
    }

    #[test]
    fn exact_candidate_requires_original_hash_size_and_official_cdn() {
        let hash = "fc19318dd13128ce14344d066510a982269c241b";
        let mut version = serde_json::json!({"files":[{"hashes":{"sha1": hash}, "size":4, "url":"https://cdn.modrinth.com/data/test.jar"}]});
        assert!(exact_file_url(&version, hash, 4).is_ok());
        assert!(exact_file_url(&version, hash, 5).is_err());
        assert!(exact_file_url(&version, "0000000000000000000000000000000000000000", 4).is_err());
        version["files"][0]["url"] = serde_json::json!("https://cdn.modrinth.com.evil.test/test.jar");
        assert!(exact_file_url(&version, hash, 4).is_err());
    }

    #[test]
    fn version_without_primary_flag_falls_back_to_first_file() {
        let v = serde_json::json!({
            "id": "v1", "name": "1.0", "version_number": "1.0", "version_type": "release",
            "date_published": "2026-01-01T00:00:00Z", "downloads": 1u64,
            "game_versions": ["1.20.1"], "loaders": ["fabric"],
            "files": [
                {"id": "a", "filename": "a.mrpack", "url": "https://x/a.mrpack", "size": 10u64, "hashes": {}, "primary": false, "file_type": null},
                {"id": "b", "filename": "b.zip", "url": "https://x/b.zip", "size": 5u64, "hashes": {}, "primary": false, "file_type": null}
            ]
        });
        let summary = ModrinthArtifactFetcher::parse_version(&v);
        assert_eq!(summary.resources.len(), 2);
        assert_eq!(summary.resources[0].role, VersionResourceRole::Default);
        assert_eq!(summary.resources[1].role, VersionResourceRole::Additional);
        assert_eq!(summary.primary_file.filename, "a.mrpack");
    }
    #[tokio::test]
    async fn fetch_exact_file_returns_none_for_missing_hash() {
        let app = axum::Router::new()
            .route("/version_file/e7208cf7fbd8ff97c20446be454f17e7c4177812", axum::routing::get(
                || async {
                    axum::Json(serde_json::json!({
                        "files": [{
                            "hashes": {"sha1": "e7208cf7fbd8ff97c20446be454f17e7c4177812"},
                            "url": "https://cdn.modrinth.com/data/fixture.jar",
                            "size": 4u64
                        }]
                    }))
                }
            ))
            .route("/version_file/badhash", axum::routing::get(|| async { axum::http::StatusCode::NOT_FOUND }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let client = reqwest::Client::new();
        let not_found = ModrinthArtifactFetcher::fetch_exact_file(&client, &base, "test", "0000000000000000000000000000000000000000", 4, 128 * 1024 * 1024, 1024 * 1024, None).await.unwrap();
        assert!(not_found.is_none());
        server.abort();
    }
}
