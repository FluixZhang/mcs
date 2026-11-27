use super::*;

impl EnrichmentService {
    // -- cache key helpers ---------------------------------------------------

    pub(super) fn key_for(hashes: &FileHashes) -> Option<String> {
        hashes.cache_key()
    }

    // -- public enrichment API ----------------------------------------------

    pub async fn enrich_one(
        &self,
        input: EnrichInput,
        options: EnrichOptions,
    ) -> Result<Enrichment, EnrichmentError> {
        let mut results = self.enrich_batch(std::slice::from_ref(&input), options).await?;
        results
            .pop()
            .ok_or_else(|| EnrichmentError::Cache("empty batch result".into()))
    }

    /// Enrich one file and additionally return the resolved provider icon's
    /// bytes. The scanner core uses this so *it* owns the asset store and the
    /// `/api/mod-assets/:key` route; this module only guarantees the bytes are
    /// a validated PNG/JPEG/WebP/GIF image.
    pub async fn enrich_one_with_icon(
        &self,
        input: EnrichInput,
        options: EnrichOptions,
    ) -> Result<(Enrichment, Option<ResolvedIcon>), EnrichmentError> {
        let enrichment = self.enrich_one(input, options).await?;
        let icon = self.resolve_icon_bytes(&enrichment).await?;
        Ok((enrichment, icon))
    }

    /// Download image bytes with the same CDN/DNS/redirect/size policy as mod
    /// icons, without exposing the source URL or writing a shared asset cache.
    pub async fn download_icon_bytes(&self, url: &str) -> Result<AssetBytes, EnrichmentError> {
        let policy = AssetPolicy { allowed_hosts: self.config.allowed_asset_hosts.clone(), max_redirects: self.config.max_redirects, max_bytes: self.config.asset_max_bytes };
        let response = self.fetch_bounded(url, &[("user-agent".into(), self.config.user_agent.clone())], &policy).await?;
        if !(200..300).contains(&response.status) { return Err(EnrichmentError::Asset("icon unavailable".into())) }
        let mime = sniff_image_mime(&response.body).ok_or(EnrichmentError::UnsupportedImage)?;
        Ok(AssetBytes { key: lower_hex(&sha2::Sha256::digest(&response.body)), bytes: response.body, mime: mime.into() })
    }

    pub(super) async fn resolve_icon_bytes(
        &self,
        enrichment: &Enrichment,
    ) -> Result<Option<ResolvedIcon>, EnrichmentError> {
        let resolution = resolve_icon(enrichment, None);
        let asset_key = match resolution.asset_key {
            Some(key) => key,
            None => return Ok(None),
        };
        let Some(asset) = self.read_asset(&asset_key).await? else {
            return Ok(None);
        };
        let source_url = match resolution.source {
            IconSource::Provider(provider) => enrichment
                .match_for(provider)
                .and_then(|matched| matched.icon.as_ref())
                .and_then(|icon| icon.source_url.clone()),
            _ => None,
        };
        Ok(Some(ResolvedIcon {
            asset_key,
            bytes: asset.bytes,
            mime: asset.mime,
            source_url,
        }))
    }

    /// Enrich a batch of files. The returned vector is index-aligned with
    /// `inputs`. Network failures are captured per input; the only `Err` values
    /// are storage failures.
    pub async fn enrich_batch(
        &self,
        inputs: &[EnrichInput],
        options: EnrichOptions,
    ) -> Result<Vec<Enrichment>, EnrichmentError> {
        // Sorted acquisition also makes overlapping multi-file batches safe.
        let mut keys: Vec<_> = inputs.iter().filter_map(|i| Self::key_for(&i.hashes)).collect();
        keys.sort();
        keys.dedup();
        let locks: Vec<_> = {
            let mut registry = self.enrichment_locks.lock().await;
            registry.retain(|_, lock| lock.strong_count() > 0);
            keys.into_iter().map(|key| {
                let lock = registry.get(&key).and_then(std::sync::Weak::upgrade)
                    .unwrap_or_else(|| Arc::new(Mutex::new(())));
                registry.insert(key, Arc::downgrade(&lock));
                lock
            }).collect()
        };
        let mut _guards = Vec::with_capacity(locks.len());
        for lock in &locks { _guards.push(lock.lock().await); }
        let now = now_ms();
        let mut cache_changed = false;
        let mut results: Vec<Enrichment> = vec![Enrichment::default(); inputs.len()];
        let mut pending: Vec<usize> = Vec::new();

        for (idx, input) in inputs.iter().enumerate() {
            let Some(key) = Self::key_for(&input.hashes) else {
                results[idx] = Enrichment {
                    key: String::new(),
                    file: input.hashes.clone(),
                    status: EnrichStatus::Skipped,
                    checked_ms: now,
                    ..Default::default()
                };
                continue;
            };
            if (!self.config.provider_enabled(Provider::Modrinth)
                || ![input.hashes.sha512.as_deref(), input.hashes.sha1.as_deref()].into_iter().flatten().any(|h| !h.is_empty()))
                && (!self.config.provider_enabled(Provider::CurseForge) || input.hashes.murmur2.is_none()) {
                results[idx] = Enrichment {
                    key,
                    file: input.hashes.clone(),
                    status: EnrichStatus::Skipped,
                    checked_ms: now,
                    ..Default::default()
                };
                continue;
            }
            let entry = self.cache.get(&key).await;
            match self.decide(entry.as_ref(), options.force, now) {
                Decision::Serve => {
                    let mut entry = entry.expect("served entry exists");
                    // Preference follows instance provenance even on a cache hit.
                    if input.platform_hint.is_some() {
                        entry.preferred = choose_preferred(input.platform_hint.as_ref(), entry.modrinth.as_ref(), entry.curseforge.as_ref());
                    }
                    let mut enrichment = self.build_for_policy(key.clone(), input.hashes.clone(), &entry, true);
                    // Icon TTL and missing/corrupt local files are independent of
                    // metadata TTL; no provider metadata refresh is necessary.
                    self.ensure_icons(&mut enrichment, false, Some(&entry)).await;
                    self.update_visible_icons(&mut entry, &enrichment);
                    self.cache.put_if_newer(key, entry).await;
                    cache_changed = true;
                    results[idx] = enrichment;
                }
                Decision::Fetch => pending.push(idx),
            }
        }

        if pending.is_empty() {
            if cache_changed { self.cache.save().await?; }
            return Ok(results);
        }

        // Group pending hashes for batch lookups.
        let mut sha512_group: Vec<(usize, String)> = Vec::new();
        let mut sha1_group: Vec<(usize, String)> = Vec::new();
        let mut murmur_group: Vec<(usize, u32)> = Vec::new();
        for &idx in &pending {
            let hashes = &inputs[idx].hashes;
            match hashes.sha512.as_deref().filter(|v| !v.is_empty()) {
                Some(value) => sha512_group.push((idx, value.to_ascii_lowercase())),
                None => {
                    if let Some(value) = hashes.sha1.as_deref().filter(|v| !v.is_empty()) {
                        sha1_group.push((idx, value.to_ascii_lowercase()));
                    }
                }
            }
            if let Some(fp) = hashes.murmur2 {
                murmur_group.push((idx, fp));
            }
        }

        // Both exact-file providers are independent. Never wait for one before
        // starting the other, and never follow dependency URLs from either result.
        let (modrinth, curseforge) = tokio::join!(
            self.modrinth_lookup(&sha512_group, &sha1_group, &inputs),
            self.curseforge_lookup(&murmur_group, &inputs),
        );
        let mut icon_jobs = Vec::with_capacity(pending.len());
        for &idx in &pending {
            let input = &inputs[idx];
            let key = Self::key_for(&input.hashes).expect("pending inputs have a key");
            let previous = self.cache.get(&key).await;
            let mr = modrinth.get(&idx).cloned().unwrap_or_default();
            let cf = curseforge.get(&idx).cloned().unwrap_or_default();

            let any_match = mr.matched.is_some() || cf.matched.is_some();
            let any_failed = mr.failed || cf.failed;
            let any_not_found = mr.not_found || cf.not_found;

            let mut entry = previous.clone().unwrap_or_default();
            entry.file = input.hashes.clone();
            entry.last_attempt_ms = now;
            entry.policy_stamp = Some(self.config.policy_stamp());

            let status;
            if any_match {
                // One provider's success must not erase the other's durable
                // association during an outage or when it was not queried.
                if mr.matched.is_some() || mr.not_found { entry.modrinth = mr.matched.clone(); }
                if cf.matched.is_some() || cf.not_found { entry.curseforge = cf.matched.clone(); }
                entry.preferred = choose_preferred(
                    input.platform_hint.as_ref(),
                    entry.modrinth.as_ref(),
                    entry.curseforge.as_ref(),
                );
                entry.data_checked_ms = now;
                entry.data_expires_ms = now.saturating_add(self.config.cache_ttl_ms());
                entry.notfound_until_ms = 0;
                entry.error_until_ms = if any_failed { now.saturating_add(self.config.error_backoff_ms()) } else { 0 };
                entry.last_error = [mr.error.clone().map(|e| format!("Modrinth: {e}")), cf.error.clone().map(|e| format!("CurseForge: {e}"))]
                    .into_iter().flatten().reduce(|a, b| format!("{a}; {b}"));
                status = EnrichStatus::Resolved;
            } else if any_not_found && !any_failed {
                // Authoritative "no match": reset to a short negative cache.
                if mr.not_found { entry.modrinth = None; }
                if cf.not_found { entry.curseforge = None; }
                entry.preferred = choose_preferred(input.platform_hint.as_ref(), entry.modrinth.as_ref(), entry.curseforge.as_ref());
                entry.data_checked_ms = now;
                entry.data_expires_ms = 0;
                entry.notfound_until_ms = now.saturating_add(self.config.notfound_ttl_ms());
                entry.error_until_ms = 0;
                entry.last_error = None;
                status = EnrichStatus::NotFound;
            } else {
                // Timeout/error is NOT "not found": never overwrite good data.
                entry.error_until_ms = now.saturating_add(self.config.error_backoff_ms());
                let error = mr.error.or(cf.error).unwrap_or_else(|| "upstream error".to_string());
                entry.last_error = Some(error.clone());
                status = EnrichStatus::Error;
            }
            entry.last_status = status;

            let enrichment = self.build_for_policy(key.clone(), input.hashes.clone(), &entry, false);
            icon_jobs.push((idx, key, entry, enrichment, previous));
        }

        let force = options.force;
        let mut resolved_icons = futures_util::stream::iter(icon_jobs.into_iter().map(
            |(idx, key, mut entry, mut enrichment, previous)| async move {
                self.ensure_icons(&mut enrichment, force, previous.as_ref()).await;
                self.update_visible_icons(&mut entry, &enrichment);
                entry.preferred = enrichment.preferred;
                (idx, key, entry, enrichment)
            },
        ))
        .buffer_unordered(self.config.concurrency.clamp(1, settings::MAX_FILE_CONCURRENCY));

        while let Some((idx, key, entry, enrichment)) = resolved_icons.next().await {
            self.cache.put_if_newer(key, entry).await;
            self.cache.save().await?;
            results[idx] = enrichment;
        }

        Ok(results)
    }

    // -- cache decision ------------------------------------------------------

    // Keep historical associations in the cache, but never expose a disabled
    // provider as part of this attempt or refresh its icon over HTTP.
    pub(super) fn build_for_policy(&self, key: String, file: FileHashes, entry: &CacheEntry, from_cache: bool) -> Enrichment {
        let mut visible = entry.clone();
        if !self.config.provider_enabled(Provider::Modrinth) { visible.modrinth = None; }
        if !self.config.provider_enabled(Provider::CurseForge) { visible.curseforge = None; }
        if visible.preferred.is_some_and(|p| !self.config.provider_enabled(p)) {
            visible.preferred = choose_preferred(None, visible.modrinth.as_ref(), visible.curseforge.as_ref());
        }
        build_enrichment(key, file, &visible, from_cache)
    }

    pub(super) fn update_visible_icons(&self, entry: &mut CacheEntry, enrichment: &Enrichment) {
        if self.config.provider_enabled(Provider::Modrinth) { entry.modrinth = enrichment.modrinth.clone(); }
        if self.config.provider_enabled(Provider::CurseForge) { entry.curseforge = enrichment.curseforge.clone(); }
    }
    pub(super) fn decide(&self, entry: Option<&CacheEntry>, force: bool, now: u64) -> Decision {
        if force {
            return Decision::Fetch;
        }
        let Some(entry) = entry else {
            return Decision::Fetch;
        };
        if entry.policy_stamp != Some(self.config.policy_stamp()) {
            return Decision::Fetch;
        }
        if entry.last_error.is_some() {
            return if now < entry.error_until_ms { Decision::Serve } else { Decision::Fetch };
        }
        let incomplete_graph = [entry.modrinth.as_ref().filter(|_| self.config.modrinth_enabled), entry.curseforge.as_ref().filter(|_| self.config.curseforge_enabled)].into_iter().flatten().any(|m| m.dependency_graph.as_ref().is_some_and(|g| !g.complete));
        if incomplete_graph && now.saturating_sub(entry.last_attempt_ms) >= self.config.error_backoff_ms().max(120_000) && now >= entry.error_until_ms { return Decision::Fetch }
        let has_data = (self.config.modrinth_enabled && entry.modrinth.is_some())
            || (self.config.curseforge_enabled && entry.curseforge.is_some());
        if has_data && now < entry.data_expires_ms {
            return Decision::Serve;
        }
        if !has_data && entry.last_status == EnrichStatus::NotFound && now < entry.notfound_until_ms {
            return Decision::Serve;
        }
        if !has_data && now < entry.error_until_ms {
            return Decision::Serve;
        }
        if has_data && now < entry.error_until_ms {
            // Serve the good data while backing off; a re-check is allowed only
            // after the backoff window.
            return Decision::Serve;
        }
        Decision::Fetch
    }
}
