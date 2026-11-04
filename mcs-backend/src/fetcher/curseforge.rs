use crate::fetcher::types::*;
use crate::modpack::*;

pub struct CurseForgeArtifactFetcher;

impl CurseForgeArtifactFetcher {
    /// 搜索 CurseForge 整合包
    pub async fn search(
        client: &reqwest::Client,
        base_url: &str,
        api_key: &str,
        query: &ModpackSearchQuery,
    ) -> Result<ModpackSearchResult, FetcherError> {
        let url = format!(
            "{}/mods/search?gameId=432&classId=4471&searchFilter={}&index={}&pageSize={}",
            base_url.trim_end_matches('/'),
            urlencoding_simple(query.keyword.as_deref().unwrap_or("")),
            query.offset,
            query.limit.clamp(1, 50)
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
        let mut files = Vec::new();
        if let Some(arr) = payload.get("data").and_then(|v| v.as_array()) {
            for item in arr {
                files.push(Self::parse_file_meta(item));
            }
        }
        Ok(files)
    }

    /// 获取指定 Mod 的单个文件元数据
    pub async fn get_file(
        client: &reqwest::Client,
        base_url: &str,
        api_key: &str,
        mod_id: u64,
        file_id: u64,
    ) -> Result<CurseForgeFileMeta, FetcherError> {
        let url = format!("{}/mods/{}/files/{}", base_url.trim_end_matches('/'), mod_id, file_id);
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
        let data = payload.get("data").unwrap_or(&payload);
        Ok(Self::parse_file_meta(data))
    }

    /// 批量解析 CurseForge 文件元数据 (POST /v1/mods/files)
    pub async fn batch_get_files(
        client: &reqwest::Client,
        base_url: &str,
        api_key: &str,
        file_ids: &[u64],
    ) -> Result<Vec<CurseForgeFileMeta>, FetcherError> {
        if file_ids.is_empty() {
            return Ok(Vec::new());
        }

        let url = format!("{}/mods/files", base_url.trim_end_matches('/'));
        let body_payload = serde_json::json!({
            "fileIds": file_ids
        });

        let mut req = client.post(&url).json(&body_payload);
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
        let mut files = Vec::new();
        if let Some(arr) = payload.get("data").and_then(|v| v.as_array()) {
            for item in arr {
                files.push(Self::parse_file_meta(item));
            }
        }
        Ok(files)
    }

    /// 解析 JSON 为统一的 CurseForgeFileMeta
    pub fn parse_file_meta(item: &serde_json::Value) -> CurseForgeFileMeta {
        let id = item.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
        let mod_id = item.get("modId").and_then(|v| v.as_u64()).unwrap_or(0);
        let display_name = item.get("displayName").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let file_name = item.get("fileName").and_then(|v| v.as_str()).unwrap_or("").to_string();

        // 提取下载链接，若接口为 null 尝试使用 Edge CDN 官方规范作为降级回退
        let download_url = item
            .get("downloadUrl")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                if id > 0 && !file_name.is_empty() {
                    Some(format!(
                        "https://edge.forgecdn.net/files/{}/{}/{}",
                        id / 1000,
                        id % 1000,
                        urlencoding_simple(&file_name)
                    ))
                } else {
                    None
                }
            });

        let is_server_pack = item.get("isServerPack").and_then(|v| v.as_bool()).unwrap_or(false);
        let server_pack_file_id = item.get("serverPackFileId").and_then(|v| v.as_u64());

        // 提取 SHA1 校验码 (CurseForge algo 1 = SHA1)
        let mut sha1 = None;
        if let Some(hashes) = item.get("hashes").and_then(|v| v.as_array()) {
            for h in hashes {
                if h.get("algo").and_then(|v| v.as_u64()) == Some(1) {
                    if let Some(val) = h.get("value").and_then(|v| v.as_str()) {
                        sha1 = Some(val.to_string());
                        break;
                    }
                }
            }
        }

        let size_bytes = item.get("fileLength").and_then(|v| v.as_u64()).unwrap_or(0);
        let game_versions = item
            .get("gameVersions")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        CurseForgeFileMeta {
            id,
            mod_id,
            display_name,
            file_name,
            download_url,
            is_server_pack,
            server_pack_file_id,
            sha1,
            size_bytes,
            game_versions,
        }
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
