use crate::fetcher::types::*;

pub struct VanillaArtifactFetcher;

impl VanillaArtifactFetcher {
    /// 从 Mojang 官方 version_manifest_v2 中查询指定版本的 server.jar 元数据
    pub async fn resolve_server_meta(
        client: &reqwest::Client,
        manifest_url: &str,
        mc_version: &str,
    ) -> Result<VanillaServerMeta, FetcherError> {
        let res = client
            .get(manifest_url)
            .send()
            .await
            .map_err(|e| FetcherError::HttpError {
                url: manifest_url.to_string(),
                message: e.to_string(),
            })?;

        if !res.status().is_success() {
            let status = res.status().as_u16();
            let body = res.text().await.unwrap_or_default();
            return Err(FetcherError::HttpStatusError {
                url: manifest_url.to_string(),
                status,
                body,
            });
        }

        let manifest: serde_json::Value = res.json().await?;
        let versions = manifest
            .get("versions")
            .and_then(|v| v.as_array())
            .ok_or_else(|| FetcherError::NotFound("Invalid version manifest: missing 'versions'".to_string()))?;

        let version_entry = versions
            .iter()
            .find(|v| v.get("id").and_then(|id| id.as_str()) == Some(mc_version))
            .ok_or_else(|| FetcherError::NotFound(format!("Minecraft version '{}' not found in manifest", mc_version)))?;

        let detail_url = version_entry
            .get("url")
            .and_then(|u| u.as_str())
            .ok_or_else(|| FetcherError::NotFound(format!("Missing detail URL for MC {}", mc_version)))?;

        let detail_res = client
            .get(detail_url)
            .send()
            .await
            .map_err(|e| FetcherError::HttpError {
                url: detail_url.to_string(),
                message: e.to_string(),
            })?;

        if !detail_res.status().is_success() {
            let status = detail_res.status().as_u16();
            let body = detail_res.text().await.unwrap_or_default();
            return Err(FetcherError::HttpStatusError {
                url: detail_url.to_string(),
                status,
                body,
            });
        }

        let detail_json: serde_json::Value = detail_res.json().await?;
        let server_download = detail_json
            .get("downloads")
            .and_then(|d| d.get("server"))
            .ok_or_else(|| FetcherError::NotFound(format!("No official server download available for MC {}", mc_version)))?;

        let download_url = server_download
            .get("url")
            .and_then(|u| u.as_str())
            .ok_or_else(|| FetcherError::NotFound("Missing server download url".into()))?
            .to_string();

        let sha1 = server_download
            .get("sha1")
            .and_then(|s| s.as_str())
            .ok_or_else(|| FetcherError::NotFound("Missing server sha1".into()))?
            .to_string();

        let size_bytes = server_download.get("size").and_then(|s| s.as_u64());

        Ok(VanillaServerMeta {
            mc_version: mc_version.to_string(),
            download_url,
            sha1,
            size_bytes,
        })
    }
}
