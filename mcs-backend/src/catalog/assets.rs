//! Authenticated opaque registry, not a general URL proxy or file download service.
use super::*;
use sha2::{Digest, Sha256};

impl Catalog {
    pub(super) fn icon(&self, provider: Provider, raw: Option<&str>) -> Option<String> {
        let url = raw.filter(|url| safe_icon(provider, url))?;
        // This hash identifies a registry entry, not a verified content digest.
        let key = format!("{:x}", Sha256::digest(url.as_bytes()));
        let mut memory = self.memory.lock().unwrap();
        if memory.assets.len() >= ASSET_REGISTRY_MAX_ENTRIES && !memory.assets.contains_key(&key) {
            memory.assets.clear();
        }
        memory.assets.insert(key.clone(), url.into());
        Some(format!("/api/catalog/assets/{key}"))
    }

    pub async fn asset(&self, key: &str) -> Result<Response> {
        if key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(Error::missing());
        }
        let url = {
            let memory = self.memory.lock().unwrap();
            if let Some((expires, mime, bytes)) = memory.images.get(key) {
                if *expires > Instant::now() {
                    return Ok(image_response(mime.clone(), bytes.clone()));
                }
            }
            memory.assets.get(key).cloned().ok_or_else(Error::missing)?
        };
        let provider = if safe_icon(Provider::Mr, &url) { Provider::Mr } else { Provider::Cf };
        self.check_cooldown(provider)?;
        let _permit = self.permit().await?;
        self.check_cooldown(provider)?;
        let user_agent = self.ua().await;
        let timeout = Duration::from_secs(self.setting("catalog_request_timeout_secs").await);
        let (mime, bytes) = tokio::time::timeout(timeout, async {
            // Credentials are never attached to CDN requests. Redirects are disabled.
            let mut response = self.client.get(&url).header("User-Agent", user_agent)
                .send().await.map_err(|_| Error::upstream())?;
            if response.status() == StatusCode::TOO_MANY_REQUESTS {
                return Err(self.rate_limited(provider, response.headers()));
            }
            if !response.status().is_success() {
                return Err(Error::upstream());
            }
            let mime = response.headers().get("content-type")
                .and_then(|value| value.to_str().ok()).unwrap_or("")
                .split(';').next().unwrap_or("").to_owned();
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| Error::upstream())? {
                if bytes.len() + chunk.len() > IMAGE_MAX_BYTES {
                    return Err(Error::upstream());
                }
                bytes.extend_from_slice(&chunk);
            }
            if !image_magic(&mime, &bytes) {
                return Err(Error::upstream());
            }
            Ok((mime, bytes))
        }).await.map_err(|_| Error::upstream())??;
        {
            let mut memory = self.memory.lock().unwrap();
            if memory.images.len() >= IMAGE_CACHE_MAX_ENTRIES
                || memory.images.values().map(|(_, _, bytes)| bytes.len()).sum::<usize>() + bytes.len() > IMAGE_CACHE_MAX_BYTES
            {
                memory.images.clear();
            }
            memory.images.insert(key.into(), (
                Instant::now() + Duration::from_secs(IMAGE_CACHE_TTL_SECS),
                mime.clone(), bytes.clone(),
            ));
        }
        Ok(image_response(mime, bytes))
    }
}

pub(super) fn safe_icon(provider: Provider, raw: &str) -> bool {
    reqwest::Url::parse(raw).is_ok_and(|url| {
        url.scheme() == "https"
            && url.port_or_known_default() == Some(443)
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && match provider {
                Provider::Mr => url.host_str() == Some("cdn.modrinth.com") && url.path().starts_with("/data/"),
                Provider::Cf => matches!(url.host_str(), Some("media.forgecdn.net" | "mediafilez.forgecdn.net"))
                    && url.path().starts_with("/avatars/"),
            }
    })
}

pub(super) fn image_magic(mime: &str, bytes: &[u8]) -> bool {
    match mime {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[255, 216, 255]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        _ => false,
    }
}

fn image_response(mime: String, bytes: Vec<u8>) -> Response {
    ([
        ("content-type", mime),
        ("cache-control", "private, max-age=300".into()),
        ("x-content-type-options", "nosniff".into()),
    ], bytes).into_response()
}
