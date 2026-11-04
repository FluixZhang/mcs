use crate::fetcher::types::*;
use crate::modpack::*;

pub struct CurseForgeArtifactFetcher;

impl CurseForgeArtifactFetcher {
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
