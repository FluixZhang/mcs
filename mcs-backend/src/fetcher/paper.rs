use crate::fetcher::types::*;

pub struct PaperArtifactFetcher;

impl PaperArtifactFetcher {
    /// 从 PaperMC 官方 API v3 查询指定版本和构建的 paper.jar 元数据
    pub async fn resolve_build_meta(
        client: &reqwest::Client,
        base_url: &str,
        mc_version: &str,
        requested_build: Option<u32>,
    ) -> Result<PaperServerMeta, FetcherError> {
        let api_url = format!(
            "{}/projects/paper/versions/{}/builds",
            base_url.trim_end_matches('/'),
            mc_version
        );

        let res = client
            .get(&api_url)
            .send()
            .await
            .map_err(|e| FetcherError::HttpError {
                url: api_url.clone(),
                message: e.to_string(),
            })?;

        if res.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(FetcherError::NotFound(format!(
                "PaperMC does not support Minecraft version '{}'",
                mc_version
            )));
        }

        if !res.status().is_success() {
            let status = res.status().as_u16();
            let body = res.text().await.unwrap_or_default();
            return Err(FetcherError::HttpStatusError {
                url: api_url,
                status,
                body,
            });
        }

        let builds_json: serde_json::Value = res.json().await?;
        let builds_arr = builds_json.as_array().ok_or_else(|| {
            FetcherError::NotFound(format!("Invalid builds payload for Paper {}", mc_version))
        })?;

        if builds_arr.is_empty() {
            return Err(FetcherError::NotFound(format!(
                "No builds found for Paper {}",
                mc_version
            )));
        }

        let target_build_json = if let Some(b_id) = requested_build {
            builds_arr
                .iter()
                .find(|item| item.get("id").and_then(|v| v.as_u64()) == Some(b_id as u64))
                .ok_or_else(|| {
                    FetcherError::NotFound(format!(
                        "Paper {} build {} not found",
                        mc_version, b_id
                    ))
                })?
        } else {
            builds_arr.last().unwrap()
        };

        let build_id = target_build_json
            .get("id")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;

        let downloads = target_build_json
            .get("downloads")
            .and_then(|d| d.as_object())
            .ok_or_else(|| {
                FetcherError::NotFound(format!(
                    "Missing downloads section in Paper {} build {}",
                    mc_version, build_id
                ))
            })?;

        let server_download = downloads
            .get("server:default")
            .or_else(|| downloads.values().find(|v| v.get("url").is_some()))
            .ok_or_else(|| {
                FetcherError::NotFound(format!(
                    "No valid server download object in Paper {} build {}",
                    mc_version, build_id
                ))
            })?;

        let filename = server_download
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("paper.jar")
            .to_string();

        let download_url = server_download
            .get("url")
            .and_then(|u| u.as_str())
            .ok_or_else(|| {
                FetcherError::NotFound(format!(
                    "Missing download url in Paper {} build {}",
                    mc_version, build_id
                ))
            })?
            .to_string();

        let sha256 = server_download
            .get("checksums")
            .and_then(|c| c.get("sha256"))
            .and_then(|s| s.as_str())
            .ok_or_else(|| {
                FetcherError::NotFound(format!(
                    "Missing sha256 checksum in Paper {} build {}",
                    mc_version, build_id
                ))
            })?
            .to_string();

        let size_bytes = server_download.get("size").and_then(|s| s.as_u64()).unwrap_or(0);

        Ok(PaperServerMeta {
            mc_version: mc_version.to_string(),
            build_id,
            filename,
            download_url,
            sha256,
            size_bytes,
        })
    }
}
