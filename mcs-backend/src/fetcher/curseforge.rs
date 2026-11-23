use crate::fetcher::types::*;
use crate::modpack::*;
use crate::fetcher::modrinth::urlencoding_simple;

pub struct CurseForgeArtifactFetcher;

impl CurseForgeArtifactFetcher {
    /// 搜索 CurseForge 整合包 (完整映射 sortField, gameVersion, modLoaderType, 分页 totalCount 与元数据)
    pub async fn search(
        client: &reqwest::Client,
        base_url: &str,
        api_key: &str,
        query: &ModpackSearchQuery,
    ) -> Result<ModpackSearchResult, FetcherError> {
        // CurseForge sortField 映射:
        // 1 = Featured (推荐/综合)
        // 2 = Popularity (热度)
        // 3 = LastUpdated (最新更新)
        // 4 = Name
        // 5 = Author
        // 6 = TotalDownloads (总下载量)
        let (sort_field, sort_order) = match query.sort_by {
            ModpackSortBy::Downloads => (6, "desc"),
            ModpackSortBy::Updated => (3, "desc"),
            ModpackSortBy::Newest => (1, "desc"),
            ModpackSortBy::Relevance => (2, "desc"),
        };

        // modLoaderType 映射: 1=Forge, 4=Fabric, 6=NeoForge
        let loader_param = match query.loader {
            Some(ModLoaderType::Forge) => "&modLoaderType=1",
            Some(ModLoaderType::Fabric) => "&modLoaderType=4",
            Some(ModLoaderType::NeoForge) => "&modLoaderType=6",
            _ => "",
        };

        let game_ver_param = match &query.game_version {
            Some(v) if !v.trim().is_empty() && v != "all" => {
                format!("&gameVersion={}", urlencoding_simple(v))
            }
            _ => String::new(),
        };

        let url = format!(
            "{}/mods/search?gameId=432&classId=4471&searchFilter={}&index={}&pageSize={}&sortField={}&sortOrder={}{}{}",
            base_url.trim_end_matches('/'),
            urlencoding_simple(query.keyword.as_deref().unwrap_or("")),
            query.offset,
            query.limit.clamp(1, 50),
            sort_field,
            sort_order,
            loader_param,
            game_ver_param
        );

        let mut req = client.get(&url);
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
        let total_count = payload
            .get("pagination")
            .and_then(|p| p.get("totalCount"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        let hits_array = payload.get("data").and_then(|v| v.as_array());

        let mut hits = Vec::new();
        if let Some(arr) = hits_array {
            for item in arr {
                let id_num = item.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                let slug = item.get("slug").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let summary = item.get("summary").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let icon_url = item
                    .get("logo")
                    .and_then(|l| l.get("thumbnailUrl"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let download_count = item.get("downloadCount").and_then(|v| v.as_u64()).unwrap_or(0);

                let authors = item
                    .get("authors")
                    .and_then(|a| a.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| {
                                x.get("name").and_then(|n| n.as_str()).map(|n| ModpackAuthor {
                                    name: n.to_string(),
                                    url: x.get("url").and_then(|u| u.as_str()).map(|u| u.to_string()),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                let categories = item
                    .get("categories")
                    .and_then(|c| c.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.get("name").and_then(|n| n.as_str()).map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();

                // 从 latestFilesIndexes 提取支持的 game_versions 与 loaders
                let mut game_versions = Vec::new();
                let mut loaders = Vec::new();
                if let Some(indexes) = item.get("latestFilesIndexes").and_then(|i| i.as_array()) {
                    for idx in indexes {
                        if let Some(gv) = idx.get("gameVersion").and_then(|v| v.as_str()) {
                            if !game_versions.contains(&gv.to_string()) {
                                game_versions.push(gv.to_string());
                            }
                        }
                        if let Some(l_num) = idx.get("modLoader").and_then(|v| v.as_u64()) {
                            let l_type = match l_num {
                                1 => Some(ModLoaderType::Forge),
                                4 => Some(ModLoaderType::Fabric),
                                6 => Some(ModLoaderType::NeoForge),
                                _ => None,
                            };
                            if let Some(lt) = l_type {
                                if !loaders.contains(&lt) {
                                    loaders.push(lt);
                                }
                            }
                        }
                    }
                }

                hits.push(ModpackSummary {
                    id: format!("curseforge:{}", id_num),
                    provider: ModpackProvider::CurseForge,
                    raw_id: id_num.to_string(),
                    slug,
                    name,
                    summary,
                    icon_url,
                    banner_url: None,
                    authors,
                    download_count,
                    follows_count: None,
                    categories,
                    game_versions,
                    loaders,
                    updated_at: item.get("dateModified").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                });
            }
        }

        Ok(ModpackSearchResult {
            total: if total_count > 0 { total_count } else { hits.len() as u64 },
            offset: query.offset,
            limit: query.limit,
            hits,
        })
    }

    pub async fn batch_get_projects(
        client: &reqwest::Client,
        base_url: &str,
        api_key: &str,
        project_ids: &[u64],
    ) -> Result<Vec<crate::fetcher::types::CurseForgeProjectMeta>, FetcherError> {
        let mut projects = Vec::new();
        for ids in project_ids.chunks(50) {
            let url = format!("{}/mods", base_url.trim_end_matches('/'));
            let mut request = client.post(&url);
            if !api_key.is_empty() { request = request.header("x-api-key", api_key); }
            let response = request.json(&serde_json::json!({"modIds": ids})).send().await
                .map_err(|e| FetcherError::HttpError { url: url.clone(), message: e.to_string() })?;
            if !response.status().is_success() {
                return Err(FetcherError::HttpStatusError { url, status: response.status().as_u16(), body: response.text().await.unwrap_or_default() });
            }
            let body: serde_json::Value = response.json().await?;
            if let Some(data) = body.get("data").and_then(|v| v.as_array()) {
                for item in data {
                    let Some(id) = item.get("id").and_then(|v| v.as_u64()).filter(|id| ids.contains(id)) else { continue };
                    let Some(slug) = item.get("slug").and_then(|v| v.as_str()).filter(|slug| official_mod_download_url(slug, 1).is_some()) else { continue };
                    projects.push(crate::fetcher::types::CurseForgeProjectMeta {
                        id, slug: slug.to_owned(), name: item.get("name").and_then(|v| v.as_str()).unwrap_or("").to_owned(),
                    });
                }
            }
        }
        Ok(projects)
    }

    /// 获取特定 Mod/整合包的项目详情
    pub async fn get_mod(
        client: &reqwest::Client,
        base_url: &str,
        api_key: &str,
        mod_id: u64,
    ) -> Result<serde_json::Value, FetcherError> {
        let url = format!("{}/mods/{}", base_url.trim_end_matches('/'), mod_id);
        let mut req = client.get(&url);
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
        Ok(payload.get("data").cloned().unwrap_or(payload))
    }

    /// 获取指定 Mod/整合包的完整 HTML 格式富文本介绍
    pub async fn get_mod_description(
        client: &reqwest::Client,
        base_url: &str,
        api_key: &str,
        mod_id: u64,
    ) -> Result<String, FetcherError> {
        let url = format!("{}/mods/{}/description", base_url.trim_end_matches('/'), mod_id);
        let mut req = client.get(&url);
        if !api_key.is_empty() {
            req = req.header("x-api-key", api_key);
        }

        let res = req.send().await.map_err(|e| FetcherError::HttpError {
            url: url.clone(),
            message: e.to_string(),
        })?;

        if !res.status().is_success() {
            return Ok(String::new());
        }

        let payload: serde_json::Value = res.json().await?;
        Ok(payload.get("data").and_then(|v| v.as_str()).unwrap_or("").to_string())
    }

    /// 获取指定文件的 Changelog HTML
    pub async fn get_file_changelog(
        client: &reqwest::Client,
        base_url: &str,
        api_key: &str,
        mod_id: u64,
        file_id: u64,
    ) -> Result<String, FetcherError> {
        let url = format!("{}/mods/{}/files/{}/changelog", base_url.trim_end_matches('/'), mod_id, file_id);
        let mut req = client.get(&url);
        if !api_key.is_empty() {
            req = req.header("x-api-key", api_key);
        }

        let res = req.send().await.map_err(|e| FetcherError::HttpError {
            url: url.clone(),
            message: e.to_string(),
        })?;

        if !res.status().is_success() {
            return Ok(String::new());
        }

        let payload: serde_json::Value = res.json().await?;
        Ok(payload.get("data").and_then(|v| v.as_str()).unwrap_or("").to_string())
    }

    /// 获取指定 Mod/整合包的所有文件列表
    pub async fn get_mod_files(
        client: &reqwest::Client,
        base_url: &str,
        api_key: &str,
        mod_id: u64,
    ) -> Result<Vec<CurseForgeFileMeta>, FetcherError> {
        let url = format!("{}/mods/{}/files", base_url.trim_end_matches('/'), mod_id);
        let mut req = client.get(&url);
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
        let files_arr = payload.get("data").and_then(|v| v.as_array());

        let mut results = Vec::new();
        if let Some(arr) = files_arr {
            for item in arr {
                results.push(Self::parse_file_item(item, mod_id));
            }
        }

        Ok(results)
    }

    /// 批量获取文件元数据
    pub async fn batch_get_files(
        client: &reqwest::Client,
        base_url: &str,
        api_key: &str,
        file_ids: &[u64],
    ) -> Result<Vec<CurseForgeFileMeta>, FetcherError> {
        let url = format!("{}/mods/files", base_url.trim_end_matches('/'));
        let mut req = client.post(&url).json(&serde_json::json!({
            "fileIds": file_ids
        }));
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
        let files_arr = payload.get("data").and_then(|v| v.as_array());

        let mut results = Vec::new();
        if let Some(arr) = files_arr {
            for item in arr {
                let mod_id = item.get("modId").and_then(|v| v.as_u64()).unwrap_or(0);
                results.push(Self::parse_file_item(item, mod_id));
            }
        }

        Ok(results)
    }

    /// 将 CurseForge File JSON 对象映射为统一元数据（字段缺失时保留默认值，不伪造直链）
    pub fn parse_file_item(item: &serde_json::Value, mod_id: u64) -> CurseForgeFileMeta {
        let id = item.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
        let display_name = item.get("displayName").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let file_name = item.get("fileName").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let size_bytes = item.get("fileLength").and_then(|v| v.as_u64()).unwrap_or(0);
        let download_url = item.get("downloadUrl").and_then(|v| v.as_str()).map(|s| s.to_string());
        let is_server_pack = item.get("isServerPack").and_then(|v| v.as_bool()).unwrap_or(false);
        let server_pack_file_id = item.get("serverPackFileId").and_then(|v| v.as_u64());

        let mut sha1 = None;
        if let Some(hashes) = item.get("hashes").and_then(|h| h.as_array()) {
            for h in hashes {
                if h.get("algo").and_then(|v| v.as_u64()) == Some(1) {
                    sha1 = h.get("value").and_then(|v| v.as_str()).map(|s| s.to_string());
                }
            }
        }

        let mut game_versions = Vec::new();
        if let Some(gv) = item.get("gameVersions").and_then(|v| v.as_array()) {
            for g in gv {
                if let Some(s) = g.as_str() {
                    game_versions.push(s.to_string());
                }
            }
        }

        CurseForgeFileMeta {
            id,
            mod_id,
            display_name,
            file_name,
            size_bytes,
            download_url,
            sha1,
            is_server_pack,
            server_pack_file_id,
            game_versions,
            published_at: item.get("fileDate").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            download_count: item.get("downloadCount").and_then(|v| v.as_u64()).unwrap_or(0),
            release_type: item.get("releaseType").and_then(|v| v.as_u64()).unwrap_or(1) as u32,
        }
    }
}

/// Official browser download URL. Numeric project IDs are not slugs.
pub fn official_mod_download_url(slug: &str, file_id: u64) -> Option<String> {
    if slug.is_empty() || slug.len() > 200 || file_id == 0
        || !slug.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        || !slug.bytes().any(|c| c.is_ascii_lowercase())
    {
        return None;
    }
    Some(format!("https://www.curseforge.com/minecraft/mc-mods/{slug}/download/{file_id}"))
}

/// CurseForge releaseType 映射为统一发布渠道字符串（1=release, 2=beta, 3=alpha）
pub fn release_channel_str(release_type: u32) -> &'static str {
    match release_type {
        2 => "beta",
        3 => "alpha",
        _ => "release",
    }
}

impl CurseForgeFileMeta {
    /// 转换为版本资源（直接使用平台原始字段，缺失即 null，不伪造 name/size/url）
    pub fn to_resource(
        &self,
        role: VersionResourceRole,
        primary: bool,
        recommended: bool,
    ) -> VersionResource {
        let mut hashes = std::collections::HashMap::new();
        if let Some(h) = &self.sha1 {
            hashes.insert("sha1".to_string(), h.clone());
        }
        VersionResource {
            file_id: self.id.to_string(),
            filename: self.file_name.clone(),
            size_bytes: Some(self.size_bytes),
            download_url: self.download_url.clone(),
            hashes,
            role,
            primary,
            is_server_pack: self.is_server_pack,
            recommended,
            file_type: None,
            channel: Some(release_channel_str(self.release_type).to_string()),
            upload_date: if self.published_at.is_empty() {
                None
            } else {
                Some(self.published_at.clone())
            },
            download_count: Some(self.download_count),
            is_download_restricted: self.download_url.is_none(),
        }
    }
}

/// 将客户端文件与其平台明确关联的服务端包组装为版本资源清单。
/// 若存在关联服务端包，则推荐安装该服务端包（recommended = true）。
pub fn build_version_resources(
    client: &CurseForgeFileMeta,
    server: Option<&CurseForgeFileMeta>,
) -> Vec<VersionResource> {
    if client.is_server_pack {
        return vec![client.to_resource(VersionResourceRole::Server, false, true)];
    }
    let mut resources = vec![client.to_resource(
        VersionResourceRole::Default,
        true,
        server.is_none(),
    )];
    if let Some(server) = server {
        resources.push(server.to_resource(VersionResourceRole::Server, false, true));
    }
    resources
}

/// 将 CurseForge 文件列表分组为逻辑发布版本。
///
/// 平台通过客户端文件的 `serverPackFileId` 明确关联的服务端包不会作为独立版本列出，
/// 而是作为该客户端版本的 `server` 资源挂载；未被任何客户端文件关联的独立服务端包保留为单独版本。
///
/// 注意：`isServerPack` / `serverPackFileId` 仅为平台声明（服务端资源），
/// 并不保证该文件是可直接启动的服务端包（实测存在被标记为 server 但实为 PrismLauncher 客户端包的情况）。
/// 此处只如实透传平台字段与真实 name/size/url，不做可开服推断、不自动启动。
pub fn build_versions(
    files: &[CurseForgeFileMeta],
    servers: &std::collections::HashMap<u64, CurseForgeFileMeta>,
) -> Vec<ModpackVersionSummary> {
    let linked_server_ids: std::collections::HashSet<u64> =
        files.iter().filter_map(|f| f.server_pack_file_id).collect();

    let mut versions = Vec::new();
    for f in files {
        // 已被其他客户端文件关联的服务端包不再作为独立版本重复列出。
        if f.is_server_pack && linked_server_ids.contains(&f.id) {
            continue;
        }

        let server = f.server_pack_file_id.and_then(|id| servers.get(&id));
        let resources = build_version_resources(f, server);

        let server_pack_kind = if f.is_server_pack {
            ServerPackKind::StandaloneServerPack
        } else if let Some(sp) = server {
            ServerPackKind::LinkedServerPack {
                companion_file_id: sp.id.to_string(),
                companion_download_url: sp.download_url.clone(),
                companion_filename: sp.file_name.clone(),
                companion_size: sp.size_bytes,
            }
        } else if let Some(sp_id) = f.server_pack_file_id {
            // 平台声明了关联但实体元数据不可得：仅保留 ID，不伪造文件名/大小/URL。
            ServerPackKind::LinkedServerPack {
                companion_file_id: sp_id.to_string(),
                companion_download_url: None,
                companion_filename: String::new(),
                companion_size: 0,
            }
        } else {
            ServerPackKind::ClientManifestOnly {
                mod_count: 0,
                has_loader_installer: false,
            }
        };

        let mut hashes = std::collections::HashMap::new();
        if let Some(h) = &f.sha1 {
            hashes.insert("sha1".to_string(), h.clone());
        }
        let primary_file = ModpackFile {
            file_id: f.id.to_string(),
            filename: f.file_name.clone(),
            size_bytes: f.size_bytes,
            download_url: f.download_url.clone(),
            is_download_restricted: f.download_url.is_none(),
            hashes,
            server_pack_kind,
        };

        let (clean_game_versions, clean_loaders) = normalize_game_versions(&f.game_versions);

        versions.push(ModpackVersionSummary {
            version_id: f.id.to_string(),
            version_name: f.display_name.clone(),
            version_number: f.file_name.clone(),
            channel: match f.release_type {
                2 => ReleaseChannel::Beta,
                3 => ReleaseChannel::Alpha,
                _ => ReleaseChannel::Release,
            },
            game_versions: clean_game_versions,
            loaders: clean_loaders,
            published_at: f.published_at.clone(),
            download_count: f.download_count,
            primary_file,
            resources,
        });
    }
    versions
}

fn normalize_game_versions(raw: &[String]) -> (Vec<String>, Vec<ModLoaderType>) {
    let mut clean_game_versions = Vec::new();
    let mut clean_loaders = Vec::new();
    for gv in raw {
        let lower = gv.to_lowercase();
        if lower.contains("forge") || lower.contains("fabric") || lower.contains("quilt") {
            if lower.contains("neoforge") {
                clean_loaders.push(ModLoaderType::NeoForge);
            } else if lower.contains("fabric") {
                clean_loaders.push(ModLoaderType::Fabric);
            } else if lower.contains("forge") {
                clean_loaders.push(ModLoaderType::Forge);
            } else if lower.contains("quilt") {
                clean_loaders.push(ModLoaderType::Quilt);
            }
        } else if gv.starts_with("1.")
            || gv.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false)
        {
            if !clean_game_versions.contains(gv) {
                clean_game_versions.push(gv.clone());
            }
        }
    }
    (clean_game_versions, clean_loaders)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_download_uses_official_slug_and_exact_file_id() {
        assert_eq!(official_mod_download_url("entityculling", 9100266).as_deref(),
            Some("https://www.curseforge.com/minecraft/mc-mods/entityculling/download/9100266"));
        for slug in ["", "448233", "../entityculling", "entityculling?x=1", "https://evil.example", "entity/culling"] {
            assert!(official_mod_download_url(slug, 9100266).is_none(), "{slug}");
        }
        assert!(official_mod_download_url("entityculling", 0).is_none());
    }

    #[tokio::test]
    async fn batch_projects_resolves_api_names_and_slugs_without_guessing() {
        let app = axum::Router::new().route("/mods", axum::routing::post(
            |axum::Json(body): axum::Json<serde_json::Value>| async move {
                assert_eq!(body["modIds"], serde_json::json!([42, 43]));
                axum::Json(serde_json::json!({"data": [
                    {"id":42,"slug":"entityculling","name":"Entity Culling"},
                    {"id":43,"slug":"../escape","name":"Invalid"},
                    {"id":999,"slug":"unrequested","name":"Unrequested"}
                ]}))
            }
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let result = CurseForgeArtifactFetcher::batch_get_projects(&reqwest::Client::new(), &url, "fixture", &[42,43]).await.unwrap();
        server.abort();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].id, 42);
        assert_eq!(result[0].slug, "entityculling");
        assert_eq!(result[0].name, "Entity Culling");
    }

    fn client_file_json() -> serde_json::Value {
        serde_json::json!({
            "id": 7097953u64,
            "modId": 715572u64,
            "displayName": "All the Mods 9-1.1.1",
            "fileName": "All the Mods 9-1.1.1.zip",
            "fileLength": 51433990u64,
            "releaseType": 1,
            "isServerPack": false,
            "serverPackFileId": 7097957u64,
            "downloadUrl": "https://edge.forgecdn.net/files/7097/953/All%20the%20Mods%209-1.1.1.zip",
            "downloadCount": 637147u64,
            "fileDate": "2025-10-12T08:48:43.657Z",
            "gameVersions": ["1.20.1", "Forge"],
            "hashes": [{"value": "bcf232e85b4d200b3e65bc02facd98a179b685dd", "algo": 1}]
        })
    }

    fn server_file_json() -> serde_json::Value {
        serde_json::json!({
            "id": 7097957u64,
            "modId": 715572u64,
            "displayName": "Server-Files-1.1.1",
            "fileName": "Server-Files-1.1.1.zip",
            "fileLength": 1138394395u64,
            "releaseType": 1,
            "isServerPack": true,
            "serverPackFileId": serde_json::Value::Null,
            "downloadUrl": "https://edge.forgecdn.net/files/7097/957/Server-Files-1.1.1.zip",
            "downloadCount": 0u64,
            "fileDate": "2025-10-12T08:50:50.933Z",
            "gameVersions": ["1.20.1", "Forge"],
            "hashes": [{"value": "99089f26bb41ad4a12a96b5ff0b4e040cda32c17", "algo": 1}]
        })
    }

    #[test]
    fn linked_server_pack_groups_into_single_release() {
        let client = CurseForgeArtifactFetcher::parse_file_item(&client_file_json(), 715572);
        let server = CurseForgeArtifactFetcher::parse_file_item(&server_file_json(), 715572);

        let mut servers = std::collections::HashMap::new();
        servers.insert(server.id, server.clone());

        // 即使列表接口把服务端包也返回了，也不得作为独立版本重复列出。
        let files = vec![client.clone(), server.clone()];
        let versions = build_versions(&files, &servers);

        assert_eq!(versions.len(), 1, "linked server pack must not be a separate release");
        let v = &versions[0];
        assert_eq!(v.version_id, "7097953");
        assert_eq!(v.resources.len(), 2, "client + linked server resources");

        let client_res = &v.resources[0];
        assert_eq!(client_res.role, VersionResourceRole::Default);
        assert!(client_res.primary);
        assert!(!client_res.recommended, "server pack is the recommended resource");
        assert_eq!(client_res.filename, "All the Mods 9-1.1.1.zip");
        assert_eq!(client_res.download_count, Some(637147));
        assert_eq!(client_res.channel.as_deref(), Some("release"));

        let server_res = &v.resources[1];
        assert_eq!(server_res.role, VersionResourceRole::Server);
        assert!(server_res.is_server_pack);
        assert!(server_res.recommended);
        assert!(!server_res.primary);
        assert_eq!(server_res.file_id, "7097957");
        // 真实文件名/大小/直链，绝不伪造
        assert_eq!(server_res.filename, "Server-Files-1.1.1.zip");
        assert_eq!(server_res.size_bytes, Some(1138394395));
        assert_eq!(
            server_res.download_url.as_deref(),
            Some("https://edge.forgecdn.net/files/7097/957/Server-Files-1.1.1.zip")
        );

        // primary_file 向后兼容仍为客户端本体，但携带真实关联服务端包信息。
        assert_eq!(v.primary_file.file_id, "7097953");
        match &v.primary_file.server_pack_kind {
            ServerPackKind::LinkedServerPack {
                companion_file_id,
                companion_filename,
                companion_size,
                companion_download_url,
            } => {
                assert_eq!(companion_file_id, "7097957");
                assert_eq!(companion_filename, "Server-Files-1.1.1.zip");
                assert_eq!(*companion_size, 1138394395);
                assert!(companion_download_url.is_some());
            }
            other => panic!("expected LinkedServerPack, got {other:?}"),
        }
    }

    #[test]
    fn unlinked_standalone_server_pack_stays_its_own_release() {
        let server = CurseForgeArtifactFetcher::parse_file_item(&server_file_json(), 715572);
        let versions = build_versions(&[server.clone()], &std::collections::HashMap::new());
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].resources.len(), 1);
        assert_eq!(versions[0].resources[0].role, VersionResourceRole::Server);
        assert!(versions[0].resources[0].recommended);
    }

    #[test]
    fn missing_linked_server_metadata_is_not_fabricated() {
        let client = CurseForgeArtifactFetcher::parse_file_item(&client_file_json(), 715572);
        let versions = build_versions(&[client], &std::collections::HashMap::new());
        assert_eq!(versions.len(), 1);
        // 无实体服务端元数据时不挂载服务端资源，也不编造文件名/大小/URL。
        assert_eq!(versions[0].resources.len(), 1);
        assert_eq!(versions[0].resources[0].role, VersionResourceRole::Default);
        assert!(versions[0].resources[0].recommended);
        match &versions[0].primary_file.server_pack_kind {
            ServerPackKind::LinkedServerPack {
                companion_file_id,
                companion_filename,
                companion_size,
                companion_download_url,
            } => {
                assert_eq!(companion_file_id, "7097957");
                assert!(companion_filename.is_empty());
                assert_eq!(*companion_size, 0);
                assert!(companion_download_url.is_none());
            }
            other => panic!("expected LinkedServerPack, got {other:?}"),
        }
    }

    #[test]
    fn fabulously_optimized_linked_resource_matches_live_api() {
        // Live API 实测: mod 396246, release 8211462 -> serverPackFileId 8211493。
        let client_json = serde_json::json!({
            "id": 8211462u64, "modId": 396246u64,
            "displayName": "5.13.0 for 1.20.6",
            "fileName": "Fabulously.Optimized-5.13.0.zip",
            "fileLength": 399906u64, "releaseType": 1,
            "isServerPack": false, "serverPackFileId": 8211493u64,
            "downloadUrl": "https://edge.forgecdn.net/files/8211/462/Fabulously.Optimized-5.13.0.zip",
            "downloadCount": 992u64, "fileDate": "2026-06-07T15:27:36.61Z",
            "gameVersions": ["Fabric", "1.20.6"],
            "hashes": [{"value": "423ff6fecbb46f408961ad62b5208247e8e70d6e", "algo": 1}]
        });
        let server_json = serde_json::json!({
            "id": 8211493u64, "modId": 396246u64,
            "displayName": "5.13.0 for 1.20.6 (MultiMC legacy)",
            "fileName": "Fabulously Optimized 5.13.0.zip",
            "fileLength": 37397456u64, "releaseType": 1,
            "isServerPack": true, "serverPackFileId": serde_json::Value::Null,
            "parentProjectFileId": 8211462u64,
            "downloadUrl": "https://edge.forgecdn.net/files/8211/493/Fabulously%20Optimized%205.13.0.zip",
            "downloadCount": 0u64, "fileDate": "2026-06-07T15:33:10.87Z",
            "gameVersions": ["Fabric", "1.20.6"],
            "hashes": [{"value": "19637fe6d2f71ff0a21d04a2ff0c06d3145dd1f4", "algo": 1}]
        });

        let client = CurseForgeArtifactFetcher::parse_file_item(&client_json, 396246);
        let server = CurseForgeArtifactFetcher::parse_file_item(&server_json, 396246);
        let mut servers = std::collections::HashMap::new();
        servers.insert(server.id, server);
        let versions = build_versions(&[client], &servers);

        assert_eq!(versions.len(), 1);
        let v = &versions[0];
        assert_eq!(v.resources.len(), 2);
        let server_res = &v.resources[1];
        assert_eq!(server_res.role, VersionResourceRole::Server);
        assert!(server_res.recommended);
        // 真实 name/size/url 透传，即使该“服务端”资源实为 PrismLauncher 客户端包。
        assert_eq!(server_res.filename, "Fabulously Optimized 5.13.0.zip");
        assert_eq!(server_res.size_bytes, Some(37397456));
        assert_eq!(server_res.file_id, "8211493");
        // 平台声明为 server，但不保证可自动开服。
        assert!(server_res.is_server_pack);
        // 客户端资源标记为 default，且不再是推荐项。
        assert_eq!(v.resources[0].role, VersionResourceRole::Default);
        assert!(!v.resources[0].recommended);
    }
}
