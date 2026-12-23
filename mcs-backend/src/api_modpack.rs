//! 整合包与 Loader 版本实时拉取接口
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::config::InMemoryConfigStore;
use crate::fetcher::client::UnifiedArtifactFetcher;
use crate::fetcher::traits::ArtifactFetcher;
use crate::jvm::{DefaultJvmRuleEngine, JvmRuleEngine};
use crate::modpack::{
    ModLoaderType, ModpackProvider, ModpackSearchQuery, ModpackSortBy,
};

use crate::fetcher::sources;

/// Response-size guards so a hostile or broken upstream cannot exhaust memory.
const MAX_MANIFEST_BYTES: usize = 8 * 1024 * 1024;
const MAX_VERSION_PACKAGE_BYTES: usize = 1024 * 1024;

/// Upper bound on cached successful Java lookups. Small and fixed so repeated
/// UI polls do not re-hit Mojang while memory stays bounded.
const JAVA_CACHE_CAPACITY: usize = 256;

/// Bounded in-process cache of resolved Java requirements keyed by MC version id.
#[derive(Clone, Default)]
pub struct JavaRequirementCache {
    inner: Arc<Mutex<HashMap<String, Value>>>,
}

impl JavaRequirementCache {
    fn get(&self, key: &str) -> Option<Value> {
        self.inner.lock().ok().and_then(|map| map.get(key).cloned())
    }

    fn insert(&self, key: String, value: Value) {
        if let Ok(mut map) = self.inner.lock() {
            if map.len() >= JAVA_CACHE_CAPACITY && !map.contains_key(&key) {
                map.clear();
            }
            map.insert(key, value);
        }
    }
}

#[derive(Clone)]
pub struct ModpackApiState {
    pub fetcher: Arc<UnifiedArtifactFetcher>,
    pub http_client: reqwest::Client,
    pub java_cache: JavaRequirementCache,
    pub server_versions: Option<Arc<crate::server_versions::ServerVersionCatalogService>>,
}

impl Default for ModpackApiState {
    fn default() -> Self { Self::new(Arc::new(InMemoryConfigStore::new())) }
}

impl ModpackApiState {
    pub fn new(config_store: Arc<dyn crate::config::ConfigStore>) -> Self {
        let fetcher = Arc::new(UnifiedArtifactFetcher::new(config_store, None));
        let http_client = reqwest::Client::builder()
            .redirect(sources::metadata_redirects())
            .timeout(std::time::Duration::from_secs(30))
            .user_agent(sources::UA.1)
            .build()
            .expect("modpack HTTP client");
        Self {
            fetcher,
            http_client,
            java_cache: JavaRequirementCache::default(),
            server_versions: None,
        }
    }

    pub fn with_server_versions(
        mut self,
        server_versions: Arc<crate::server_versions::ServerVersionCatalogService>,
    ) -> Self {
        self.server_versions = Some(server_versions);
        self
    }

    async fn get(&self, url: &str) -> reqwest::RequestBuilder {
        let store = Some(self.fetcher.store());
        self.http_client.get(url)
            .header(reqwest::header::USER_AGENT, sources::UA.read(store).await)
            .timeout(sources::api_timeout(store).await)
    }

    async fn base(&self, source: sources::Source) -> String {
        source.base(Some(self.fetcher.store())).await
    }
}

pub fn router(state: ModpackApiState) -> Router {
    Router::new()
        .route("/api/modpacks/search", get(search_modpacks_handler))
        .route("/api/modpacks/:provider/:id", get(get_modpack_detail_handler))
        .route("/api/loaders/:loader/:mc_version", get(get_loader_versions_handler))
        .route("/api/mc/versions", get(get_mc_versions_handler))
        .route("/api/mc/versions/:id/java", get(get_mc_java_handler))
        .route("/api/modpacks/:provider/:id/versions", get(get_modpack_versions_handler))
        .route("/api/modpacks/:provider/:id/changelog/:version_id", get(get_modpack_changelog_handler))
        .route("/api/modpacks/:provider/:id/dependencies/:version_id", get(metadata::dependencies_handler))
        .route("/api/modpacks/:provider/:id/metadata/:version_id", get(metadata::handler))
        .with_state(state)
}

#[derive(Debug, Deserialize)]
pub struct SearchParams {
    pub query: Option<String>,
    pub provider: Option<String>,
    pub game_version: Option<String>,
    pub loader: Option<String>,
    pub sort_by: Option<String>,
    pub category: Option<String>,
    pub offset: Option<u32>,
    pub limit: Option<u32>,
}

async fn search_modpacks_handler(
    State(state): State<ModpackApiState>,
    Query(params): Query<SearchParams>,
) -> Response {
    let provider = match params.provider.as_deref() {
        Some("curseforge") => Some(ModpackProvider::CurseForge),
        Some("modrinth") => Some(ModpackProvider::Modrinth),
        Some("local") => Some(ModpackProvider::Local),
        _ => Some(ModpackProvider::CurseForge),
    };

    let loader = match params.loader.as_deref() {
        Some("neoforge") => Some(ModLoaderType::NeoForge),
        Some("forge") => Some(ModLoaderType::Forge),
        Some("fabric") => Some(ModLoaderType::Fabric),
        Some("quilt") => Some(ModLoaderType::Quilt),
        _ => None,
    };

    let sort_by = match params.sort_by.as_deref() {
        Some("downloads") => ModpackSortBy::Downloads,
        Some("updated") => ModpackSortBy::Updated,
        Some("newest") => ModpackSortBy::Newest,
        _ => ModpackSortBy::Relevance,
    };

    let query = ModpackSearchQuery {
        keyword: params.query.filter(|s| !s.trim().is_empty()),
        provider,
        game_version: params.game_version.filter(|s| !s.trim().is_empty() && s != "all"),
        loader,
        sort_by,
        category: params.category.filter(|s| !s.trim().is_empty()),
        offset: params.offset.unwrap_or(0),
        limit: params.limit.unwrap_or(20).min(50),
    };

    match state.fetcher.search_modpacks(&query).await {
        Ok(result) => Json(result).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "error": "fetcher_error",
                "message": e.to_string(),
            })),
        )
            .into_response(),
    }
}

async fn get_modpack_detail_handler(
    State(state): State<ModpackApiState>,
    Path((provider_str, raw_id)): Path<(String, String)>,
) -> Response {
    let provider = match provider_str.to_lowercase().replace('_', "").as_str() {
        "curseforge" => ModpackProvider::CurseForge,
        "modrinth" => ModpackProvider::Modrinth,
        "local" => ModpackProvider::Local,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "invalid_provider",
                    "message": format!("Unknown provider: {}", provider_str),
                })),
            )
                .into_response();
        }
    };

    match state.fetcher.get_modpack_detail(provider, &raw_id).await {
        Ok(detail) => Json(detail).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "error": "fetcher_error",
                "message": e.to_string(),
            })),
        )
            .into_response(),
    }
}

// A successful status line is not a successful metadata read. In particular,
// reqwest's total deadline can expire after headers arrive; never turn that
// failure into a successful empty list of loader versions.
fn loader_body_error(loader: &str, error: &reqwest::Error) -> Response {
    (StatusCode::BAD_GATEWAY, Json(json!({
        "error": "upstream_body_error", "loader": loader, "timeout": error.is_timeout()
    }))).into_response()
}

#[derive(Debug, Deserialize, Default)]
struct LegacyLoaderQuery {
    #[serde(default)]
    release_only: Option<bool>,
}

/// Shared official loader catalog used by both the installer UI and legacy callers.
async fn get_loader_versions_handler(
    State(state): State<ModpackApiState>,
    Path((loader, mc)): Path<(String, String)>,
    Query(query): Query<LegacyLoaderQuery>,
) -> Response {
    let loader_norm = loader.to_ascii_lowercase();
    if let Some(svc) = &state.server_versions {
        if svc.feature_flags().await.use_local_catalog {
            // Preserve legacy behavior: omitted release_only includes preview builds,
            // while MC exact dependency and Fabric 120h cutoff are enforced by the same service.
            let release_only = query.release_only.unwrap_or(false);
            let mut builds = Vec::new();
            let mut cursor: Option<String> = None;
            loop {
                match svc
                    .list_loaders(&mc, Some(&loader_norm), release_only, Some(200), cursor.as_deref())
                    .await
                {
                    Ok(page) => {
                        for item in page.items {
                            if item.installable {
                                builds.push(item.version);
                            }
                        }
                        cursor = page.next_cursor;
                        if cursor.is_none() {
                            return Json(builds).into_response();
                        }
                    }
                    Err(crate::server_versions::CatalogError::BadRequest(msg)) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error": "unsupported_loader", "loader": loader_norm, "message": msg})),
                        )
                            .into_response();
                    }
                    Err(crate::server_versions::CatalogError::McNotFound(m)) => {
                        return (
                            StatusCode::NOT_FOUND,
                            Json(json!({"error": "mc_version_not_found", "mc_version": m})),
                        )
                            .into_response();
                    }
                    Err(crate::server_versions::CatalogError::McReleaseTimeUnknown(m)) => {
                        return (
                            StatusCode::UNPROCESSABLE_ENTITY,
                            Json(json!({"error": "mc_release_time_unknown", "mc_version": m})),
                        )
                            .into_response();
                    }
                    Err(e) => {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({"error": "catalog_unavailable", "message": e.to_string()})),
                        )
                            .into_response();
                    }
                }
            }
        }
    }
    match state.loader_builds(&loader_norm, &mc).await {
        Ok(builds) => Json(builds).into_response(),
        Err(response) => response,
    }
}

impl ModpackApiState {
    pub(crate) async fn loader_builds(
        &self,
        loader: &str,
        mc: &str,
    ) -> Result<Vec<String>, Response> {
        let legacy = mc == "1.20.1";
        let url = match loader {
            "forge" => format!(
                "{}/net/minecraftforge/forge/maven-metadata.xml",
                self.base(sources::FORGE).await
            ),
            "fabric" => format!(
                "{}/versions/loader/{}",
                self.base(sources::FABRIC).await,
                mc
            ),
            "neoforge" => format!(
                "{}/net/neoforged/{}/maven-metadata.xml",
                self.base(sources::NEO).await,
                if legacy { "forge" } else { "neoforge" }
            ),
            _ => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error":"unsupported_loader","loader":loader})),
                )
                    .into_response())
            }
        };
        let upstream = || {
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error":"invalid_loader_metadata","loader":loader})),
            )
                .into_response()
        };
        let response = self.get(&url).await.send().await.map_err(|_| upstream())?;
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|n| n > MAX_MANIFEST_BYTES as u64)
        {
            return Err(upstream());
        }
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| loader_body_error(loader, &e))?;
            if bytes.len() + chunk.len() > MAX_MANIFEST_BYTES {
                return Err(upstream());
            }
            bytes.extend_from_slice(&chunk);
        }
        if loader == "fabric" {
            #[derive(Deserialize)]
            struct Entry {
                loader: Build,
            }
            #[derive(Deserialize)]
            struct Build {
                version: String,
            }
            let entries: Vec<Entry> = serde_json::from_slice(&bytes).map_err(|_| upstream())?;
            return Ok(entries
                .into_iter()
                .map(|entry| entry.loader.version)
                .collect());
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| upstream())?;
        if !text.contains("<metadata") || !text.contains("</metadata>") {
            return Err(upstream());
        }
        let forge_prefix = format!("{mc}-");
        let neo_prefix = crate::installer::loader::neoforge_release_prefix(mc);
        let mut builds = Vec::new();
        for part in text.split("<version>").skip(1) {
            let (raw, _) = part.split_once("</version>").ok_or_else(upstream)?;
            let build = match loader {
                "forge" => raw.strip_prefix(&forge_prefix),
                _ => {
                    let build = if legacy {
                        raw.strip_prefix("1.20.1-")
                    } else {
                        Some(raw)
                    };
                    build.filter(|v| {
                        neo_prefix.as_ref().is_some_and(|prefix| {
                            crate::installer::loader::neoforge_release_matches(prefix, v)
                        })
                    })
                }
            };
            if let Some(v) = build {
                builds.push(v.to_owned());
            }
        }
        builds.reverse();
        Ok(builds)
    }
}

#[derive(Debug, Deserialize, Default)]
struct McVersionsQuery {
    #[serde(default)]
    include_historical: Option<String>,
}

fn parse_include_historical(raw: Option<&str>) -> Result<bool, Box<Response>> {
    match raw.map(str::trim) {
        None | Some("") | Some("false") | Some("0") => Ok(false),
        Some("true") | Some("1") => Ok(true),
        Some(other) => Err(Box::new(
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "invalid_request",
                    "message": format!("invalid boolean value for include_historical: {other}"),
                })),
            )
                .into_response(),
        )),
    }
}

/// 实时从 Mojang 官方 LauncherMeta 或本地元数据目录获取正式发行版本
async fn get_mc_versions_handler(
    State(state): State<ModpackApiState>,
    Query(query): Query<McVersionsQuery>,
) -> Response {
    let include_historical = match parse_include_historical(query.include_historical.as_deref()) {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    let policy_summary = crate::server_versions::policy::summary();
    if let Some(svc) = &state.server_versions {
        if svc.feature_flags().await.use_local_catalog {
            let mut releases = Vec::new();
            let mut cursor: Option<String> = None;
            loop {
                match svc.list_minecraft(true, include_historical, Some(200), cursor.as_deref()) {
                    Ok(page) => {
                        let historical_count = page.historical_count;
                        for item in page.items {
                            releases.push(json!({
                                "id": item.version,
                                "type": item.raw_type.unwrap_or_else(|| "release".into()),
                                "url": item.mojang_detail_url.unwrap_or_default(),
                                "supported": item.supported,
                                "support_tier": item.support_tier,
                                "bridge_supported": item.bridge_supported,
                            }));
                        }
                        cursor = page.next_cursor;
                        if cursor.is_none() {
                            return Json(json!({
                                "versions": releases,
                                "policy": policy_summary,
                                "historical_count": historical_count,
                            }))
                            .into_response();
                        }
                    }
                    Err(e) => {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({ "error": "catalog_unavailable", "message": e.to_string() })),
                        )
                            .into_response();
                    }
                }
            }
        }
    }
    let url = sources::MOJANG.read(Some(state.fetcher.store())).await;
    match state.get(&url).await.send().await {
        Ok(resp) if resp.status().is_success() => {
            let data: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
            let mut releases = Vec::new();
            let mut historical_count = 0usize;
            if let Some(arr) = data.get("versions").and_then(|v| v.as_array()) {
                for v in arr {
                    if v.get("type").and_then(|t| t.as_str()) == Some("release") {
                        if let (Some(id), Some(url)) = (v.get("id").and_then(|i| i.as_str()), v.get("url").and_then(|u| u.as_str())) {
                            let eval = crate::server_versions::policy::evaluate_mc_version(id);
                            if !eval.supported {
                                historical_count += 1;
                                if !include_historical {
                                    continue;
                                }
                            }
                            releases.push(serde_json::json!({
                                "id": id,
                                "type": "release",
                                "url": url,
                                "supported": eval.supported,
                                "support_tier": eval.tier,
                                "bridge_supported": eval.bridge_supported,
                            }));
                        }
                    }
                }
            }
            Json(json!({
                "versions": releases,
                "policy": policy_summary,
                "historical_count": historical_count,
            }))
            .into_response()
        }
        _ => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": "mojang_manifest_failed" })),
        ).into_response(),
    }
}

/// Errors that must never be papered over with a guessed Java major.
enum JavaLookupError {
    /// The version id is not present in Mojang's manifest at all.
    UnknownVersion,
    /// The version exists but neither Mojang nor the built-in rules yield a value.
    UnknownRequirement,
    /// Mojang (manifest or per-version package) could not be read reliably.
    Upstream(String),
}

/// Read a JSON document while enforcing an upper bound on the number of body
/// bytes, so a broken upstream cannot exhaust memory. A non-success status or
/// oversized/malformed body is an explicit upstream error, never a fallback.
async fn fetch_json_bounded(
    state: &ModpackApiState,
    url: &str,
    max_bytes: usize,
) -> Result<Value, JavaLookupError> {
    let resp = state.get(url).await
        .send()
        .await
        .map_err(|e| JavaLookupError::Upstream(format!("request to {url} failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(JavaLookupError::Upstream(format!(
            "upstream {url} returned HTTP {}",
            resp.status().as_u16()
        )));
    }
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(JavaLookupError::Upstream(format!(
                "upstream {url} declared {} (limit {})",
                crate::foundation_cache::format_bytes(len),
                crate::foundation_cache::format_bytes(max_bytes as u64)
            )));
        }
    }
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|e| JavaLookupError::Upstream(format!("reading {url} failed: {e}")))?;
        if buf.len() + chunk.len() > max_bytes {
            return Err(JavaLookupError::Upstream(format!(
                "upstream {url} exceeded {}",
                crate::foundation_cache::format_bytes(max_bytes as u64)
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&buf)
        .map_err(|e| JavaLookupError::Upstream(format!("invalid JSON from {url}: {e}")))
}

/// Extract the Mojang-declared Java major, rejecting out-of-range values rather
/// than guessing. Mirrors the lookup in the import worker but is kept local to
/// avoid coupling the metadata router to the import module.
fn mojang_java_major_from_json(value: &Value) -> Option<u32> {
    let major = value
        .pointer("/javaVersion/majorVersion")
        .and_then(Value::as_u64)?;
    u32::try_from(major)
        .ok()
        .filter(|major| (8..=100).contains(major))
}

/// Resolve the Java requirement for one exact Minecraft version.
///
/// Mojang's `javaVersion.majorVersion` always wins. Only releases that predate
/// `javaVersion` fall back to the built-in rule engine, tagged `rule_fallback`.
/// If neither source yields a value the caller must surface a 404 — never invent
/// a number.
async fn resolve_java_requirement(
    state: &ModpackApiState,
    mc_version: &str,
    manifest_url: &str,
) -> Result<Value, JavaLookupError> {
    let manifest = fetch_json_bounded(
        state,
        manifest_url,
        MAX_MANIFEST_BYTES,
    )
    .await?;

    let entry = manifest
        .get("versions")
        .and_then(Value::as_array)
        .and_then(|versions| {
            versions
                .iter()
                .find(|v| v.get("id").and_then(Value::as_str) == Some(mc_version))
        })
        .ok_or(JavaLookupError::UnknownVersion)?;

    if let Some(url) = entry.get("url").and_then(Value::as_str) {
        let detail =
            fetch_json_bounded(state, url, MAX_VERSION_PACKAGE_BYTES).await?;
        if let Some(java_major) = mojang_java_major_from_json(&detail) {
            return Ok(json!({
                "mc_version": mc_version,
                "java_major": java_major,
                "source": "mojang",
            }));
        }
    }

    // Old releases without a Mojang `javaVersion`: fall back to the built-in
    // rule engine and label the answer so the frontend knows it is not official.
    if let Ok(requirement) = DefaultJvmRuleEngine::new().resolve_requirement(mc_version, None) {
        if (8..=100).contains(&requirement.recommended_major) {
            return Ok(json!({
                "mc_version": mc_version,
                "java_major": requirement.recommended_major,
                "source": "rule_fallback",
            }));
        }
    }

    Err(JavaLookupError::UnknownRequirement)
}

/// `GET /api/mc/versions/:id/java` — the official Java requirement for one MC
/// version, so the frontend can drive JVM selection without guessing.
async fn get_mc_java_handler(
    State(state): State<ModpackApiState>,
    Path(mc_version): Path<String>,
) -> Response {
    if let Some(svc) = &state.server_versions {
        if svc.feature_flags().await.use_local_catalog {
            return match svc.resolve_java(&mc_version, None).await {
                Ok(res) => Json(res).into_response(),
                Err(crate::server_versions::CatalogError::McNotFound(_)) => (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "error": "unknown_mc_version", "mc_version": mc_version })),
                )
                    .into_response(),
                Err(crate::server_versions::CatalogError::BadRequest(_)) => (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "error": "java_requirement_unknown" })),
                )
                    .into_response(),
                Err(e) => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": "catalog_unavailable", "message": e.to_string() })),
                )
                    .into_response(),
            };
        }
    }
    let manifest = sources::MOJANG.read(Some(state.fetcher.store())).await;
    let key = format!("{manifest}\n{mc_version}");
    if let Some(cached) = state.java_cache.get(&key) {
        return Json(cached).into_response();
    }

    match resolve_java_requirement(&state, &mc_version, &manifest).await {
        Ok(value) => {
            state.java_cache.insert(key, value.clone());
            Json(value).into_response()
        }
        Err(JavaLookupError::UnknownVersion) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "unknown_mc_version", "mc_version": mc_version })),
        )
            .into_response(),
        Err(JavaLookupError::UnknownRequirement) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "java_requirement_unknown" })),
        )
            .into_response(),
        Err(JavaLookupError::Upstream(message)) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": "upstream_error", "message": message })),
        )
            .into_response(),
    }
}

/// 获取指定整合包的所有可用版本列表
async fn get_modpack_versions_handler(
    State(state): State<ModpackApiState>,
    Path((provider_str, raw_id)): Path<(String, String)>,
) -> Response {
    let provider = match provider_str.to_lowercase().replace('_', "").as_str() {
        "curseforge" => ModpackProvider::CurseForge,
        "modrinth" => ModpackProvider::Modrinth,
        _ => return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_provider"}))).into_response(),
    };

    match state.fetcher.get_modpack_detail(provider, &raw_id).await {
        Ok(detail) => Json(detail.versions).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": "fetcher_error", "message": e.to_string() })),
        ).into_response(),
    }
}

/// 获取指定整合包版本的 Changelog
async fn get_modpack_changelog_handler(
    State(state): State<ModpackApiState>,
    Path((provider_str, raw_id, version_id)): Path<(String, String, String)>,
) -> Response {
    match provider_str.to_lowercase().replace('_', "").as_str() {
        "curseforge" => {
            let base_url = state.base(sources::CF).await;
            let api_key = state.fetcher.cf_key_for(&base_url).await
                .unwrap_or_default();
            let clean_mod_id = raw_id.trim_start_matches("curseforge:");
            let mod_id: u64 = match clean_mod_id.parse() {
                Ok(id) => id,
                Err(_) => return (StatusCode::BAD_REQUEST, Json(json!({"error":"invalid_mod_id"}))).into_response(),
            };
            let file_id: u64 = match version_id.parse() {
                Ok(id) => id,
                Err(_) => return (StatusCode::BAD_REQUEST, Json(json!({"error":"invalid_version_id"}))).into_response(),
            };

            match crate::fetcher::curseforge::CurseForgeArtifactFetcher::get_file_changelog(
                &state.http_client,
                &base_url,
                &api_key,
                mod_id,
                file_id,
            ).await {
                Ok(changelog) => Json(json!({ "changelog": changelog, "format": "html" })).into_response(),
                Err(e) => (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": "changelog_error", "message": e.to_string() })),
                ).into_response(),
            }
        }
        "modrinth" => {
            if version_id.is_empty() || version_id.len() > 128 || !version_id.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return (StatusCode::BAD_REQUEST, Json(json!({"error":"invalid_version_id"}))).into_response();
            }
            // Modrinth 的 version_id 是 base62 hash，直接请求 /v2/version/:id
            let url = format!("{}/version/{}", state.base(sources::MR).await, version_id);
            match state.get(&url).await.send().await {
                Ok(resp) if resp.status().is_success() => {
                    let data: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
                    let changelog = data.get("changelog").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    Json(json!({ "changelog": changelog, "format": "markdown" })).into_response()
                }
                _ => (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": "modrinth_version_failed" })),
                ).into_response(),
            }
        }
        _ => (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_provider"}))).into_response(),
    }
}

mod metadata;

#[cfg(test)]
mod api_modpack_tests;

/// Deterministic tests for the per-version Java requirement endpoint. A mock
/// Mojang manifest/package server stands in for the network so the assertions
/// never depend on live upstream data.
#[cfg(test)]
mod java_tests;
