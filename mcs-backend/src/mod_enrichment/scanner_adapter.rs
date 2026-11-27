use super::*;


// ---------------------------------------------------------------------------
// Scanner-core integration
// ---------------------------------------------------------------------------

/// Map this module's richer result onto the scanner core's single-provider row.
/// Both matches stay available inside [`Enrichment`]; the core row carries the
/// preferred one (recorded platform hint, else Modrinth, else CurseForge).
pub(super) fn to_scanner_enrichment(enrichment: &Enrichment) -> crate::mod_scanner::Enrichment {
    let matched = enrichment
        .preferred
        .and_then(|provider| enrichment.match_for(provider))
        .or(enrichment.modrinth.as_ref())
        .or(enrichment.curseforge.as_ref());
    let mut platforms = Vec::new();
    for m in [enrichment.modrinth.as_ref(), enrichment.curseforge.as_ref()]
        .into_iter()
        .flatten()
    {
        platforms.push(crate::mod_scanner::PlatformAssociation {
            provider: m.provider.as_str().to_string(),
            project_id: m.project_id.clone(),
            file_id: m.file_id.clone(),
            version_id: m.version_id.clone(),
            url: m.project_url.clone(),
        });
    }
    let preferred_provider = enrichment
        .preferred
        .map(|p| p.as_str().to_string())
        .or_else(|| matched.map(|m| m.provider.as_str().to_string()));
    crate::mod_scanner::Enrichment {
        catalog_projects: Vec::new(),
        catalog_retry: false,
        provider_policy: None, // The scanner stamps the adapter's effective policy.
        platforms,
        file_metadata: [enrichment.modrinth.clone(), enrichment.curseforge.clone()].into_iter().flatten().collect(),
        preferred_provider,
        provider: matched.map(|m| m.provider.as_str().to_string()),
        provider_mod_id: matched.map(|m| m.project_id.clone()),
        provider_file_id: matched.and_then(|m| m.file_id.clone()),
        provider_url: matched.and_then(|m| m.project_url.clone()),
        title: matched.and_then(|m| m.title.clone()),
        author: matched.and_then(|m| m.author.clone()),
        summary: matched.and_then(|m| m.summary.clone()),
        downloads: matched.and_then(|m| m.downloads),
        categories: matched.map(|m| m.categories.clone()).unwrap_or_default(),
        updated_ms: matched.and_then(|m| m.updated_ms),
        checked_ms: Some(enrichment.checked_ms),
        // The core fills this after it persists the returned icon bytes.
        icon_asset_key: None,
        fetch_error: enrichment.fetch_error.clone(),
    }
}

#[async_trait]
impl crate::mod_scanner::ModEnrichment for EnrichmentService {
    fn file_concurrency(&self) -> usize { self.config.concurrency.clamp(2, settings::MAX_FILE_CONCURRENCY) }
    fn provider_policy(&self) -> Option<u8> { Some(self.config.policy_stamp()) }
    async fn enrich_release_labels(&self, cache: ReleaseCache) -> ReleaseCache {
        self.refresh_release_labels(cache).await
    }
    async fn enrich_dependency_names(&self, projects: Vec<ProjectName>) -> Result<Vec<ProjectName>, String> {
        Ok(self.direct_project_names(projects).await)
    }
    async fn enrich_file(
        &self,
        input: crate::mod_scanner::EnrichmentInput,
    ) -> Result<crate::mod_scanner::EnrichmentOutput, String> {
        let hashes = FileHashes {
            sha1: non_empty(input.sha1),
            sha512: non_empty(input.sha512),
            murmur2: (input.murmur2 != 0).then_some(input.murmur2),
        };
        // Preference follows the installer's recorded provenance hint (exact
        // hash only); matching itself remains hash-authoritative and enabled
        // platforms are still queried.
        let request = EnrichInput { hashes, platform_hint: input.platform_hint };
        let (enrichment, icon) = self
            .enrich_one_with_icon(request, EnrichOptions { force: input.force })
            .await
            .map_err(|error| error.to_string())?;
        let icon = icon.map(|icon| crate::mod_scanner::AssetInput {
            bytes: icon.bytes,
            mime: icon.mime,
            source_url: icon.source_url,
        });
        let mut enrichment = to_scanner_enrichment(&enrichment);
        self.attach_catalog_project(&mut enrichment, &input.catalog_evidence).await;
        Ok(crate::mod_scanner::EnrichmentOutput {
            enrichment,
            icon,
        })
    }

    async fn enrich_files(
        &self,
        inputs: Vec<crate::mod_scanner::EnrichmentInput>,
    ) -> Vec<Result<crate::mod_scanner::EnrichmentOutput, String>> {
        if inputs.is_empty() {
            return Vec::new();
        }
        let count = inputs.len();
        let force = inputs.iter().any(|i| i.force);
        let evidence: Vec<_> = inputs.iter().map(|i| i.catalog_evidence.clone()).collect();
        let requests: Vec<EnrichInput> = inputs
            .into_iter()
            .map(|input| EnrichInput {
                hashes: FileHashes {
                    sha1: non_empty(input.sha1),
                    sha512: non_empty(input.sha512),
                    murmur2: (input.murmur2 != 0).then_some(input.murmur2),
                },
                platform_hint: input.platform_hint,
            })
            .collect();
        match self.enrich_batch(&requests, EnrichOptions { force }).await {
            Ok(batch) => {
                let mut out = Vec::with_capacity(batch.len());
                for (enrichment, evidence) in batch.into_iter().zip(evidence) {
                    let icon = self
                        .resolve_icon_bytes(&enrichment)
                        .await
                        .ok()
                        .flatten()
                        .map(|icon| crate::mod_scanner::AssetInput {
                            bytes: icon.bytes,
                            mime: icon.mime,
                            source_url: icon.source_url,
                        });
                    let mut enrichment = to_scanner_enrichment(&enrichment);
                    self.attach_catalog_project(&mut enrichment, &evidence).await;
                    out.push(Ok(crate::mod_scanner::EnrichmentOutput {
                        enrichment,
                        icon,
                    }));
                }
                out
            }
            Err(error) => {
                let msg = error.to_string();
                vec![Err(msg); count]
            }
        }
    }
}

pub(super) fn non_empty(value: String) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(value)
}

/// The previous icon for `provider`, but only when it came from the same icon
/// URL (an ETag is meaningless against a different resource).
pub(super) fn previous_icon(
    previous: Option<&CacheEntry>,
    provider: Provider,
    icon_url: &str,
) -> Option<IconState> {
    previous
        .and_then(|entry| match provider {
            Provider::Modrinth => entry.modrinth.as_ref(),
            Provider::CurseForge => entry.curseforge.as_ref(),
        })
        .and_then(|matched| matched.icon.clone())
        .filter(|icon| icon.source_url.as_deref() == Some(icon_url))
}

pub(super) fn set_match_icon(enrichment: &mut Enrichment, provider: Provider, icon: IconState) {
    if let Some(matched) = match provider {
        Provider::Modrinth => enrichment.modrinth.as_mut(),
        Provider::CurseForge => enrichment.curseforge.as_mut(),
    } {
        matched.icon = Some(icon);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Decision {
    Serve,
    Fetch,
}

/// Exactly 64 lowercase hex characters.
pub(super) fn is_valid_asset_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Strict shape check for a provider project id before it is interpolated into
/// a fixed official API path. Rejects empty strings, path separators, `..`,
/// queries, fragments and whitespace, so an untrusted id can never widen the
/// request URL.
pub(super) fn is_safe_provider_id(provider: Provider, project_id: &str) -> bool {
    if project_id.is_empty() || project_id.len() > 64 {
        return false;
    }
    match provider {
        // Modrinth ids/slugs are base62-ish plus `-`/`_`.
        Provider::Modrinth => project_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        // CurseForge mod ids are plain unsigned integers.
        Provider::CurseForge => project_id.bytes().all(|b| b.is_ascii_digit()),
    }
}

pub(super) fn provider_link(matched: &ProviderMatch) -> ProviderLink {
    ProviderLink {
        provider: matched.provider,
        project_id: matched.project_id.clone(),
        version_id: matched.version_id.clone(),
        file_id: matched.file_id.clone(),
        project_url: matched.project_url.clone(),
        title: matched.title.clone(),
        icon_url: matched.icon_url.clone(),
    }
}

pub(super) fn json_str(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

pub(super) fn json_opt_str(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(super) fn build_enrichment(
    key: String,
    file: FileHashes,
    entry: &CacheEntry,
    from_cache: bool,
) -> Enrichment {
    let has_data = entry.has_data();
    // A transport/HTTP error must never masquerade as fresh data: when the last
    // attempt failed we keep serving the previous good metadata but mark the
    // row stale and surface the error, so callers do not present it as current.
    let stale = has_data && entry.last_status == EnrichStatus::Error;
    let status = if stale {
        EnrichStatus::Error
    } else if has_data {
        EnrichStatus::Resolved
    } else {
        entry.last_status
    };
    // A match from one provider must not hide the other provider's failure.
    let fetch_error = entry.last_error.clone();
    Enrichment {
        key,
        file,
        preferred: entry.preferred.or_else(|| {
            choose_preferred(None, entry.modrinth.as_ref(), entry.curseforge.as_ref())
        }),
        modrinth: entry.modrinth.clone(),
        curseforge: entry.curseforge.clone(),
        status,
        checked_ms: entry.data_checked_ms.max(entry.last_attempt_ms),
        from_cache,
        stale,
        fetch_error,
    }
}

/// Prefer Modrinth metadata; download provenance is retained separately.
pub(super) fn choose_preferred(
    _hint: Option<&PlatformHint>,
    modrinth: Option<&ProviderMatch>,
    curseforge: Option<&ProviderMatch>,
) -> Option<Provider> {
    if modrinth.is_some() {
        Some(Provider::Modrinth)
    } else if curseforge.is_some() {
        Some(Provider::CurseForge)
    } else {
        None
    }
}

pub(super) fn build_modrinth_match(
    project_id: &str,
    version: &Value,
    detail: Option<&Value>,
    hint: Option<&PlatformHint>,
) -> ProviderMatch {
    let version_id = version.get("id").and_then(|v| v.as_str()).map(str::to_string);
    let version_name = version.get("version_number").and_then(|v| v.as_str()).map(str::to_string);
    let files = version.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let primary = files
        .iter()
        .find(|f| f.get("primary").and_then(|p| p.as_bool()).unwrap_or(false))
        .or_else(|| files.first());
    let file_url = primary.and_then(|f| f.get("url")).and_then(|v| v.as_str()).map(str::to_string);
    let slug = detail
        .and_then(|d| d.get("slug"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let project_url = slug
        .as_ref()
        .map(|slug| format!("https://modrinth.com/mod/{slug}"))
        .or_else(|| hint.and_then(|h| h.url.clone()));
    let updated_ms = detail
        .and_then(|d| d.get("updated"))
        .and_then(|v| v.as_str())
        .and_then(parse_rfc3339_ms);
    ProviderMatch {
        provider: Provider::Modrinth,
        project_id: project_id.to_string(),
        exact_file: None, // Bound to the requested content hash by the batch caller.
        dependency_graph: None,
        dependency_names: Vec::new(),
        release_labels: Default::default(),
        environment: version.get("environment").and_then(Value::as_str).map(str::to_string),
        client_side: detail.and_then(|d| d.get("client_side")).and_then(Value::as_str).map(str::to_string),
        server_side: detail.and_then(|d| d.get("server_side")).and_then(Value::as_str).map(str::to_string),
        project_url,
        version_id,
        version_name,
        file_id: None,
        file_url,
        title: detail.and_then(|d| d.get("title")).and_then(|v| v.as_str()).map(str::to_string),
        author: detail.and_then(|d| d.get("mcs_author")).and_then(|v| v.as_str()).map(str::to_string),
        summary: detail.and_then(|d| d.get("description")).and_then(|v| v.as_str()).map(str::to_string),
        downloads: detail.and_then(|d| d.get("downloads")).and_then(|v| v.as_u64()),
        categories: detail
            .and_then(|d| d.get("categories"))
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        updated_ms,
        icon_url: detail.and_then(|d| d.get("icon_url")).and_then(|v| v.as_str()).map(str::to_string),
        icon: None,
        verified_sha1: None,
    }
}

pub(super) fn build_curseforge_match(
    mod_id: u64,
    file: &Value,
    detail: Option<&Value>,
    hint: Option<&PlatformHint>,
) -> ProviderMatch {
    let file_id = file.get("id").and_then(|v| v.as_u64()).map(|v| v.to_string());
    let file_url = file.get("downloadUrl").and_then(|v| v.as_str()).map(str::to_string);
    let slug = detail
        .and_then(|d| d.get("slug"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let project_url = slug
        .as_ref()
        .map(|slug| format!("https://www.curseforge.com/minecraft/mc-mods/{slug}"))
        .or_else(|| hint.and_then(|h| h.url.clone()));
    let categories = detail
        .and_then(|d| d.get("categories"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|c| c.get("name").and_then(|v| v.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let author = detail
        .and_then(|d| d.get("authors"))
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .and_then(|a| a.get("name"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let updated_ms = detail
        .and_then(|d| d.get("dateModified"))
        .and_then(|v| v.as_str())
        .and_then(parse_rfc3339_ms);
    ProviderMatch {
        provider: Provider::CurseForge,
        project_id: mod_id.to_string(),
        exact_file: Some(crate::mod_platform::curseforge_file_facts(file)),
        dependency_graph: None,
        dependency_names: Vec::new(),
        release_labels: Default::default(),
        environment: None, client_side: None, server_side: None,
        project_url,
        version_id: None,
        version_name: file.get("displayName").and_then(|v| v.as_str()).map(str::to_string),
        file_id,
        file_url,
        title: detail.and_then(|d| d.get("name")).and_then(|v| v.as_str()).map(str::to_string),
        author,
        summary: detail.and_then(|d| d.get("summary")).and_then(|v| v.as_str()).map(str::to_string),
        downloads: detail.and_then(|d| d.get("downloadCount")).and_then(|v| v.as_u64()),
        categories,
        updated_ms,
        icon_url: detail
            .and_then(|d| d.get("logo"))
            .and_then(|l| l.get("url"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        icon: None,
        verified_sha1: None,
    }
}

/// Extract the `sha1` (algo 1) value from a CurseForge file object.
pub(super) fn curseforge_file_sha1(file: &Value) -> Option<String> {
    file.get("hashes")?
        .as_array()?
        .iter()
        .find(|h| h.get("algo").and_then(|a| a.as_u64()) == Some(1))
        .and_then(|h| h.get("value"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_ascii_lowercase())
}

pub(super) fn parse_rfc3339_ms(raw: &str) -> Option<u64> {
    // Minimal RFC3339 (UTC) parser: `YYYY-MM-DDTHH:MM:SS[.fff][Z|±HH:MM]`.
    // Providers only ever emit this shape; anything else yields `None`.
    let bytes = raw.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        std::str::from_utf8(bytes.get(range)?).ok()?.parse::<i64>().ok()
    };
    let year = number(0..4)?;
    let month = number(5..7)?;
    let day = number(8..10)?;
    let hour = number(11..13)?;
    let minute = number(14..16)?;
    let second = number(17..19)?;
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3_600 + minute * 60 + second;
    (secs >= 0).then_some(secs as u64 * 1000)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// algorithm).
pub(super) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * month + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(super) fn backoff_ms(attempt: u32) -> u64 {
    500u64.saturating_mul(1u64 << attempt.min(6))
}

/// Parse `Retry-After` (delta-seconds; HTTP-date is treated as absent).
pub(super) fn retry_after_ms(response: &HttpResponse) -> Option<u64> {
    let value = response.header("retry-after")?.trim();
    value.parse::<u64>().ok().map(|secs| secs.saturating_mul(1000))
}

// ---------------------------------------------------------------------------
// CurseForge fingerprint (MurmurHash2, 32-bit, seed 1) — mirrors api_mods.
// ---------------------------------------------------------------------------

pub(super) fn curseforge_fingerprint(bytes: &[u8]) -> u32 {
    let start = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) { 3 } else { 0 };
    let filtered: Vec<u8> = bytes[start..]
        .iter()
        .copied()
        .filter(|byte| !matches!(byte, 0x09 | 0x0A | 0x0D | 0x20))
        .collect();
    murmur2_32(&filtered)
}

pub(super) fn murmur2_32(data: &[u8]) -> u32 {
    const M: u32 = 0x5bd1_e995;
    const R: u32 = 24;
    const SEED: u32 = 1;
    let len = data.len();
    let mut hash: u32 = SEED ^ (len as u32);
    let mut index = 0;
    while index + 4 <= len {
        let mut k = u32::from_le_bytes([
            data[index],
            data[index + 1],
            data[index + 2],
            data[index + 3],
        ]);
        k = k.wrapping_mul(M);
        k ^= k >> R;
        k = k.wrapping_mul(M);
        hash = hash.wrapping_mul(M);
        hash ^= k;
        index += 4;
    }
    let remainder = len - index;
    if remainder == 3 {
        hash ^= (data[index + 2] as u32) << 16;
    }
    if remainder >= 2 {
        hash ^= (data[index + 1] as u32) << 8;
    }
    if remainder >= 1 {
        hash ^= data[index] as u32;
        hash = hash.wrapping_mul(M);
    }
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(M);
    hash ^= hash >> 15;
    hash
}

