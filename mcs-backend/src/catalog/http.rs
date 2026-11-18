//! Fixed-origin, bounded JSON transport. No upstream bodies or credentials in errors.
use super::*;

impl Catalog {
    pub(super) fn evict(&self, provider: Provider, path: &str, args: &[(String, String)]) {
        let origin = provider.origin();
        #[cfg(test)]
        let origin = self.test_origin.as_deref().unwrap_or(origin);
        if let Ok(mut url) = reqwest::Url::parse(&format!("{origin}{path}")) {
            url.query_pairs_mut().extend_pairs(args);
            self.memory.lock().unwrap().cache.remove(url.as_str());
        }
    }

    pub(super) fn check_cooldown(&self, provider: Provider) -> Result<()> {
        let memory = self.memory.lock().unwrap();
        if let Some(end) = memory.cooldown.get(&provider) {
            let now = Instant::now();
            if *end > now {
                return Err(Error {
                    status: StatusCode::TOO_MANY_REQUESTS,
                    message: "catalog_rate_limited",
                    retry: Some(end.duration_since(now).as_secs().max(1)),
                });
            }
        }
        Ok(())
    }

    pub(super) fn rate_limited(&self, provider: Provider, headers: &reqwest::header::HeaderMap) -> Error {
        let seconds = retry_after(headers.get("retry-after").and_then(|value| value.to_str().ok()));
        self.memory.lock().unwrap().cooldown.insert(provider, Instant::now() + Duration::from_secs(seconds));
        Error { status: StatusCode::TOO_MANY_REQUESTS, message: "catalog_rate_limited", retry: Some(seconds) }
    }

    pub(super) async fn get(
        &self,
        provider: Provider,
        path: &str,
        args: &[(String, String)],
        dictionary: bool,
    ) -> Result<Value> {
        let key = if provider == Provider::Cf {
            Some(self.key().await.ok_or_else(Error::unavailable)?)
        } else {
            None
        };
        // Paths are internal literals plus validated stable IDs, never user URLs.
        let origin = provider.origin();
        #[cfg(test)]
        let origin = self.test_origin.as_deref().unwrap_or(origin);
        let mut url = reqwest::Url::parse(&format!("{origin}{path}"))
            .map_err(|_| Error::upstream())?;
        url.query_pairs_mut().extend_pairs(args);
        let cache_key = url.to_string();
        {
            let memory = self.memory.lock().unwrap();
            if let Some(cached) = memory.cache.get(&cache_key) {
                if cached.expires > Instant::now() {
                    // Cache accounting uses the exact stored bytes, not an estimate
                    // of serde_json::Value's substantially larger heap footprint.
                    if let Some(budget) = &self.acquisition_budget { budget.charge(0, cached.bytes.len())?; }
                    return serde_json::from_slice(&cached.bytes).map_err(|_| Error::upstream());
                }
            }
        }
        self.check_cooldown(provider)?;
        let _permit = self.permit().await?;
        // Another in-flight request might have established a cooldown while queued.
        self.check_cooldown(provider)?;
        let timeout = Duration::from_secs(self.setting("catalog_request_timeout_secs").await);
        let retries = self.setting("catalog_retry_count").await;
        let user_agent = self.ua().await;
        let (value, bytes) = tokio::time::timeout(timeout, async {
            for attempt in 0..=retries {
                if let Some(budget) = &self.acquisition_budget { budget.charge(1, 0)?; }
                let mut request = self.client.get(url.clone()).header("User-Agent", &user_agent);
                if let Some(key) = &key {
                    request = request.header("x-api-key", key);
                }
                let sent = request.send().await;
                if sent.is_err() && attempt < retries {
                    tokio::time::sleep(Duration::from_millis(200 * (attempt + 1))).await;
                    continue;
                }
                let mut response = sent.map_err(|_| Error::upstream())?;
                if response.status() == StatusCode::TOO_MANY_REQUESTS {
                    return Err(self.rate_limited(provider, response.headers()));
                }
                if response.status().is_server_error() && attempt < retries {
                    tokio::time::sleep(Duration::from_millis(200 * (attempt + 1))).await;
                    continue;
                }
                if response.status() == StatusCode::NOT_FOUND {
                    return Err(Error::missing());
                }
                if !response.status().is_success() {
                    return Err(Error::upstream());
                }
                let mut body = Vec::new();
                while let Some(chunk) = response.chunk().await.map_err(|_| Error::upstream())? {
                    if let Some(budget) = &self.acquisition_budget { budget.charge(0, chunk.len())?; }
                    if body.len() + chunk.len() > METADATA_MAX_BYTES {
                        return Err(Error {
                            status: StatusCode::BAD_GATEWAY,
                            message: "catalog_metadata_budget_exceeded",
                            retry: None,
                        });
                    }
                    body.extend_from_slice(&chunk);
                }
                let value: Value = serde_json::from_slice(&body).map_err(|_| Error::upstream())?;
                super::validation::response(provider, path, &value)?;
                return Ok((value, body));
            }
            Err(Error::upstream())
        }).await.map_err(|_| Error::upstream())??;

        let ttl = self.setting(if dictionary {
            "catalog_dictionary_cache_ttl_secs"
        } else {
            "catalog_search_cache_ttl_secs"
        }).await;
        if ttl > 0 {
            let mut memory = self.memory.lock().unwrap();
            memory.cache.retain(|_, entry| entry.expires > Instant::now());
            if memory.cache.len() >= JSON_CACHE_MAX_ENTRIES
                || memory.cache.values().map(|entry| entry.bytes.len()).sum::<usize>() + bytes.len() > JSON_CACHE_MAX_BYTES
            {
                memory.cache.clear();
            }
            memory.cache.insert(cache_key, CacheEntry {
                expires: Instant::now() + Duration::from_secs(ttl),
                bytes: Arc::from(bytes),
            });
        }
        Ok(value)
    }
}

pub(super) fn retry_after(value: Option<&str>) -> u64 {
    value.and_then(|value| value.parse::<u64>().ok().or_else(|| {
        httpdate::parse_http_date(value).ok()
            .and_then(|date| date.duration_since(std::time::SystemTime::now()).ok())
            .map(|duration| duration.as_secs())
    })).unwrap_or(60).clamp(1, 86400)
}
