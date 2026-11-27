//! Supplemental upstream fetchers: Mojang manifest & details (Plan A: eager releases +
//! resumable SHA-1 reuse + on-demand non-release backfill), Fabric global loader/installer
//! lists, and Fabric on-demand SingleFlight `provider_answer` lookups.

use super::config::UpstreamEndpoints;
use super::prism::parse_maven_coordinate;
use super::store::{CatalogStore, StagedAsset, StagedMcDetail, StagedRelease};
use super::types::*;
use futures_util::StreamExt;
use serde_json::{json, Value};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::Semaphore;

const MAX_MANIFEST_BYTES: usize = 16 * 1024 * 1024;
const MAX_DETAIL_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHECKSUM_BYTES: usize = 1024;
const PER_HOST_CONCURRENCY: usize = 4;

pub struct MojangSyncResult {
    pub fingerprint: String,
    pub releases: Vec<StagedRelease>,
    pub details: Vec<StagedMcDetail>,
    pub fetched_details: u64,
    pub failed_details: u64,
}

pub struct FabricGlobalSyncResult {
    pub loader_fingerprint: String,
    pub installer_fingerprint: String,
    pub loader_releases: Vec<StagedRelease>,
    pub installer_releases: Vec<StagedRelease>,
    pub checksums_fetched: u64,
}

async fn fetch_bounded_bytes(
    client: &reqwest::Client,
    url: &str,
    user_agent: &str,
    timeout: std::time::Duration,
    max_bytes: usize,
    source_name: &str,
) -> Result<(reqwest::StatusCode, Vec<u8>), MetadataError> {
    let resp = client
        .get(url)
        .header(reqwest::header::USER_AGENT, user_agent)
        .timeout(timeout)
        .send()
        .await
        .map_err(|e| MetadataError::Upstream {
            source_name: source_name.into(),
            message: format!("request to {url} failed: {e}"),
        })?;
    let status = resp.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let retry_after_secs = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(60)
            .max(1);
        return Err(MetadataError::RateLimited {
            source_name: source_name.into(),
            retry_after_secs,
        });
    }
    if resp
        .content_length()
        .is_some_and(|n| n > max_bytes as u64)
    {
        return Err(MetadataError::Upstream {
            source_name: source_name.into(),
            message: format!(
                "response from {url} exceeded {}",
                crate::foundation_cache::format_bytes(max_bytes as u64)
            ),
        });
    }
    let mut stream = resp.bytes_stream();
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| MetadataError::Upstream {
            source_name: source_name.into(),
            message: format!("reading body from {url} failed: {e}"),
        })?;
        if out.len() + chunk.len() > max_bytes {
            return Err(MetadataError::Upstream {
                source_name: source_name.into(),
                message: format!(
                    "body from {url} exceeded {}",
                    crate::foundation_cache::format_bytes(max_bytes as u64)
                ),
            });
        }
        out.extend_from_slice(&chunk);
    }
    Ok((status, out))
}

/// Sync Mojang `version_manifest_v2.json`.
///
/// Plan A:
/// - All manifest entries (1,000+ releases/snapshots/old_alpha/old_beta) are recorded
///   immediately in `release` and `mc_detail`.
/// - All `type == "release"` entries have their version detail JSON verified & fetched
///   (reusing already-verified details by `sha1` across generations so subsequent syncs
///   perform ~0 detail HTTP calls).
/// - Non-release entries reuse any already-verified detail by `sha1`, and otherwise stay
///   marked `detail_status = "pending"` until backfilled on demand or in a later pass.
#[allow(clippy::too_many_arguments)]
pub async fn sync_mojang(
    client: &reqwest::Client,
    endpoints: &UpstreamEndpoints,
    store: &CatalogStore,
    prism_mc_map: &HashMap<String, ReleaseRecord>,
    prism_java_majors: &HashMap<String, Vec<u32>>,
    cancelled: Arc<AtomicBool>,
    supplemental_counter: Arc<AtomicU64>,
) -> Result<MojangSyncResult, MetadataError> {
    let (status, raw_manifest) = fetch_bounded_bytes(
        client,
        &endpoints.mojang_manifest_url,
        &endpoints.user_agent,
        endpoints.request_timeout,
        MAX_MANIFEST_BYTES,
        SOURCE_MOJANG,
    )
    .await?;
    if !status.is_success() {
        return Err(MetadataError::Upstream {
            source_name: SOURCE_MOJANG.into(),
            message: format!("Mojang manifest returned HTTP {}", status.as_u16()),
        });
    }
    let fingerprint = format!("{:x}", Sha256::digest(&raw_manifest));
    let manifest: Value = serde_json::from_slice(&raw_manifest).map_err(|e| {
        MetadataError::Upstream {
            source_name: SOURCE_MOJANG.into(),
            message: format!("invalid Mojang manifest JSON: {e}"),
        }
    })?;
    let versions = manifest
        .get("versions")
        .and_then(Value::as_array)
        .ok_or_else(|| MetadataError::Upstream {
            source_name: SOURCE_MOJANG.into(),
            message: "Mojang manifest missing versions array".into(),
        })?;

    struct PendingFetch {
        mc_version: String,
        url: String,
        sha1: Option<String>,
        prism_java_json: Option<String>,
    }

    let mut releases = Vec::with_capacity(versions.len());
    let mut details: HashMap<String, StagedMcDetail> = HashMap::with_capacity(versions.len());
    let mut to_fetch = Vec::new();
    let now = now_unix_secs();

    for v in versions {
        if cancelled.load(Ordering::Acquire) {
            return Err(MetadataError::Cancelled);
        }
        let Some(id) = v.get("id").and_then(Value::as_str) else {
            continue;
        };
        let raw_type = v.get("type").and_then(Value::as_str).map(str::to_owned);
        let release_time_raw = v
            .get("releaseTime")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let release_time_utc = release_time_raw
            .as_deref()
            .and_then(parse_rfc3339_utc_secs);
        let detail_url = v.get("url").and_then(Value::as_str).map(str::to_owned);
        let detail_sha1 = v
            .get("sha1")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase);

        let mut sources = vec!["mojang"];
        let mut conflicts = Vec::new();
        if let Some(prism_rel) = prism_mc_map.get(id) {
            sources.insert(0, "prism");
            if prism_rel.raw_type.is_some()
                && raw_type.is_some()
                && prism_rel.raw_type != raw_type
            {
                conflicts.push(json!({
                    "field": "raw_type",
                    "prism": prism_rel.raw_type,
                    "mojang": raw_type,
                }));
            }
            if prism_rel.release_time_utc.is_some()
                && release_time_utc.is_some()
                && prism_rel.release_time_utc != release_time_utc
            {
                conflicts.push(json!({
                    "field": "release_time_utc",
                    "prism": prism_rel.release_time_raw,
                    "mojang": release_time_raw,
                }));
            }
        }

        releases.push(StagedRelease {
            component_uid: UID_MINECRAFT.into(),
            version: id.to_string(),
            raw_type: raw_type.clone(),
            official_stable: None,
            recommended: None,
            release_time_raw,
            release_time_utc,
            sources_json: json!(sources).to_string(),
            conflicts_json: (!conflicts.is_empty()).then(|| json!(conflicts).to_string()),
            entry_key: None,
            requirements: vec![],
            assets: vec![],
        });

        let prism_java_json = prism_java_majors
            .get(id)
            .map(|majors| json!(majors).to_string());

        // Reuse previously verified detail by SHA-1 if available.
        if let Some(sha1) = detail_sha1.as_deref() {
            if let Ok(Some((prev, prev_asset))) = store.find_reusable_mc_detail_by_sha1(sha1) {
                details.insert(
                    id.to_string(),
                    StagedMcDetail {
                        mc_version: id.to_string(),
                        mojang_detail_url: detail_url,
                        mojang_detail_sha1: detail_sha1,
                        detail_status: prev.detail_status,
                        java_major: prev.java_major,
                        prism_java_majors_json: prism_java_json.or(prev.prism_java_majors_json),
                        server_asset: prev_asset.map(|a| StagedAsset {
                            purpose: a.purpose,
                            group_id: a.group_id,
                            artifact_id: a.artifact_id,
                            version: a.version,
                            classifier: a.classifier,
                            maven_path: a.maven_path,
                            url: a.url,
                            hash_algo: a.hash_algo,
                            hash_value: a.hash_value,
                            size_bytes: a.size_bytes,
                            source_name: a.source_name,
                        }),
                        missing_reason: prev.missing_reason,
                        checked_at: prev.checked_at,
                    },
                );
                continue;
            }
        }

        let is_release = raw_type.as_deref() == Some("release");
        if is_release {
            if let Some(url) = detail_url.clone() {
                to_fetch.push(PendingFetch {
                    mc_version: id.to_string(),
                    url,
                    sha1: detail_sha1.clone(),
                    prism_java_json: prism_java_json.clone(),
                });
            } else {
                details.insert(
                    id.to_string(),
                    StagedMcDetail {
                        mc_version: id.to_string(),
                        mojang_detail_url: None,
                        mojang_detail_sha1: detail_sha1,
                        detail_status: "fetch_failed".into(),
                        java_major: None,
                        prism_java_majors_json: prism_java_json,
                        server_asset: None,
                        missing_reason: Some("mojang manifest entry missing detail url".into()),
                        checked_at: Some(now),
                    },
                );
            }
        } else {
            // Plan A: record non-release manifest entry immediately; backfill detail on demand.
            details.insert(
                id.to_string(),
                StagedMcDetail {
                    mc_version: id.to_string(),
                    mojang_detail_url: detail_url,
                    mojang_detail_sha1: detail_sha1,
                    detail_status: "pending".into(),
                    java_major: None,
                    prism_java_majors_json: prism_java_json,
                    server_asset: None,
                    missing_reason: Some("non_release_detail_pending".into()),
                    checked_at: None,
                },
            );
        }
    }

    // Fetch missing release details concurrently with strict per-host concurrency (4).
    let sem = Arc::new(Semaphore::new(PER_HOST_CONCURRENCY));
    let mut join_set = tokio::task::JoinSet::new();

    for item in to_fetch {
        let permit = sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| MetadataError::Storage("semaphore closed".into()))?;
        if cancelled.load(Ordering::Acquire) {
            return Err(MetadataError::Cancelled);
        }
        let client = client.clone();
        let ua = endpoints.user_agent.clone();
        let timeout = endpoints.request_timeout;
        let cancel = cancelled.clone();
        let counter = supplemental_counter.clone();
        join_set.spawn(async move {
            let _permit = permit;
            if cancel.load(Ordering::Acquire) {
                return Err(MetadataError::Cancelled);
            }
            let fetched = fetch_and_parse_mojang_detail(
                &client,
                &item.mc_version,
                &item.url,
                item.sha1.as_deref(),
                item.prism_java_json,
                &ua,
                timeout,
            )
            .await;
            counter.fetch_add(1, Ordering::Relaxed);
            Ok((item.mc_version, fetched))
        });
    }

    let mut fetched_details = 0u64;
    let mut failed_details = 0u64;

    while let Some(res) = join_set.join_next().await {
        match res {
            Ok(Ok((mc_ver, Ok(detail)))) => {
                fetched_details += 1;
                details.insert(mc_ver, detail);
            }
            Ok(Ok((mc_ver, Err((url, sha1, prism_java, err_msg))))) => {
                failed_details += 1;
                details.insert(
                    mc_ver.clone(),
                    StagedMcDetail {
                        mc_version: mc_ver,
                        mojang_detail_url: Some(url),
                        mojang_detail_sha1: sha1,
                        detail_status: "fetch_failed".into(),
                        java_major: None,
                        prism_java_majors_json: prism_java,
                        server_asset: None,
                        missing_reason: Some(err_msg),
                        checked_at: Some(now_unix_secs()),
                    },
                );
            }
            Ok(Err(MetadataError::Cancelled)) => return Err(MetadataError::Cancelled),
            Ok(Err(e)) => return Err(e),
            Err(e) => {
                return Err(MetadataError::Storage(format!(
                    "mojang detail task panicked: {e}"
                )));
            }
        }
    }

    // Preserve Prism-only MC entries that aren't in Mojang's manifest.
    for (mc_ver, majors) in prism_java_majors {
        details.entry(mc_ver.clone()).or_insert_with(|| StagedMcDetail {
            mc_version: mc_ver.clone(),
            mojang_detail_url: None,
            mojang_detail_sha1: None,
            detail_status: "no_mojang_record".into(),
            java_major: None,
            prism_java_majors_json: Some(json!(majors).to_string()),
            server_asset: None,
            missing_reason: Some("version absent from mojang manifest".into()),
            checked_at: Some(now),
        });
    }

    Ok(MojangSyncResult {
        fingerprint,
        releases,
        details: details.into_values().collect(),
        fetched_details,
        failed_details,
    })
}

/// Fetch, SHA-1 verify, and parse a single Mojang version detail JSON.
/// Used both during full sync (for releases) and on-demand backfill (for non-release entries).
pub async fn fetch_and_parse_mojang_detail(
    client: &reqwest::Client,
    mc_version: &str,
    url: &str,
    expected_sha1: Option<&str>,
    prism_java_json: Option<String>,
    user_agent: &str,
    timeout: std::time::Duration,
) -> Result<StagedMcDetail, (String, Option<String>, Option<String>, String)> {
    let checked_at = now_unix_secs();
    let (status, bytes) =
        match fetch_bounded_bytes(client, url, user_agent, timeout, MAX_DETAIL_BYTES, SOURCE_MOJANG)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                return Err((
                    url.to_string(),
                    expected_sha1.map(str::to_owned),
                    prism_java_json,
                    e.to_string(),
                ))
            }
        };
    if !status.is_success() {
        return Err((
            url.to_string(),
            expected_sha1.map(str::to_owned),
            prism_java_json,
            format!("HTTP {}", status.as_u16()),
        ));
    }
    let actual_sha1 = format!("{:x}", Sha1::digest(&bytes));
    if let Some(expected) = expected_sha1 {
        if !actual_sha1.eq_ignore_ascii_case(expected) {
            return Err((
                url.to_string(),
                Some(expected.to_string()),
                prism_java_json,
                format!("detail SHA-1 mismatch: expected {expected}, got {actual_sha1}"),
            ));
        }
    }

    let json: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => {
            return Err((
                url.to_string(),
                expected_sha1.map(str::to_owned),
                prism_java_json,
                format!("invalid detail JSON: {e}"),
            ))
        }
    };

    let java_major = json
        .pointer("/javaVersion/majorVersion")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|m| (8..=100).contains(m));

    let server_node = json.pointer("/downloads/server");
    let (detail_status, server_asset, missing_reason) = if let Some(srv) = server_node {
        let srv_url = srv.get("url").and_then(Value::as_str).map(str::to_owned);
        let srv_sha1 = srv
            .get("sha1")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase);
        let srv_size = srv.get("size").and_then(Value::as_u64);
        if srv_url.is_some() && srv_sha1.is_some() {
            (
                "ok".to_string(),
                Some(StagedAsset {
                    purpose: "server_jar".into(),
                    group_id: Some("net.minecraft".into()),
                    artifact_id: Some("server".into()),
                    version: Some(mc_version.to_string()),
                    classifier: None,
                    maven_path: None,
                    url: srv_url,
                    hash_algo: Some("sha1".into()),
                    hash_value: srv_sha1,
                    size_bytes: srv_size,
                    source_name: SOURCE_MOJANG.into(),
                }),
                None,
            )
        } else {
            (
                "no_server".to_string(),
                None,
                Some("mojang downloads.server incomplete".into()),
            )
        }
    } else {
        (
            "no_server".to_string(),
            None,
            Some("mojang detail has no downloads.server".into()),
        )
    };

    Ok(StagedMcDetail {
        mc_version: mc_version.to_string(),
        mojang_detail_url: Some(url.to_string()),
        mojang_detail_sha1: Some(actual_sha1),
        detail_status,
        java_major,
        prism_java_majors_json: prism_java_json,
        server_asset,
        missing_reason,
        checked_at: Some(checked_at),
    })
}

/// Sync Fabric Meta global Loader list (`/v2/versions/loader`) and Installer list
/// (`/v2/versions/installer`, plus official `.sha256` from Fabric Maven).
pub async fn sync_fabric_globals(
    client: &reqwest::Client,
    endpoints: &UpstreamEndpoints,
    store: &CatalogStore,
    prism_loader_versions: &HashMap<String, ReleaseRecord>,
    cancelled: Arc<AtomicBool>,
    supplemental_counter: Arc<AtomicU64>,
) -> Result<FabricGlobalSyncResult, MetadataError> {
    let loader_url = format!("{}/versions/loader", endpoints.fabric_meta_base_url);
    let (status, loader_bytes) = fetch_bounded_bytes(
        client,
        &loader_url,
        &endpoints.user_agent,
        endpoints.request_timeout,
        MAX_MANIFEST_BYTES,
        SOURCE_FABRIC_LOADER,
    )
    .await?;
    if !status.is_success() {
        return Err(MetadataError::Upstream {
            source_name: SOURCE_FABRIC_LOADER.into(),
            message: format!("Fabric loader list returned HTTP {}", status.as_u16()),
        });
    }
    let loader_fingerprint = format!("{:x}", Sha256::digest(&loader_bytes));
    let loader_items: Vec<Value> = serde_json::from_slice(&loader_bytes).map_err(|e| {
        MetadataError::Upstream {
            source_name: SOURCE_FABRIC_LOADER.into(),
            message: format!("invalid Fabric loader JSON: {e}"),
        }
    })?;

    let mut loader_releases = Vec::with_capacity(loader_items.len());
    for item in loader_items {
        let Some(version) = item.get("version").and_then(Value::as_str) else {
            continue;
        };
        let stable = item.get("stable").and_then(Value::as_bool);
        let maven = item.get("maven").and_then(Value::as_str);
        let mut sources = vec!["fabric_meta"];
        if prism_loader_versions.contains_key(version) {
            sources.insert(0, "prism");
        }
        let mut assets = Vec::new();
        if let Some(coord) = maven {
            if let Some((g, a, v, c, path)) = parse_maven_coordinate(coord) {
                assets.push(StagedAsset {
                    purpose: "loader_jar".into(),
                    group_id: Some(g),
                    artifact_id: Some(a),
                    version: Some(v),
                    classifier: c,
                    maven_path: Some(path.clone()),
                    url: Some(format!("{}/{path}", endpoints.fabric_maven_base_url)),
                    hash_algo: None,
                    hash_value: None,
                    size_bytes: None,
                    source_name: SOURCE_FABRIC_LOADER.into(),
                });
            }
        }
        loader_releases.push(StagedRelease {
            component_uid: UID_FABRIC_LOADER.into(),
            version: version.to_string(),
            // Fabric Meta's `stable` boolean marks only the single latest recommended release,
            // NOT release-vs-preview channel. Leave `raw_type` as `None` so Prism's factual
            // `type: "release"` is preserved when merged.
            raw_type: None,
            official_stable: stable,
            recommended: None,
            // Fabric Meta /v2/versions/loader does not carry releaseTime; Prism fills it.
            release_time_raw: None,
            release_time_utc: None,
            sources_json: json!(sources).to_string(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![],
            assets,
        });
    }

    if cancelled.load(Ordering::Acquire) {
        return Err(MetadataError::Cancelled);
    }

    // 2. Fabric installer list
    let installer_url = format!("{}/versions/installer", endpoints.fabric_meta_base_url);
    let (status, installer_bytes) = fetch_bounded_bytes(
        client,
        &installer_url,
        &endpoints.user_agent,
        endpoints.request_timeout,
        MAX_MANIFEST_BYTES,
        SOURCE_FABRIC_INSTALLER,
    )
    .await?;
    if !status.is_success() {
        return Err(MetadataError::Upstream {
            source_name: SOURCE_FABRIC_INSTALLER.into(),
            message: format!("Fabric installer list returned HTTP {}", status.as_u16()),
        });
    }
    let installer_fingerprint = format!("{:x}", Sha256::digest(&installer_bytes));
    let installer_items: Vec<Value> = serde_json::from_slice(&installer_bytes).map_err(|e| {
        MetadataError::Upstream {
            source_name: SOURCE_FABRIC_INSTALLER.into(),
            message: format!("invalid Fabric installer JSON: {e}"),
        }
    })?;

    struct InstallerRow {
        version: String,
        stable: Option<bool>,
        url: String,
        maven: Option<String>,
        cached_sha256: Option<String>,
    }

    let mut rows = Vec::with_capacity(installer_items.len());
    for item in installer_items {
        let Some(version) = item.get("version").and_then(Value::as_str) else {
            continue;
        };
        let stable = item.get("stable").and_then(Value::as_bool);
        let maven = item.get("maven").and_then(Value::as_str).map(str::to_owned);
        let url = item
            .get("url")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "{}/net/fabricmc/fabric-installer/{version}/fabric-installer-{version}.jar",
                    endpoints.fabric_maven_base_url
                )
            });
        let cached_sha256 = store
            .find_reusable_fabric_installer_sha256(version)
            .ok()
            .flatten();
        rows.push(InstallerRow {
            version: version.to_string(),
            stable,
            url,
            maven,
            cached_sha256,
        });
    }

    // Fetch missing `.sha256` from Fabric Maven for the recommended installer and the
    // top recent standard installers (bounded concurrency 4) so limited downgrade also has
    // cached official checksums without flooding Maven with dozens of legacy requests.
    let sem = Arc::new(Semaphore::new(PER_HOST_CONCURRENCY));
    let mut join_set = tokio::task::JoinSet::new();
    let mut fetched_hashes: HashMap<String, String> = HashMap::new();
    let mut checksums_fetched = 0u64;
    let mut recent_standard_seen = 0usize;

    for row in &rows {
        let is_standard_installer = {
            let parts: Vec<&str> = row.version.trim().split('.').collect();
            (2..=4).contains(&parts.len())
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        };
        let prefetch = row.stable == Some(true)
            || (is_standard_installer && recent_standard_seen < 5);
        if is_standard_installer {
            recent_standard_seen += 1;
        }
        if row.cached_sha256.is_some() || !prefetch {
            continue;
        }
        let permit = sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| MetadataError::Storage("semaphore closed".into()))?;
        if cancelled.load(Ordering::Acquire) {
            return Err(MetadataError::Cancelled);
        }
        let client = client.clone();
        let sha_url = format!("{}.sha256", row.url);
        let ver = row.version.clone();
        let ua = endpoints.user_agent.clone();
        let timeout = endpoints.request_timeout;
        let counter = supplemental_counter.clone();
        join_set.spawn(async move {
            let _permit = permit;
            let res = fetch_bounded_bytes(
                &client,
                &sha_url,
                &ua,
                timeout,
                MAX_CHECKSUM_BYTES,
                SOURCE_FABRIC_INSTALLER,
            )
            .await;
            counter.fetch_add(1, Ordering::Relaxed);
            let parsed = res.ok().and_then(|(st, bytes)| {
                if !st.is_success() {
                    return None;
                }
                let text = String::from_utf8(bytes).ok()?;
                let hex = text.trim().to_ascii_lowercase();
                (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
            });
            (ver, parsed)
        });
    }

    while let Some(res) = join_set.join_next().await {
        if let Ok((ver, Some(hex))) = res {
            checksums_fetched += 1;
            fetched_hashes.insert(ver, hex);
        }
    }

    let mut installer_releases = Vec::with_capacity(rows.len());
    for row in rows {
        let sha256 = row
            .cached_sha256
            .or_else(|| fetched_hashes.remove(&row.version));
        let (group_id, artifact_id, maven_ver, classifier, maven_path) = row
            .maven
            .as_deref()
            .and_then(parse_maven_coordinate)
            .map(|(g, a, v, c, p)| (Some(g), Some(a), Some(v), c, Some(p)))
            .unwrap_or_else(|| {
                (
                    Some("net.fabricmc".into()),
                    Some("fabric-installer".into()),
                    Some(row.version.clone()),
                    None,
                    Some(format!(
                        "net/fabricmc/fabric-installer/{v}/fabric-installer-{v}.jar",
                        v = row.version
                    )),
                )
            });
        let asset = StagedAsset {
            purpose: "installer".into(),
            group_id,
            artifact_id,
            version: maven_ver,
            classifier,
            maven_path,
            url: Some(row.url),
            hash_algo: sha256.as_ref().map(|_| "sha256".to_string()),
            hash_value: sha256,
            size_bytes: None,
            source_name: SOURCE_FABRIC_INSTALLER.into(),
        };
        installer_releases.push(StagedRelease {
            component_uid: UID_FABRIC_INSTALLER.into(),
            version: row.version,
            // Fabric Meta's `stable` boolean marks only the single latest recommended installer.
            raw_type: None,
            official_stable: row.stable,
            recommended: None,
            release_time_raw: None,
            release_time_utc: None,
            sources_json: json!(["fabric_meta"]).to_string(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![],
            assets: vec![asset],
        });
    }

    Ok(FabricGlobalSyncResult {
        loader_fingerprint,
        installer_fingerprint,
        loader_releases,
        installer_releases,
        checksums_fetched,
    })
}

/// On-demand fetch of Fabric Meta `/v2/versions/loader/{mc}` -> updates `provider_answer`.
pub async fn fetch_fabric_mc_loaders(
    client: &reqwest::Client,
    endpoints: &UpstreamEndpoints,
    store: &CatalogStore,
    mc_version: &str,
) -> Result<ProviderAnswerRecord, MetadataError> {
    let url = format!("{}/versions/loader/{}", endpoints.fabric_meta_base_url, mc_version);
    let now = now_unix_secs();
    let res = fetch_bounded_bytes(
        client,
        &url,
        &endpoints.user_agent,
        endpoints.request_timeout,
        MAX_MANIFEST_BYTES,
        PROVIDER_FABRIC,
    )
    .await;

    match res {
        Ok((status, bytes)) if status.is_success() => {
            let items: Vec<Value> = serde_json::from_slice(&bytes).map_err(|e| {
                MetadataError::Upstream {
                    source_name: PROVIDER_FABRIC.into(),
                    message: format!("invalid Fabric loader/{mc_version} JSON: {e}"),
                }
            })?;
            let versions: Vec<String> = items
                .iter()
                .filter_map(|it| it.pointer("/loader/version").and_then(Value::as_str))
                .map(str::to_owned)
                .collect();
            let answer_status = if versions.is_empty() {
                "empty_or_unsupported"
            } else {
                "listed"
            };
            let payload = json!({ "loaders": versions }).to_string();
            let fp = format!("{:x}", Sha256::digest(&bytes));
            store.upsert_provider_answer(
                PROVIDER_FABRIC,
                QUERY_FABRIC_MC_LOADERS,
                mc_version,
                answer_status,
                Some(&payload),
                Some(&fp),
                now,
                now + PROVIDER_ANSWER_TTL_SECS,
                None,
                None,
            )
        }
        Ok((status, _))
            if status == reqwest::StatusCode::NOT_FOUND
                || status == reqwest::StatusCode::BAD_REQUEST =>
        {
            let payload = json!({ "loaders": [] }).to_string();
            store.upsert_provider_answer(
                PROVIDER_FABRIC,
                QUERY_FABRIC_MC_LOADERS,
                mc_version,
                "empty_or_unsupported",
                Some(&payload),
                None,
                now,
                now + PROVIDER_ANSWER_TTL_SECS,
                None,
                None,
            )
        }
        Ok((status, _)) => {
            let msg = format!("Fabric Meta returned HTTP {}", status.as_u16());
            let _ = store.upsert_provider_answer(
                PROVIDER_FABRIC,
                QUERY_FABRIC_MC_LOADERS,
                mc_version,
                "fetch_failed",
                None,
                None,
                now,
                now + 60,
                Some(now + 60),
                Some(&msg),
            );
            Err(MetadataError::Upstream {
                source_name: PROVIDER_FABRIC.into(),
                message: msg,
            })
        }
        Err(MetadataError::RateLimited {
            source_name,
            retry_after_secs,
        }) => {
            let msg = format!("rate limited; retry after {retry_after_secs}s");
            let _ = store.upsert_provider_answer(
                PROVIDER_FABRIC,
                QUERY_FABRIC_MC_LOADERS,
                mc_version,
                "fetch_failed",
                None,
                None,
                now,
                now + retry_after_secs as i64,
                Some(now + retry_after_secs as i64),
                Some(&msg),
            );
            Err(MetadataError::RateLimited {
                source_name,
                retry_after_secs,
            })
        }
        Err(e) => {
            let msg = e.to_string();
            let _ = store.upsert_provider_answer(
                PROVIDER_FABRIC,
                QUERY_FABRIC_MC_LOADERS,
                mc_version,
                "fetch_failed",
                None,
                None,
                now,
                now + 60,
                Some(now + 60),
                Some(&msg),
            );
            Err(e)
        }
    }
}

/// On-demand fetch of Fabric Meta `/v2/versions/loader/{mc}/{loader}/server/json`.
pub async fn fetch_fabric_server_json(
    client: &reqwest::Client,
    endpoints: &UpstreamEndpoints,
    store: &CatalogStore,
    mc_version: &str,
    loader_version: &str,
) -> Result<ProviderAnswerRecord, MetadataError> {
    let key = format!("{mc_version}+{loader_version}");
    let url = format!(
        "{}/versions/loader/{}/{}/server/json",
        endpoints.fabric_meta_base_url, mc_version, loader_version
    );
    let now = now_unix_secs();
    let res = fetch_bounded_bytes(
        client,
        &url,
        &endpoints.user_agent,
        endpoints.request_timeout,
        MAX_DETAIL_BYTES,
        PROVIDER_FABRIC,
    )
    .await;

    match res {
        Ok((status, bytes)) if status.is_success() => {
            let json_val: Value = serde_json::from_slice(&bytes).map_err(|e| {
                MetadataError::Upstream {
                    source_name: PROVIDER_FABRIC.into(),
                    message: format!("invalid Fabric server/json for {key}: {e}"),
                }
            })?;
            let fp = format!("{:x}", Sha256::digest(&bytes));
            store.upsert_provider_answer(
                PROVIDER_FABRIC,
                QUERY_FABRIC_SERVER_JSON,
                &key,
                "listed",
                Some(&json_val.to_string()),
                Some(&fp),
                now,
                now + PROVIDER_ANSWER_TTL_SECS,
                None,
                None,
            )
        }
        Ok((status, _))
            if status == reqwest::StatusCode::NOT_FOUND
                || status == reqwest::StatusCode::BAD_REQUEST =>
        {
            store.upsert_provider_answer(
                PROVIDER_FABRIC,
                QUERY_FABRIC_SERVER_JSON,
                &key,
                "empty_or_unsupported",
                None,
                None,
                now,
                now + PROVIDER_ANSWER_TTL_SECS,
                None,
                None,
            )
        }
        Ok((status, _)) => {
            let msg = format!("Fabric server/json returned HTTP {}", status.as_u16());
            let _ = store.upsert_provider_answer(
                PROVIDER_FABRIC,
                QUERY_FABRIC_SERVER_JSON,
                &key,
                "fetch_failed",
                None,
                None,
                now,
                now + 60,
                Some(now + 60),
                Some(&msg),
            );
            Err(MetadataError::Upstream {
                source_name: PROVIDER_FABRIC.into(),
                message: msg,
            })
        }
        Err(e) => {
            let msg = e.to_string();
            let _ = store.upsert_provider_answer(
                PROVIDER_FABRIC,
                QUERY_FABRIC_SERVER_JSON,
                &key,
                "fetch_failed",
                None,
                None,
                now,
                now + 60,
                Some(now + 60),
                Some(&msg),
            );
            Err(e)
        }
    }
}
