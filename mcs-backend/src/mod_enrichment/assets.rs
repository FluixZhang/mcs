use super::*;

impl EnrichmentService {
    /// Ensure the preferred (then fallback) provider icon is stored locally.
    ///
    /// `previous` is the prior cache entry: on a metadata refresh the freshly
    /// built match carries no icon state, so the previous icon (with its ETag /
    /// Last-Modified) is carried over when the icon URL is unchanged. That keeps
    /// expiry revalidation *conditional* instead of re-downloading blindly.
    pub(super) async fn ensure_icons(
        &self,
        enrichment: &mut Enrichment,
        force: bool,
        previous: Option<&CacheEntry>,
    ) {
        let now = now_ms();
        let order: Vec<Provider> = match enrichment.preferred {
            Some(p) => vec![p, if p == Provider::Modrinth { Provider::CurseForge } else { Provider::Modrinth }],
            None => vec![Provider::Modrinth, Provider::CurseForge],
        };

        // Try to (re)fetch an icon for each candidate; stop at the first that
        // yields a stored asset.
        for provider in order {
            if !self.config.provider_enabled(provider) { continue; }
            let Some(icon_url) = enrichment
                .match_for(provider)
                .and_then(|m| m.icon_url.clone())
            else {
                continue;
            };
            let mut existing = enrichment
                .match_for(provider)
                .and_then(|m| m.icon.clone())
                .or_else(|| previous_icon(previous, provider, &icon_url));

            // Conditional requests require actual valid bytes, not just JSON.
            if let Some(icon) = existing.as_ref() {
                let valid = match icon.asset_key.as_deref() {
                    Some(key) => matches!(self.read_asset(key).await, Ok(Some(_))),
                    None => false,
                };
                if !valid { existing = None; }
            }
            if !force {
                if let Some(icon) = existing.as_ref() {
                    if icon.is_fresh(now) {
                        // Still fresh: keep the reference instead of dropping it.
                        set_match_icon(enrichment, provider, icon.clone());
                        break;
                    }
                }
            }
            match self
                .fetch_icon(&icon_url, existing.as_ref(), force, now)
                .await
            {
                Ok(icon) => {
                    set_match_icon(enrichment, provider, icon);
                    break;
                }
                Err(error) => {
                    tracing::debug!(%error, provider = provider.as_str(), "icon fetch failed");
                    // Force bypasses freshness, not failure retention.
                    if let Some(icon) = existing.as_ref() {
                        set_match_icon(enrichment, provider, icon.clone());
                        continue;
                    }
                    let mut icon = enrichment
                        .match_for(provider)
                        .and_then(|m| m.icon.clone())
                        .unwrap_or_default();
                    icon.status = IconStatus::Failed;
                    if icon.source_url.is_none() {
                        icon.source_url = Some(icon_url);
                    }
                    set_match_icon(enrichment, provider, icon);
                    // Fall through to the other provider / placeholder.
                }
            }
        }
    }

    /// Download (or revalidate) one icon and store it content-addressed.
    pub(super) async fn fetch_icon(
        &self,
        icon_url: &str,
        existing: Option<&IconState>,
        force: bool,
        now: u64,
    ) -> Result<IconState, EnrichmentError> {
        let policy = AssetPolicy {
            allowed_hosts: self.config.allowed_asset_hosts.clone(),
            max_redirects: self.config.max_redirects,
            max_bytes: self.config.asset_max_bytes,
        };
        let mut headers: Vec<(String, String)> =
            vec![("user-agent".to_string(), self.config.user_agent.clone())];
        if !force {
            if let Some(existing) = existing {
                if existing.asset_key.is_some() {
                    if let Some(etag) = existing.etag.as_ref() {
                        headers.push(("if-none-match".to_string(), etag.clone()));
                    }
                    if let Some(last_modified) = existing.last_modified.as_ref() {
                        headers.push(("if-modified-since".to_string(), last_modified.clone()));
                    }
                }
            }
        }

        let response = self.fetch_bounded(icon_url, &headers, &policy).await?;
        if response.status == 304 {
            let mut icon = existing.cloned().ok_or_else(|| EnrichmentError::Asset("304 without a valid local icon".into()))?;
            icon.status = IconStatus::Revalidated;
            icon.checked_ms = now;
            icon.ttl_ms = self.config.asset_ttl_ms();
            if icon.source_url.is_none() {
                icon.source_url = Some(icon_url.to_string());
            }
            return Ok(icon);
        }
        if !(200..300).contains(&response.status) {
            return Err(EnrichmentError::Asset(format!("icon HTTP {}", response.status)));
        }
        let mime = sniff_image_mime(&response.body).ok_or(EnrichmentError::UnsupportedImage)?;
        let extension = extension_for_mime(mime).ok_or(EnrichmentError::UnsupportedImage)?;
        let key = {
            let digest = sha2::Sha256::digest(&response.body);
            lower_hex(&digest)
        };
        self.store_asset(&key, extension, &response.body).await?;
        let mut icon = IconState::stored(
            key,
            mime,
            response.body.len() as u64,
            icon_url,
            now,
            self.config.asset_ttl_ms(),
        );
        icon.etag = response.header("etag").map(str::to_string);
        icon.last_modified = response.header("last-modified").map(str::to_string);
        Ok(icon)
    }

    /// Store caller-supplied embedded jar icon bytes (the "local jar" fallback).
    pub async fn store_embedded_icon(&self, bytes: &[u8]) -> Result<IconState, EnrichmentError> {
        if bytes.len() as u64 > self.config.asset_max_bytes {
            return Err(EnrichmentError::Asset("embedded icon exceeds size cap".into()));
        }
        let mime = sniff_image_mime(bytes).ok_or(EnrichmentError::UnsupportedImage)?;
        let extension = extension_for_mime(mime).ok_or(EnrichmentError::UnsupportedImage)?;
        let key = lower_hex(&sha2::Sha256::digest(bytes));
        self.store_asset(&key, extension, bytes).await?;
        Ok(IconState {
            asset_key: Some(key),
            mime: Some(mime.to_string()),
            bytes: Some(bytes.len() as u64),
            source_url: None,
            etag: None,
            last_modified: None,
            checked_ms: now_ms(),
            ttl_ms: self.config.asset_ttl_ms(),
            status: IconStatus::Downloaded,
        })
    }

    /// Fetch a URL with hop-by-hop redirect validation and a DNS SSRF guard.
    pub(super) async fn fetch_bounded(
        &self,
        url: &str,
        headers: &[(String, String)],
        policy: &AssetPolicy,
    ) -> Result<HttpResponse, EnrichmentError> {
        let mut current = validate_asset_url(url, policy)?;
        for hop in 0..=policy.max_redirects {
            // Reject hosts that resolve to internal addresses (DNS rebinding).
            let addresses = self
                .dns
                .resolve(&current.host)
                .await
                .map_err(|error| EnrichmentError::Asset(format!("dns resolution failed: {error}")))?;
            if addresses.iter().any(|ip| is_disallowed_ip(*ip)) {
                return Err(EnrichmentError::Asset(format!(
                    "host '{}' resolves to a disallowed address",
                    current.host
                )));
            }

            let permit = self.request_slots.acquire().await.expect("request semaphore is open");
            let response = tokio::time::timeout(self.config.request_timeout,
                self.transport.get(current.as_str(), headers, policy.max_bytes))
                .await.unwrap_or(Err(TransportError::Timeout))
                .map_err(|error| EnrichmentError::Transport(error.to_string()))?;
            drop(permit);

            // Only real redirects are followed; `304 Not Modified` must reach
            // the caller so conditional revalidation works.
            if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
                if hop == policy.max_redirects {
                    return Err(EnrichmentError::Asset("too many redirects".into()));
                }
                let location = response
                    .header("location")
                    .ok_or_else(|| EnrichmentError::Asset("redirect without Location".into()))?;
                let next = current
                    .url
                    .join(location)
                    .map_err(|_| EnrichmentError::Asset("invalid redirect target".into()))?;
                current = validate_asset_url(next.as_str(), policy)?;
                continue;
            }
            return Ok(response);
        }
        Err(EnrichmentError::Asset("too many redirects".into()))
    }

    // -- Asset storage -------------------------------------------------------

    /// Write icon bytes to the content-addressed store (atomic, idempotent).
    pub(super) async fn store_asset(&self, key: &str, extension: &str, bytes: &[u8]) -> Result<(), EnrichmentError> {
        if !is_valid_asset_key(key) {
            return Err(EnrichmentError::InvalidAssetKey);
        }
        let path = self.asset_path_for(key, extension);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            set_dir_permissions(parent);
        }
        // Repair poisoned existing paths instead of assuming existence is valid.
        if std::fs::read(&path).ok().as_deref() == Some(bytes) { return Ok(()); }
        atomic_write(&path, bytes)?;
        Ok(())
    }

    pub(super) fn asset_path_for(&self, key: &str, extension: &str) -> PathBuf {
        self.config
            .assets_dir
            .join(&key[0..2])
            .join(format!("{key}.{extension}"))
    }

    /// Resolve an asset key to an existing on-disk path, trying each supported
    /// extension. Returns `None` for invalid keys or missing files.
    pub fn asset_path(&self, key: &str) -> Option<PathBuf> {
        if !is_valid_asset_key(key) {
            return None;
        }
        let bucket = self.config.assets_dir.join(&key[0..2]);
        for (extension, _) in ASSET_EXTS {
            let candidate = bucket.join(format!("{key}.{extension}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    /// Read an asset by key for the `/api/mod-assets/:key` route. The key must
    /// be exactly 64 lowercase hex characters; any other value is rejected so a
    /// path can never traverse outside the asset directory.
    pub async fn read_asset(&self, key: &str) -> Result<Option<AssetBytes>, EnrichmentError> {
        if !is_valid_asset_key(key) {
            return Err(EnrichmentError::InvalidAssetKey);
        }
        let Some(path) = self.asset_path(key) else {
            return Ok(None);
        };
        let metadata = std::fs::symlink_metadata(&path)?;
        if !metadata.file_type().is_file() || metadata.len() > self.config.asset_max_bytes {
            return Ok(None);
        }
        use std::io::Read as _;
        let mut bytes = Vec::new();
        std::fs::File::open(&path)?.take(self.config.asset_max_bytes.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > self.config.asset_max_bytes || lower_hex(&sha2::Sha256::digest(&bytes)) != key {
            return Ok(None);
        }
        let mime = sniff_image_mime(&bytes)
            .ok_or(EnrichmentError::UnsupportedImage)?
            .to_string();
        Ok(Some(AssetBytes { key: key.to_string(), bytes, mime }))
    }

    // -- platform associations + full description ----------------------------

    /// Read the persisted associations for a content hash **without any network
    /// access**. Returns `None` when the hash was never enriched. This is the
    /// read-only accessor the scanner core uses to answer `?provider=...`
    /// requests from durable state.
    pub async fn cached_links(&self, hashes: &FileHashes) -> Option<CachedLinks> {
        let key = Self::key_for(hashes)?;
        let entry = self.cache.get(&key).await?;
        Some(CachedLinks {
            preferred: entry.preferred.or_else(|| {
                choose_preferred(None, entry.modrinth.as_ref(), entry.curseforge.as_ref())
            }),
            modrinth: entry.modrinth.as_ref().map(provider_link),
            curseforge: entry.curseforge.as_ref().map(provider_link),
        })
    }

    /// Fetch the full description for `provider`, but only when this exact
    /// content hash already has a **verified** association with that provider in
    /// the cache. No URL is accepted; the request always targets the configured
    /// official API base with the verified project id.
    pub async fn describe(
        &self,
        hashes: &FileHashes,
        provider: Provider,
    ) -> Result<ModDescription, EnrichmentError> {
        let key = Self::key_for(hashes).ok_or(EnrichmentError::NoVerifiedAssociation {
            provider: provider.as_str(),
        })?;
        let entry = self
            .cache
            .get(&key)
            .await
            .ok_or(EnrichmentError::NoVerifiedAssociation { provider: provider.as_str() })?;
        let matched = match provider {
            Provider::Modrinth => entry.modrinth.as_ref(),
            Provider::CurseForge => entry.curseforge.as_ref(),
        }
        .ok_or(EnrichmentError::NoVerifiedAssociation { provider: provider.as_str() })?;
        let cached_title = matched.title.clone();
        let project_id = matched.project_id.clone();
        let mut description = self.fetch_description(provider, &project_id).await?;
        if description.title.is_none() {
            description.title = cached_title;
        }
        Ok(description)
    }

    /// Fetch a description from an association the caller already verified by an
    /// exact-hash match (e.g. the scanner core's own durable row). The id is
    /// still shape-checked, so it can never escape the fixed official path.
    pub async fn describe_verified(
        &self,
        provider: Provider,
        project_id: &str,
    ) -> Result<ModDescription, EnrichmentError> {
        if !is_safe_provider_id(provider, project_id) {
            return Err(EnrichmentError::InvalidProviderId { provider: provider.as_str() });
        }
        self.fetch_description(provider, project_id).await
    }

    /// Fetch a full introduction live for a provider/project association already
    /// verified by the caller. HTTP handlers must select the id from durable
    /// hash associations, never accept an arbitrary URL/id from the request.
    /// Not used by enrichment/scans. Rich text is untrusted: the UI must sanitize
    /// HTML (including Markdown-rendered HTML) before rendering.
    pub async fn fetch_description(
        &self,
        provider: Provider,
        project_id: &str,
    ) -> Result<ModDescription, EnrichmentError> {
        if !self.config.provider_enabled(provider) {
            return Err(EnrichmentError::ProviderDisabled { provider: provider.as_str() });
        }
        if !is_safe_provider_id(provider, project_id) {
            return Err(EnrichmentError::InvalidProviderId { provider: provider.as_str() });
        }
        let fetched_at = now_ms();
        match provider {
            Provider::Modrinth => {
                // `GET /v2/project/{id}` returns `body` (Markdown) and `title`.
                let url = format!(
                    "{}/project/{}",
                    self.config.modrinth_base_url.trim_end_matches('/'),
                    project_id
                );
                let response = self
                    .api_get(&url, &[], self.config.description_max_bytes)
                    .await?;
                if !(200..300).contains(&response.status) {
                    return Err(EnrichmentError::Transport(format!(
                        "modrinth project HTTP {}",
                        response.status
                    )));
                }
                let value: Value = serde_json::from_slice(&response.body)?;
                Ok(ModDescription {
                    provider,
                    project_id: project_id.to_string(),
                    format: DescriptionFormat::Markdown,
                    body: json_str(&value, "body"),
                    title: json_opt_str(&value, "title"),
                    fetched_at,
                })
            }
            Provider::CurseForge => {
                // `GET /v1/mods/{modId}/description` returns `{ "data": "<html>" }`.
                let mod_id = project_id.parse::<u64>().map_err(|_| {
                    EnrichmentError::InvalidProviderId { provider: provider.as_str() }
                })?;
                let auth = self.curseforge_headers()
                    .ok_or(EnrichmentError::MissingApiKey)?;
                let url = format!(
                    "{}/mods/{}/description",
                    self.config.curseforge_base_url.trim_end_matches('/'),
                    mod_id
                );
                let response = self
                    .api_get(&url, &auth, self.config.description_max_bytes)
                    .await?;
                if !(200..300).contains(&response.status) {
                    return Err(EnrichmentError::Transport(format!(
                        "curseforge description HTTP {}",
                        response.status
                    )));
                }
                let value: Value = serde_json::from_slice(&response.body)?;
                Ok(ModDescription {
                    provider,
                    project_id: project_id.to_string(),
                    format: DescriptionFormat::Html,
                    body: json_str(&value, "data"),
                    title: None,
                    fetched_at,
                })
            }
        }
    }
}
