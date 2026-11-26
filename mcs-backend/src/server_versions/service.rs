//! Application-layer catalog query, Fabric 120-hour filtering, Java resolution,
//! base-install validation, Fabric installer selection, and Bridge validation raw access.

use super::classify::{
    classify_release, compare_version_desc, has_prerelease_marker, is_standard_numeric_version,
    Channel, Classification,
};
use super::policy::{
    self, McPolicySummary, McSupportTier, McVersionPolicyEvaluation,
};
use crate::jvm::{DefaultJvmRuleEngine, JvmRuleEngine};
use crate::modpack::ModLoaderType;
use crate::server_metadata::{
    format_utc_rfc3339, AssetRecord, FeatureFlags, MetadataError, ReleaseRecord,
    ServerMetadataService, UID_FABRIC_INSTALLER, UID_FABRIC_LOADER, UID_FORGE, UID_MINECRAFT,
    UID_NEOFORGE,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// 120 hours in seconds (Fabric installation page delay after MC releaseTime).
pub const FABRIC_DELAY_SECS: i64 = 120 * 3600;
pub const DEFAULT_PAGE_LIMIT: usize = 50;
pub const MAX_PAGE_LIMIT: usize = 200;

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("{0}")]
    BadRequest(String),
    #[error("Minecraft version '{0}' not found in catalog")]
    McNotFound(String),
    #[error("Minecraft version '{0}' lacks official releaseTime; cannot evaluate Fabric 120h cutoff")]
    McReleaseTimeUnknown(String),
    #[error("catalog generation {0} expired; please refresh from page 1")]
    GenerationExpired(i64),
    #[error("selected version is no longer selectable in the current catalog: {0}")]
    SelectionStale(String),
    #[error("catalog unavailable: {0}")]
    Unavailable(String),
}

#[derive(Debug, Clone, Serialize)]
pub struct MinecraftItem {
    pub version: String,
    pub release_time: Option<String>,
    pub release_time_utc: Option<i64>,
    pub raw_type: Option<String>,
    pub channel: Channel,
    pub nonstandard: bool,
    pub reason: String,
    pub java_major: Option<u32>,
    pub java_source: &'static str,
    pub has_server_download: bool,
    pub detail_status: String,
    pub mojang_detail_url: Option<String>,
    pub supported: bool,
    pub support_tier: McSupportTier,
    pub bridge_supported: bool,
    pub unsupported_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MinecraftPage {
    pub generation: i64,
    pub total: usize,
    pub items: Vec<MinecraftItem>,
    pub next_cursor: Option<String>,
    pub policy: McPolicySummary,
    pub historical_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoaderItem {
    pub loader: String,
    pub version: String,
    pub release_time: Option<String>,
    pub release_time_utc: Option<i64>,
    pub raw_type: Option<String>,
    pub official_stable: Option<bool>,
    pub recommended: Option<bool>,
    pub channel: Channel,
    pub nonstandard: bool,
    pub reason: String,
    pub installable: bool,
    pub uninstallable_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoadersMeta {
    pub mc_version: String,
    pub mc_release_time: Option<String>,
    pub fabric_cutoff_utc: Option<String>,
    pub fabric_delay_hours: u32,
    pub excluded_missing_time_count: usize,
    pub excluded_before_cutoff_count: usize,
    pub fabric_answer_status: Option<String>,
    pub mc_policy: McVersionPolicyEvaluation,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoadersPage {
    pub generation: i64,
    pub answer_rev: Option<i64>,
    pub total: usize,
    pub items: Vec<LoaderItem>,
    pub next_cursor: Option<String>,
    pub meta: LoadersMeta,
}

#[derive(Debug, Clone, Serialize)]
pub struct JavaResolution {
    pub mc_version: String,
    pub java_major: u32,
    pub source: &'static str,
}

#[derive(Debug, Clone)]
pub struct FabricInstallerCandidate {
    pub version: String,
    pub stable: bool,
    pub url: String,
    pub sha256: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct CursorToken {
    gen: i64,
    rev: Option<i64>,
    fp: String,
    offset: usize,
}

fn encode_cursor(token: &CursorToken) -> String {
    let json = serde_json::to_vec(token).unwrap_or_default();
    B64.encode(json)
}

fn decode_cursor(raw: &str) -> Result<CursorToken, CatalogError> {
    let bytes = B64
        .decode(raw)
        .map_err(|_| CatalogError::BadRequest("invalid cursor encoding".into()))?;
    serde_json::from_slice(&bytes)
        .map_err(|_| CatalogError::BadRequest("invalid cursor payload".into()))
}

pub fn loader_slug_to_uid(loader: &str) -> Option<&'static str> {
    match loader.trim().to_ascii_lowercase().as_str() {
        "forge" => Some(UID_FORGE),
        "neoforge" => Some(UID_NEOFORGE),
        "fabric" => Some(UID_FABRIC_LOADER),
        _ => None,
    }
}

pub fn uid_to_loader_slug(uid: &str) -> &'static str {
    match uid {
        UID_FORGE => "forge",
        UID_NEOFORGE => "neoforge",
        UID_FABRIC_LOADER => "fabric",
        _ => "unknown",
    }
}

pub struct ServerVersionCatalogService {
    metadata: Arc<ServerMetadataService>,
}

impl ServerVersionCatalogService {
    pub fn new(metadata: Arc<ServerMetadataService>) -> Arc<Self> {
        Arc::new(Self { metadata })
    }

    pub fn metadata(&self) -> &Arc<ServerMetadataService> {
        &self.metadata
    }

    pub async fn feature_flags(&self) -> FeatureFlags {
        self.metadata.feature_flags().await
    }

    /// Paginated Minecraft versions backed by the active (or cursor-pinned) generation.
    pub fn list_minecraft(
        &self,
        release_only: bool,
        include_historical: bool,
        limit: Option<usize>,
        cursor: Option<&str>,
    ) -> Result<MinecraftPage, CatalogError> {
        let limit = validate_limit(limit)?;
        let fp = format!("mc:{release_only}:{include_historical}");

        let (gen_info, offset) = match cursor {
            Some(raw) => {
                let tok = decode_cursor(raw)?;
                if tok.fp != fp {
                    return Err(CatalogError::BadRequest(
                        "cursor does not match query filters".into(),
                    ));
                }
                let g = self
                    .metadata
                    .open_generation(tok.gen)
                    .map_err(map_meta_err)?;
                (g, tok.offset)
            }
            None => (self.metadata.active_generation().map_err(map_meta_err)?, 0),
        };

        let store = self.metadata.store();
        let releases = store
            .list_releases_by_component(gen_info.id, UID_MINECRAFT)
            .map_err(map_meta_err)?;
        let details = store
            .list_mc_details_map(gen_info.id)
            .map_err(map_meta_err)?;

        let rule_engine = DefaultJvmRuleEngine::new();
        let mut items: Vec<MinecraftItem> = Vec::with_capacity(releases.len());
        let mut historical_count: usize = 0;

        for rel in releases {
            let cls = classify_release(
                UID_MINECRAFT,
                &rel.version,
                rel.raw_type.as_deref(),
                rel.official_stable,
            );
            if release_only && !cls.is_release_only_eligible() {
                continue;
            }
            let eval = policy::evaluate_mc_version(&rel.version);
            if !eval.supported {
                historical_count += 1;
                if !include_historical {
                    continue;
                }
            }
            let detail = details.get(&rel.version);
            let detail_status = detail
                .map(|d| d.detail_status.clone())
                .unwrap_or_else(|| "pending".to_string());
            let (java_major, java_source) = match detail {
                Some(d) if d.java_major.is_some() => (d.java_major, "mojang"),
                Some(d) if matches!(d.detail_status.as_str(), "ok" | "no_server") => {
                    // Only fall back to built-in rules when Mojang detail was verified
                    // and genuinely lacked `javaVersion`.
                    match rule_engine.resolve_requirement(&rel.version, None) {
                        Ok(req) if (8..=100).contains(&req.recommended_major) => {
                            (Some(req.recommended_major), "rule_fallback")
                        }
                        _ => (None, "unknown"),
                    }
                }
                _ => (None, "unknown"),
            };

            items.push(MinecraftItem {
                version: rel.version,
                release_time: rel
                    .release_time_utc
                    .map(format_utc_rfc3339)
                    .or(rel.release_time_raw),
                release_time_utc: rel.release_time_utc,
                raw_type: rel.raw_type,
                channel: cls.channel,
                nonstandard: cls.nonstandard,
                reason: cls.reason,
                java_major,
                java_source,
                has_server_download: detail.is_some_and(|d| d.server_asset_id.is_some()),
                detail_status,
                mojang_detail_url: detail.and_then(|d| d.mojang_detail_url.clone()),
                supported: eval.supported,
                support_tier: eval.tier,
                bridge_supported: eval.bridge_supported,
                unsupported_reason: eval.reason,
            });
        }

        items.sort_by(|a, b| sort_time_then_version(a.release_time_utc, &a.version, b.release_time_utc, &b.version));

        let total = items.len();
        let page_slice: Vec<MinecraftItem> = items.into_iter().skip(offset).take(limit).collect();
        let next_cursor = if offset + page_slice.len() < total {
            Some(encode_cursor(&CursorToken {
                gen: gen_info.id,
                rev: None,
                fp,
                offset: offset + page_slice.len(),
            }))
        } else {
            None
        };

        Ok(MinecraftPage {
            generation: gen_info.id,
            total,
            items: page_slice,
            next_cursor,
            policy: policy::summary(),
            historical_count,
        })
    }

    /// Paginated Loader candidates for a mandatory Minecraft version.
    ///
    /// - Forge/NeoForge: strict `equals net.minecraft == mc`.
    /// - Fabric: official `/v2/versions/loader/{mc}` + strict `loader_time > mc_time + 120h` UTC.
    pub async fn list_loaders(
        &self,
        mc_version: &str,
        loader_filter: Option<&str>,
        release_only: bool,
        limit: Option<usize>,
        cursor: Option<&str>,
    ) -> Result<LoadersPage, CatalogError> {
        let mc = mc_version.trim();
        if mc.is_empty() {
            return Err(CatalogError::BadRequest("mc query parameter is required".into()));
        }
        let limit = validate_limit(limit)?;
        let normalized_loader = match loader_filter.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => {
                let uid = loader_slug_to_uid(raw).ok_or_else(|| {
                    CatalogError::BadRequest(format!("unsupported loader type: {raw}"))
                })?;
                Some((uid_to_loader_slug(uid), uid))
            }
            None => None,
        };

        let fp = format!(
            "loaders:{mc}:{}:{release_only}",
            normalized_loader.map(|(s, _)| s).unwrap_or("all")
        );

        let (gen_info, offset, pinned_rev) = match cursor {
            Some(raw) => {
                let tok = decode_cursor(raw)?;
                if tok.fp != fp {
                    return Err(CatalogError::BadRequest(
                        "cursor does not match query filters".into(),
                    ));
                }
                let g = self
                    .metadata
                    .open_generation(tok.gen)
                    .map_err(map_meta_err)?;
                (g, tok.offset, tok.rev)
            }
            None => (
                self.metadata.active_generation().map_err(map_meta_err)?,
                0,
                None,
            ),
        };

        let store = self.metadata.store();
        let mc_release = store
            .find_release(gen_info.id, UID_MINECRAFT, mc)
            .map_err(map_meta_err)?
            .ok_or_else(|| CatalogError::McNotFound(mc.to_string()))?;

        let include_forge = normalized_loader.is_none()
            || normalized_loader.is_some_and(|(_, u)| u == UID_FORGE);
        let include_neoforge = normalized_loader.is_none()
            || normalized_loader.is_some_and(|(_, u)| u == UID_NEOFORGE);
        let include_fabric = normalized_loader.is_none()
            || normalized_loader.is_some_and(|(_, u)| u == UID_FABRIC_LOADER);

        let mut candidates: Vec<LoaderItem> = Vec::new();
        let mut answer_rev: Option<i64> = None;
        let mut fabric_answer_status: Option<String> = None;
        let mut fabric_cutoff_utc: Option<String> = None;
        let mut excluded_missing_time_count: usize = 0;
        let mut excluded_before_cutoff_count: usize = 0;

        // 1. Forge / NeoForge: strict `equals net.minecraft == mc`
        if include_forge || include_neoforge {
            let mut raw_rels = Vec::new();
            if include_forge {
                raw_rels.extend(
                    store
                        .find_releases_requiring_equals(gen_info.id, Some(UID_FORGE), UID_MINECRAFT, mc)
                        .map_err(map_meta_err)?,
                );
            }
            if include_neoforge {
                raw_rels.extend(
                    store
                        .find_releases_requiring_equals(
                            gen_info.id,
                            Some(UID_NEOFORGE),
                            UID_MINECRAFT,
                            mc,
                        )
                        .map_err(map_meta_err)?,
                );
            }
            let rel_ids: Vec<i64> = raw_rels.iter().map(|r| r.id).collect();
            let assets_map = store
                .release_assets_map(gen_info.id, &rel_ids)
                .map_err(map_meta_err)?;

            for rel in raw_rels {
                let cls = classify_release(
                    &rel.component_uid,
                    &rel.version,
                    rel.raw_type.as_deref(),
                    rel.official_stable,
                );
                if release_only && !cls.is_release_only_eligible() {
                    continue;
                }
                let has_installer = assets_map.get(&rel.id).is_some_and(|list| {
                    list.iter()
                        .any(|a| a.purpose == "installer" && a.url.is_some())
                });
                candidates.push(LoaderItem {
                    loader: uid_to_loader_slug(&rel.component_uid).to_string(),
                    version: rel.version,
                    release_time: rel
                        .release_time_utc
                        .map(format_utc_rfc3339)
                        .or(rel.release_time_raw),
                    release_time_utc: rel.release_time_utc,
                    raw_type: rel.raw_type,
                    official_stable: rel.official_stable,
                    recommended: rel.recommended,
                    channel: cls.channel,
                    nonstandard: cls.nonstandard,
                    reason: cls.reason,
                    installable: has_installer,
                    uninstallable_reason: (!has_installer)
                        .then(|| "官方元数据未提供受支持的 installer 构件".to_string()),
                });
            }
        }

        // 2. Fabric: official `/v2/versions/loader/{mc}` + strict > (mc_release_time + 120h)
        if include_fabric {
            let mc_time_utc = match mc_release.release_time_utc {
                Some(ts) => ts,
                None => {
                    if normalized_loader.is_some_and(|(_, u)| u == UID_FABRIC_LOADER) {
                        return Err(CatalogError::McReleaseTimeUnknown(mc.to_string()));
                    }
                    // When listing all loaders combined, skip Fabric if MC release time is unknown
                    // rather than failing Forge/NeoForge queries.
                    0
                }
            };

            if mc_release.release_time_utc.is_some() {
                let cutoff_ts = mc_time_utc + FABRIC_DELAY_SECS;
                fabric_cutoff_utc = Some(format_utc_rfc3339(cutoff_ts));

                let answer = self
                    .metadata
                    .get_or_fetch_fabric_mc_loaders(mc)
                    .await
                    .map_err(map_meta_err)?;
                if let Some(prev_rev) = pinned_rev {
                    if prev_rev != answer.answer_rev {
                        return Err(CatalogError::GenerationExpired(gen_info.id));
                    }
                }
                answer_rev = Some(answer.answer_rev);
                fabric_answer_status = Some(answer.status.clone());

                let listed_versions: HashSet<String> = answer
                    .payload_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                    .and_then(|v| v.get("loaders").and_then(|l| l.as_array()).cloned())
                    .map(|arr| {
                        arr.into_iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();

                let local_loaders: HashMap<String, ReleaseRecord> = store
                    .list_releases_by_component(gen_info.id, UID_FABRIC_LOADER)
                    .map_err(map_meta_err)?
                    .into_iter()
                    .map(|r| (r.version.clone(), r))
                    .collect();

                let has_any_stable_installer = self
                    .select_fabric_installers(gen_info.id, None)
                    .map(|v| !v.is_empty())
                    .unwrap_or(false);

                for ver in listed_versions {
                    let Some(rel) = local_loaders.get(&ver) else {
                        // Upstream listed a loader not yet present with full identity locally.
                        excluded_missing_time_count += 1;
                        continue;
                    };
                    let Some(loader_time_utc) = rel.release_time_utc else {
                        excluded_missing_time_count += 1;
                        continue;
                    };
                    // STRICT inequality: loader_release_time_utc > mc_release_time_utc + 120h.
                    if loader_time_utc <= cutoff_ts {
                        excluded_before_cutoff_count += 1;
                        continue;
                    }
                    let cls = classify_release(
                        UID_FABRIC_LOADER,
                        &rel.version,
                        rel.raw_type.as_deref(),
                        rel.official_stable,
                    );
                    if release_only && !cls.is_release_only_eligible() {
                        continue;
                    }
                    candidates.push(LoaderItem {
                        loader: "fabric".into(),
                        version: rel.version.clone(),
                        release_time: rel
                            .release_time_utc
                            .map(format_utc_rfc3339)
                            .or_else(|| rel.release_time_raw.clone()),
                        release_time_utc: rel.release_time_utc,
                        raw_type: rel.raw_type.clone(),
                        official_stable: rel.official_stable,
                        recommended: rel.recommended,
                        channel: cls.channel,
                        nonstandard: cls.nonstandard,
                        reason: cls.reason,
                        installable: has_any_stable_installer,
                        uninstallable_reason: (!has_any_stable_installer)
                            .then(|| "本地目录中无可用的稳定版 Fabric installer".to_string()),
                    });
                }
            }
        }

        // Deterministic sort: release_time DESC NULLS LAST, loader ASC, numeric version DESC, raw version DESC.
        candidates.sort_by(|a, b| {
            sort_time_then_loader_version(
                a.release_time_utc,
                &a.loader,
                &a.version,
                b.release_time_utc,
                &b.loader,
                &b.version,
            )
        });

        let total = candidates.len();
        let page_slice: Vec<LoaderItem> = candidates.into_iter().skip(offset).take(limit).collect();
        let next_cursor = if offset + page_slice.len() < total {
            Some(encode_cursor(&CursorToken {
                gen: gen_info.id,
                rev: answer_rev,
                fp,
                offset: offset + page_slice.len(),
            }))
        } else {
            None
        };

        Ok(LoadersPage {
            generation: gen_info.id,
            answer_rev,
            total,
            items: page_slice,
            next_cursor,
            meta: LoadersMeta {
                mc_version: mc.to_string(),
                mc_release_time: mc_release
                    .release_time_utc
                    .map(format_utc_rfc3339)
                    .or(mc_release.release_time_raw),
                fabric_cutoff_utc,
                fabric_delay_hours: 120,
                excluded_missing_time_count,
                excluded_before_cutoff_count,
                fabric_answer_status,
                mc_policy: policy::evaluate_mc_version(mc),
            },
        })
    }

    /// Unified Java requirement resolution:
    /// 1. Prefer verified Mojang `javaVersion.majorVersion` from local catalog.
    /// 2. If `detail_status == "pending"` (Plan A non-release), trigger single-version on-demand backfill.
    /// 3. ONLY fall back to `DefaultJvmRuleEngine` when Mojang detail was verified (`ok`/`no_server`)
    ///    and genuinely did not declare `javaVersion`. Never silently fall back on missing/unreachable metadata!
    pub async fn resolve_java(
        &self,
        mc_version: &str,
        loader: Option<ModLoaderType>,
    ) -> Result<JavaResolution, CatalogError> {
        let gen = self.metadata.active_generation().map_err(map_meta_err)?;
        let store = self.metadata.store();
        if store
            .find_release(gen.id, UID_MINECRAFT, mc_version)
            .map_err(map_meta_err)?
            .is_none()
        {
            return Err(CatalogError::McNotFound(mc_version.to_string()));
        }

        let detail_opt = self
            .metadata
            .ensure_mc_detail(gen.id, mc_version)
            .await
            .map_err(map_meta_err)?;

        let Some((detail, _)) = detail_opt else {
            return Err(CatalogError::Unavailable(format!(
                "Mojang detail record missing for Minecraft {mc_version}"
            )));
        };

        if let Some(major) = detail.java_major {
            return Ok(JavaResolution {
                mc_version: mc_version.to_string(),
                java_major: major,
                source: "mojang",
            });
        }

        if matches!(detail.detail_status.as_str(), "ok" | "no_server") {
            if let Ok(req) = DefaultJvmRuleEngine::new().resolve_requirement(mc_version, loader) {
                if (8..=100).contains(&req.recommended_major) {
                    return Ok(JavaResolution {
                        mc_version: mc_version.to_string(),
                        java_major: req.recommended_major,
                        source: "rule_fallback",
                    });
                }
            }
            return Err(CatalogError::BadRequest(format!(
                "java_requirement_unknown for Minecraft {mc_version}"
            )));
        }

        Err(CatalogError::Unavailable(format!(
            "Mojang detail unavailable for Minecraft {mc_version} (status={})",
            detail.detail_status
        )))
    }

    /// Re-verify an interactive `POST /api/installations/base` selection against the active catalog.
    /// Returns `SelectionStale` (HTTP 409) if the chosen MC/Loader is no longer selectable.
    pub async fn validate_base_selection(
        &self,
        mc_version: &str,
        loader: Option<ModLoaderType>,
        loader_version: Option<&str>,
    ) -> Result<(), CatalogError> {
        let gen = self.metadata.active_generation().map_err(map_meta_err)?;
        let store = self.metadata.store();
        let Some(_mc_rel) = store
            .find_release(gen.id, UID_MINECRAFT, mc_version)
            .map_err(map_meta_err)?
        else {
            return Err(CatalogError::SelectionStale(format!(
                "Minecraft {mc_version} 不在当前版本目录中，请刷新列表"
            )));
        };

        let Some(loader_kind) = loader else {
            // Vanilla: verify Mojang detail has a server jar.
            if let Ok(Some((detail, asset))) = self.metadata.ensure_mc_detail(gen.id, mc_version).await {
                if detail.detail_status == "no_server" || (detail.detail_status == "ok" && asset.is_none()) {
                    return Err(CatalogError::SelectionStale(format!(
                        "Minecraft {mc_version} 没有官方服务端 JAR，无法作为原版服务端安装"
                    )));
                }
            }
            return Ok(());
        };

        let loader_ver = loader_version.unwrap_or("").trim();
        if loader_ver.is_empty() {
            return Err(CatalogError::BadRequest("loader_version is required".into()));
        }
        let slug = match loader_kind {
            ModLoaderType::Forge => "forge",
            ModLoaderType::NeoForge => "neoforge",
            ModLoaderType::Fabric => "fabric",
            ModLoaderType::Quilt => return Ok(()),
        };

        // Check with `release_only=false` so explicitly toggled preview selections stay valid,
        // while still strictly enforcing MC `equals`, `installable`, and Fabric 120h cutoff!
        let page = self
            .list_loaders(mc_version, Some(slug), false, Some(MAX_PAGE_LIMIT), None)
            .await
            .map_err(|e| match e {
                CatalogError::McNotFound(_) | CatalogError::McReleaseTimeUnknown(_) => {
                    CatalogError::SelectionStale(e.to_string())
                }
                other => other,
            })?;

        // Check across all items if there were more than 200.
        let mut found = page.items.into_iter().find(|it| it.version == loader_ver);
        let mut cursor = page.next_cursor;
        while found.is_none() {
            let Some(c) = cursor else { break };
            let next = self
                .list_loaders(mc_version, Some(slug), false, Some(MAX_PAGE_LIMIT), Some(&c))
                .await?;
            found = next.items.into_iter().find(|it| it.version == loader_ver);
            cursor = next.next_cursor;
        }

        match found {
            Some(item) if item.installable => Ok(()),
            Some(item) => Err(CatalogError::SelectionStale(format!(
                "{slug} {loader_ver} 当前不可安装：{}",
                item.uninstallable_reason
                    .unwrap_or_else(|| "缺少安装器构件".into())
            ))),
            None => Err(CatalogError::SelectionStale(format!(
                "{slug} {loader_ver} 在当前目录中已不再匹配 Minecraft {mc_version}，请刷新版本列表"
            ))),
        }
    }

    /// All supported canonical Minecraft releases (`>= 1.20.2` and `26.x+`) from
    /// the active local catalog, ordered newest-first for Bridge Validation Lab.
    pub fn list_supported_minecraft_for_validation(&self) -> Result<Vec<String>, CatalogError> {
        let gen = self.metadata.active_generation().map_err(map_meta_err)?;
        let store = self.metadata.store();
        let releases = store
            .list_releases_by_component(gen.id, UID_MINECRAFT)
            .map_err(map_meta_err)?;
        let mut versions: Vec<String> = releases
            .into_iter()
            .filter(|rel| {
                let cls = classify_release(
                    UID_MINECRAFT,
                    &rel.version,
                    rel.raw_type.as_deref(),
                    rel.official_stable,
                );
                cls.is_release_only_eligible() && policy::is_validation_mc_supported(&rel.version)
            })
            .map(|rel| rel.version)
            .collect();
        versions.sort_by(|a, b| policy::compare_mc_desc(a, b));
        versions.dedup();
        Ok(versions)
    }

    /// Loader builds for **Bridge Validation Lab**, strictly aligned with the
    /// application-layer catalog rules (`>= 1.20.2` / `26.x+`, `release_only=true`,
    /// MC exact dependency, Fabric 120-hour cutoff, and `installable == true`) so
    /// the validation tree matches exactly what users can select and install.
    pub async fn list_loader_builds_for_validation(
        &self,
        mc_version: &str,
        loader: &str,
    ) -> Result<Vec<String>, CatalogError> {
        if !policy::is_validation_mc_supported(mc_version) {
            return Err(CatalogError::BadRequest(format!(
                "unsupported_mc_version: Minecraft {mc_version} is below minimum supported version {}",
                policy::MIN_SUPPORTED_MC_VERSION
            )));
        }
        let mut builds = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = self
                .list_loaders(
                    mc_version,
                    Some(loader),
                    true,
                    Some(MAX_PAGE_LIMIT),
                    cursor.as_deref(),
                )
                .await?;
            for item in page.items {
                if item.installable {
                    builds.push(item.version);
                }
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        Ok(builds)
    }

    /// Zero-network local catalog filter for Bridge Validation target trees.
    /// Returns a parallel `Vec<bool>` indicating whether each `(mc, loader, build)`
    /// satisfies the active catalog's application-layer constraints (centralized
    /// MC `>= 1.20.2` / `26.x+` policy, standard release, MC exact dependency for
    /// Forge/NeoForge, Fabric 120h cutoff + cached upstream list when present, and
    /// `installable`).
    pub fn filter_validation_targets(
        &self,
        targets: &[(String, String, String)],
    ) -> Result<Vec<bool>, CatalogError> {
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let gen = self.metadata.active_generation().map_err(map_meta_err)?;
        let store = self.metadata.store();

        let has_fabric = targets.iter().any(|(_, l, _)| l == "fabric");
        let fabric_loaders: HashMap<String, ReleaseRecord> = if has_fabric {
            store
                .list_releases_by_component(gen.id, UID_FABRIC_LOADER)
                .map_err(map_meta_err)?
                .into_iter()
                .map(|r| (r.version.clone(), r))
                .collect()
        } else {
            HashMap::new()
        };
        let has_any_stable_installer = if has_fabric {
            self.select_fabric_installers(gen.id, None)
                .map(|v| !v.is_empty())
                .unwrap_or(false)
        } else {
            false
        };

        // Cache allowed build sets per `(mc, loader)` pair.
        let mut allowed_cache: HashMap<(String, String), HashSet<String>> = HashMap::new();
        let mut results = Vec::with_capacity(targets.len());

        for (mc, loader, build) in targets {
            if !policy::is_validation_mc_supported(mc) {
                results.push(false);
                continue;
            }
            let key = (mc.clone(), loader.clone());
            let allowed = if let Some(set) = allowed_cache.get(&key) {
                set
            } else {
                let mut set = HashSet::new();
                match loader_slug_to_uid(loader) {
                    Some(uid @ (UID_FORGE | UID_NEOFORGE)) => {
                        if let Ok(rels) = store.find_releases_requiring_equals(
                            gen.id,
                            Some(uid),
                            UID_MINECRAFT,
                            mc,
                        ) {
                            let rel_ids: Vec<i64> = rels.iter().map(|r| r.id).collect();
                            if let Ok(assets_map) = store.release_assets_map(gen.id, &rel_ids) {
                                for rel in rels {
                                    let cls = classify_release(
                                        &rel.component_uid,
                                        &rel.version,
                                        rel.raw_type.as_deref(),
                                        rel.official_stable,
                                    );
                                    if !cls.is_release_only_eligible() {
                                        continue;
                                    }
                                    let has_installer = assets_map.get(&rel.id).is_some_and(|list| {
                                        list.iter()
                                            .any(|a| a.purpose == "installer" && a.url.is_some())
                                    });
                                    if has_installer {
                                        set.insert(rel.version);
                                    }
                                }
                            }
                        }
                    }
                    Some(UID_FABRIC_LOADER) if has_any_stable_installer => {
                        if let Ok(Some(mc_rel)) = store.find_release(gen.id, UID_MINECRAFT, mc) {
                            if let Some(mc_time_utc) = mc_rel.release_time_utc {
                                let cutoff_ts = mc_time_utc + FABRIC_DELAY_SECS;
                                let cached_listed: Option<HashSet<String>> = store
                                    .get_provider_answer(
                                        crate::server_metadata::PROVIDER_FABRIC,
                                        crate::server_metadata::QUERY_FABRIC_MC_LOADERS,
                                        mc,
                                    )
                                    .ok()
                                    .flatten()
                                    .filter(|a| {
                                        matches!(
                                            a.status.as_str(),
                                            "listed" | "empty_or_unsupported"
                                        )
                                    })
                                    .and_then(|a| a.payload_json)
                                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                                    .and_then(|v| {
                                        v.get("loaders").and_then(|l| l.as_array()).cloned()
                                    })
                                    .map(|arr| {
                                        arr.into_iter()
                                            .filter_map(|x| x.as_str().map(str::to_owned))
                                            .collect()
                                    });

                                for (ver, rel) in &fabric_loaders {
                                    if let Some(ref listed) = cached_listed {
                                        if !listed.contains(ver) {
                                            continue;
                                        }
                                    }
                                    let Some(loader_time_utc) = rel.release_time_utc else {
                                        continue;
                                    };
                                    if loader_time_utc <= cutoff_ts {
                                        continue;
                                    }
                                    let cls = classify_release(
                                        UID_FABRIC_LOADER,
                                        &rel.version,
                                        rel.raw_type.as_deref(),
                                        rel.official_stable,
                                    );
                                    if cls.is_release_only_eligible() {
                                        set.insert(rel.version.clone());
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
                allowed_cache.entry(key).or_insert(set)
            };
            results.push(allowed.contains(build));
        }

        Ok(results)
    }

    /// Resolve official vanilla server.jar asset from the active catalog.
    pub async fn resolve_vanilla_server_asset(
        &self,
        mc_version: &str,
    ) -> Result<AssetRecord, CatalogError> {
        let gen = self.metadata.active_generation().map_err(map_meta_err)?;
        let Some((detail, asset)) = self
            .metadata
            .ensure_mc_detail(gen.id, mc_version)
            .await
            .map_err(map_meta_err)?
        else {
            return Err(CatalogError::McNotFound(mc_version.to_string()));
        };
        asset.ok_or_else(|| {
            CatalogError::Unavailable(format!(
                "No official server.jar for MC {mc_version} (status={}, reason={:?})",
                detail.detail_status, detail.missing_reason
            ))
        })
    }

    /// Resolve official Forge or NeoForge installer asset from the active catalog.
    pub fn resolve_loader_installer_asset(
        &self,
        loader: ModLoaderType,
        loader_version: &str,
    ) -> Result<AssetRecord, CatalogError> {
        let uid = match loader {
            ModLoaderType::Forge => UID_FORGE,
            ModLoaderType::NeoForge => UID_NEOFORGE,
            _ => {
                return Err(CatalogError::BadRequest(
                    "only Forge/NeoForge use single installer asset lookup".into(),
                ))
            }
        };
        let gen = self.metadata.active_generation().map_err(map_meta_err)?;
        let store = self.metadata.store();
        let rel = store
            .find_release(gen.id, uid, loader_version)
            .map_err(map_meta_err)?
            .ok_or_else(|| {
                CatalogError::Unavailable(format!(
                    "{uid} {loader_version} not found in active catalog"
                ))
            })?;
        let assets = store.release_assets(rel.id).map_err(map_meta_err)?;
        assets
            .into_iter()
            .find(|a| a.purpose == "installer" && a.url.is_some())
            .ok_or_else(|| {
                CatalogError::Unavailable(format!(
                    "no official installer asset recorded for {uid} {loader_version}"
                ))
            })
    }

    /// Return candidate Fabric installers ordered from newest stable to oldest stable
    /// (numeric segment ordering: `1.10` before `1.9`).
    /// When `pinned` is `Some(ver)` (and not `"auto"`), returns ONLY that exact pinned installer.
    pub fn select_fabric_installers(
        &self,
        generation_id: i64,
        pinned: Option<&str>,
    ) -> Result<Vec<FabricInstallerCandidate>, CatalogError> {
        let store = self.metadata.store();
        let rels = store
            .list_releases_by_component(generation_id, UID_FABRIC_INSTALLER)
            .map_err(map_meta_err)?;
        let rel_ids: Vec<i64> = rels.iter().map(|r| r.id).collect();
        let assets_map = store
            .release_assets_map(generation_id, &rel_ids)
            .map_err(map_meta_err)?;

        let pinned_ver = pinned
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"));

        let mut candidates = Vec::new();
        for rel in rels {
            if let Some(pin) = pinned_ver {
                if rel.version != pin {
                    continue;
                }
            } else {
                // Fabric Meta marks only the single newest installer as `stable: true`
                // and marks all historical stable releases as `stable: false`.
                // Filter out prerelease/nonstandard versions instead so limited downgrade
                // still has valid historical release installers available.
                if !is_standard_numeric_version(&rel.version)
                    || has_prerelease_marker(&rel.version)
                {
                    continue;
                }
            }
            let asset = assets_map
                .get(&rel.id)
                .and_then(|list| list.iter().find(|a| a.purpose == "installer"));
            let Some(url) = asset.and_then(|a| a.url.clone()) else {
                continue;
            };
            let sha256 = asset.and_then(|a| {
                (a.hash_algo.as_deref() == Some("sha256"))
                    .then(|| a.hash_value.clone())
                    .flatten()
            });
            candidates.push(FabricInstallerCandidate {
                version: rel.version,
                stable: rel.official_stable.unwrap_or(false),
                url,
                sha256,
            });
        }

        candidates.sort_by(|a, b| {
            b.stable
                .cmp(&a.stable)
                .then_with(|| compare_version_desc(&a.version, &b.version))
        });
        Ok(candidates)
    }

    /// Expose classification for unit tests or admin inspection.
    pub fn classify(
        component_uid: &str,
        version: &str,
        raw_type: Option<&str>,
        official_stable: Option<bool>,
    ) -> Classification {
        classify_release(component_uid, version, raw_type, official_stable)
    }
}

fn validate_limit(limit: Option<usize>) -> Result<usize, CatalogError> {
    let val = limit.unwrap_or(DEFAULT_PAGE_LIMIT);
    if !(1..=MAX_PAGE_LIMIT).contains(&val) {
        return Err(CatalogError::BadRequest(format!(
            "limit must be between 1 and {MAX_PAGE_LIMIT}"
        )));
    }
    Ok(val)
}

fn map_meta_err(e: MetadataError) -> CatalogError {
    match e {
        MetadataError::GenerationExpired(id) => CatalogError::GenerationExpired(id),
        other => CatalogError::Unavailable(other.to_string()),
    }
}

/// `release_time_utc DESC NULLS LAST`, then numeric version DESC.
fn sort_time_then_version(
    ta: Option<i64>,
    va: &str,
    tb: Option<i64>,
    vb: &str,
) -> Ordering {
    match (ta, tb) {
        (Some(a), Some(b)) => b.cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
    .then_with(|| compare_version_desc(va, vb))
}

fn sort_time_then_loader_version(
    ta: Option<i64>,
    la: &str,
    va: &str,
    tb: Option<i64>,
    lb: &str,
    vb: &str,
) -> Ordering {
    match (ta, tb) {
        (Some(a), Some(b)) => b.cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
    .then_with(|| la.cmp(lb))
    .then_with(|| compare_version_desc(va, vb))
}
