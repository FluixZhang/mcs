use crate::fetcher::types::*;
use crate::modpack::*;

pub struct ModrinthArtifactFetcher;

impl ModrinthArtifactFetcher {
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
        let url = format!(
            "{}/search?query={}&facets={}&offset={}&limit={}",
            base_url.trim_end_matches('/'),
            urlencoding_simple(query.keyword.as_deref().unwrap_or("")),
            urlencoding_simple(&facets_json),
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
