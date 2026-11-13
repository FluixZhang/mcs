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

/// Official Mojang launcher version manifest. The per-version package JSON it
/// links to carries `javaVersion.majorVersion`, the authoritative Java
/// requirement, so the frontend never has to guess it.
pub const MOJANG_VERSION_MANIFEST: &str =
    "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json";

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
    /// Overridable so tests can point at a mock Mojang manifest.
    pub mojang_manifest_url: String,
    pub java_cache: JavaRequirementCache,
    /// Loader upstreams are overridable for deterministic HTTP contract tests.
    pub forge_metadata_url: String,
    pub neoforge_metadata_url: String,
    pub fabric_meta_base_url: String,
}

impl Default for ModpackApiState {
    fn default() -> Self {
        let config_store = Arc::new(InMemoryConfigStore::new());
        let fetcher = Arc::new(UnifiedArtifactFetcher::new(config_store, None));
        let http_client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) MCS-Backend/0.1.0")
            .build()
            .unwrap_or_default();
        Self {
            fetcher,
            http_client,
            mojang_manifest_url: MOJANG_VERSION_MANIFEST.to_string(),
            java_cache: JavaRequirementCache::default(),
            forge_metadata_url: "https://maven.minecraftforge.net/net/minecraftforge/forge/maven-metadata.xml".into(),
            neoforge_metadata_url: "https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml".into(),
            fabric_meta_base_url: "https://meta.fabricmc.net/v2".into(),
        }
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

/// 实时拉取 Forge / Fabric / NeoForge 官方适配的版本列表
async fn get_loader_versions_handler(
    State(state): State<ModpackApiState>,
    Path((loader_type, mc_version)): Path<(String, String)>,
) -> Response {
    let loader = loader_type.to_lowercase();
    match loader.as_str() {
        // 1. Forge 官方 Maven metadata (通过带 User-Agent 的请求避开 403)
        "forge" => {
            let url = &state.forge_metadata_url;
            match state.http_client.get(url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    let text = match resp.text().await {
                        Ok(text) => text,
                        Err(error) => return loader_body_error("forge", &error),
                    };
                    let prefix = format!("{}-", mc_version);
                    // 提取 XML 中的 <version>标签
                    let mut matched: Vec<String> = Vec::new();
                    for line in text.lines() {
                        let trimmed = line.trim();
                        if trimmed.starts_with("<version>") && trimmed.ends_with("</version>") {
                            let ver = &trimmed[9..trimmed.len() - 10];
                            if ver.starts_with(&prefix) {
                                // 截取去掉 mc_version- 前缀的干净构建版本
                                let clean = ver.trim_start_matches(&prefix).to_string();
                                matched.push(clean);
                            }
                        }
                    }
                    matched.reverse(); // 最新的排在最前面
                    Json(matched).into_response()
                }
                Ok(resp) => (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": "upstream_error", "status": resp.status().as_u16() })),
                ).into_response(),
                Err(e) => (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": "network_error", "message": e.to_string() })),
                ).into_response(),
            }
        }
        // 2. Fabric 官方 Meta API
        "fabric" => {
            let url = format!("{}/versions/loader/{}", state.fabric_meta_base_url.trim_end_matches('/'), mc_version);
            match state.http_client.get(&url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    let items: serde_json::Value = match resp.json().await {
                        Ok(items) => items,
                        Err(error) => return loader_body_error("fabric", &error),
                    };
                    let mut versions = Vec::new();
                    if let Some(arr) = items.as_array() {
                        for item in arr {
                            if let Some(v) = item.get("loader").and_then(|l| l.get("version")).and_then(|v| v.as_str()) {
                                versions.push(v.to_string());
                            }
                        }
                    }
                    Json(versions).into_response()
                }
                _ => (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": "fabric_meta_failed" })),
                ).into_response(),
            }
        }
        // 3. NeoForge 官方 Maven
        "neoforge" => {
            let url = &state.neoforge_metadata_url;
            match state.http_client.get(url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    let text = match resp.text().await {
                        Ok(text) => text,
                        Err(error) => return loader_body_error("neoforge", &error),
                    };
                    let parts: Vec<u32> = mc_version.split('.').filter_map(|p| p.parse().ok()).collect();
                    let major = parts.get(0).copied().unwrap_or(0);
                    let minor = parts.get(1).copied().unwrap_or(0);
                    let patch = parts.get(2).copied().unwrap_or(0);

                    let target_prefix = if major >= 26 {
                        format!("{}.{}.", major, minor)
                    } else if major == 1 {
                        if minor == 20 && patch == 1 {
                            "20.1.".to_string()
                        } else if minor >= 20 {
                            format!("{}.{}.", minor, patch)
                        } else {
                            String::new()
                        }
                    } else {
                        String::new()
                    };

                    let mut matched = Vec::new();
                    if !target_prefix.is_empty() {
                        for line in text.lines() {
                            let trimmed = line.trim();
                            if trimmed.starts_with("<version>") && trimmed.ends_with("</version>") {
                                let ver = &trimmed[9..trimmed.len() - 10];
                                if ver.starts_with(&target_prefix) || (minor == 20 && patch == 1 && ver.starts_with("47.1.")) {
                                    matched.push(ver.to_string());
                                }
                            }
                        }
                    }
                    matched.reverse();
                    Json(matched).into_response()
                }
                _ => (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": "neoforge_maven_failed" })),
                ).into_response(),
            }
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "unsupported_loader", "loader": loader_type })),
        ).into_response(),
    }
}

/// 实时从 Mojang 官方 LauncherMeta 拉取所有正式发行版本
async fn get_mc_versions_handler(
    State(state): State<ModpackApiState>,
) -> Response {
    let url = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
    match state.http_client.get(url).send().await {
        Ok(resp) if resp.status().is_success() => {
            let data: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
            let mut releases = Vec::new();
            if let Some(arr) = data.get("versions").and_then(|v| v.as_array()) {
                for v in arr {
                    if v.get("type").and_then(|t| t.as_str()) == Some("release") {
                        if let (Some(id), Some(url)) = (v.get("id").and_then(|i| i.as_str()), v.get("url").and_then(|u| u.as_str())) {
                            releases.push(serde_json::json!({
                                "id": id,
                                "type": "release",
                                "url": url,
                            }));
                        }
                    }
                }
            }
            Json(releases).into_response()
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
    client: &reqwest::Client,
    url: &str,
    max_bytes: usize,
) -> Result<Value, JavaLookupError> {
    let resp = client
        .get(url)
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
                "upstream {url} declared {len} bytes (limit {max_bytes})"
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
                "upstream {url} exceeded {max_bytes} bytes"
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
) -> Result<Value, JavaLookupError> {
    let manifest = fetch_json_bounded(
        &state.http_client,
        &state.mojang_manifest_url,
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
            fetch_json_bounded(&state.http_client, url, MAX_VERSION_PACKAGE_BYTES).await?;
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
    if let Some(cached) = state.java_cache.get(&mc_version) {
        return Json(cached).into_response();
    }

    match resolve_java_requirement(&state, &mc_version).await {
        Ok(value) => {
            state.java_cache.insert(mc_version.clone(), value.clone());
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
            let base_url = "https://api.curseforge.com/v1";
            let api_key = std::env::var("CURSEFORGE_API_KEY")
                .or_else(|_| std::env::var("CURSE_FORGE_API_KEY"))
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
                base_url,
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
            // Modrinth 的 version_id 是 base62 hash，直接请求 /v2/version/:id
            let url = format!("https://api.modrinth.com/v2/version/{}", version_id);
            match state.http_client.get(&url).send().await {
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

#[path = "api_modpack_metadata.rs"]
mod metadata;

#[cfg(test)]
#[path = "api_modpack_tests.rs"]
mod api_modpack_tests;

/// Deterministic tests for the per-version Java requirement endpoint. A mock
/// Mojang manifest/package server stands in for the network so the assertions
/// never depend on live upstream data.
#[cfg(test)]
mod java_tests {
    use super::*;
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;

    #[derive(Clone)]
    struct MockMojang {
        base: String,
        package_hits: Arc<AtomicUsize>,
    }

    async fn mock_manifest(State(mock): State<MockMojang>) -> Json<Value> {
        Json(json!({
            "latest": { "release": "26.3", "snapshot": "26.3" },
            "versions": [
                { "id": "26.3", "type": "release", "url": format!("{}/pkg/26.3", mock.base) },
                { "id": "1.12.2", "type": "release", "url": format!("{}/pkg/1.12.2", mock.base) },
                { "id": "9.9.9", "type": "release", "url": format!("{}/pkg/9.9.9", mock.base) }
            ]
        }))
    }

    async fn mock_package(
        State(mock): State<MockMojang>,
        Path(id): Path<String>,
    ) -> Response {
        mock.package_hits.fetch_add(1, Ordering::SeqCst);
        match id.as_str() {
            // Modern release: Mojang declares the authoritative Java major.
            "26.3" => {
                Json(json!({ "id": "26.3", "javaVersion": { "majorVersion": 25 } }))
                    .into_response()
            }
            // Old release that predates `javaVersion`.
            "1.12.2" => Json(json!({ "id": "1.12.2" })).into_response(),
            // Simulates an upstream package failure.
            _ => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "boom" })),
            )
                .into_response(),
        }
    }

    struct MockServer {
        base_url: String,
        package_hits: Arc<AtomicUsize>,
        _shutdown: oneshot::Sender<()>,
    }

    async fn start_mock_mojang() -> MockServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        let base_url = format!("http://{}", addr);
        let package_hits = Arc::new(AtomicUsize::new(0));
        let mock = MockMojang { base: base_url.clone(), package_hits: package_hits.clone() };
        let app = Router::new()
            .route("/mc/game/version_manifest_v2.json", get(mock_manifest))
            .route("/pkg/:id", get(mock_package))
            .with_state(mock);
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        MockServer { base_url, package_hits, _shutdown: tx }
    }

    fn manifest_url(mock: &MockServer) -> String {
        format!("{}/mc/game/version_manifest_v2.json", mock.base_url)
    }

    struct ApiServer {
        base_url: String,
        _shutdown: oneshot::Sender<()>,
    }

    async fn start_api(manifest_url: String) -> ApiServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        let base_url = format!("http://{}", addr);
        let state = ModpackApiState { mojang_manifest_url: manifest_url, ..Default::default() };
        let app = router(state);
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        ApiServer { base_url, _shutdown: tx }
    }

    async fn get_java(api: &ApiServer, mc_version: &str) -> (reqwest::StatusCode, Value) {
        let client = reqwest::Client::new();
        let resp = client
            .get(format!("{}/api/mc/versions/{}/java", api.base_url, mc_version))
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body = resp.json().await.unwrap_or(Value::Null);
        (status, body)
    }

    #[tokio::test]
    async fn mojang_java_version_is_authoritative() {
        let mock = start_mock_mojang().await;
        let api = start_api(manifest_url(&mock)).await;
        let (status, body) = get_java(&api, "26.3").await;
        assert_eq!(status, reqwest::StatusCode::OK);
        assert_eq!(
            body,
            json!({ "mc_version": "26.3", "java_major": 25, "source": "mojang" })
        );
    }

    #[tokio::test]
    async fn old_version_falls_back_to_rule_engine() {
        let mock = start_mock_mojang().await;
        let api = start_api(manifest_url(&mock)).await;
        let (status, body) = get_java(&api, "1.12.2").await;
        assert_eq!(status, reqwest::StatusCode::OK);
        assert_eq!(
            body,
            json!({ "mc_version": "1.12.2", "java_major": 8, "source": "rule_fallback" })
        );
    }

    #[tokio::test]
    async fn unknown_version_id_is_404() {
        let mock = start_mock_mojang().await;
        let api = start_api(manifest_url(&mock)).await;
        let (status, body) = get_java(&api, "does-not-exist").await;
        assert_eq!(status, reqwest::StatusCode::NOT_FOUND);
        assert_eq!(body, json!({ "error": "unknown_mc_version", "mc_version": "does-not-exist" }));
        assert!(body.get("java_major").is_none());
    }

    #[tokio::test]
    async fn upstream_error_never_fabricates_value() {
        let mock = start_mock_mojang().await;
        let api = start_api(manifest_url(&mock)).await;
        let (status, body) = get_java(&api, "9.9.9").await;
        assert_eq!(status, reqwest::StatusCode::BAD_GATEWAY);
        assert_eq!(body.get("error").and_then(Value::as_str), Some("upstream_error"));
        assert!(body.get("java_major").is_none());
        assert!(body.get("source").is_none());
    }

    #[tokio::test]
    async fn successful_lookup_is_cached() {
        let mock = start_mock_mojang().await;
        let api = start_api(manifest_url(&mock)).await;
        let (first_status, first) = get_java(&api, "26.3").await;
        let (second_status, second) = get_java(&api, "26.3").await;
        assert_eq!(first_status, reqwest::StatusCode::OK);
        assert_eq!(second_status, reqwest::StatusCode::OK);
        assert_eq!(first, second);
        assert_eq!(
            mock.package_hits.load(Ordering::SeqCst),
            1,
            "the second lookup must be served from the in-process cache"
        );
    }
}
