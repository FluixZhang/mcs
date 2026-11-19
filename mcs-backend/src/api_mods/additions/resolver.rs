//! Authoritative recursive community dependency resolver.
//!
//! Enforces:
//! 1. Reuses Catalog's fixed official endpoints, 8 MiB JSON budget, disabled redirects,
//!    rate-limiting cooldowns, and SecretStore credential resolution (never a custom HTTP client).
//! 2. Strict budget limits: maximum recursion depth 8, maximum nodes 32, total deadline 30s.
//! 3. Fail-closed: unresolvable project/version, conflicting exact version constraints on the same project,
//!    incompatible dependencies, missing `dependencies` declaration, or missing required hashes fail closed.
//! 4. Exact platform attribution: canonical project IDs are strictly matched (no slug guessing);
//!    Modrinth version-only dependencies fetch version to verify parent project; CurseForge file.modId is verified.
//! 5. Installed providers require enabled, verified same-namespace project/version associations,
//!    affirmative game/loader compatibility, and matching exact platform file hashes.
//!    File names, local mod IDs, and provided virtual IDs are never identity evidence.
//! 6. Strict file name safety: upstream file names must match leaf rules from `api_mods::sanitize_file`
//!    ending in `.jar` within 255 bytes; path traversal, directory separators, control chars, and `.jar`
//!    are strictly rejected (never basename-cleaned).
//! 7. Trusted CDN verification: artifact download URLs must use HTTPS, forbid userinfo and non-443 ports,
//!    and strictly point to official CDN hosts (`cdn.modrinth.com`, `edge.forgecdn.net`, `mediafilez.forgecdn.net`, `media.forgecdn.net`).
//! 8. Separation of required and optional: optional dependencies are display-only, never recursively fetched or installed.

// Recursive prepare is retired in production; keep its offline regression tests.
// Filename/CDN checks and dependency parsing below are shared with active batches.
#[cfg(test)]
use super::types::{
    DependencyView, InternalArtifact, RiskView, TargetModView,
    MAX_PLAN_TOTAL_BYTES, MAX_SINGLE_FILE_BYTES,
};
use crate::catalog::Provider;
#[cfg(test)]
use crate::catalog::Catalog;
#[cfg(test)]
use crate::config::traits::ConfigStore;
#[cfg(test)]
use crate::modpack::ModLoaderType;
use serde_json::Value;
#[cfg(test)]
use std::collections::HashMap;
#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use std::time::Duration;
#[cfg(test)]
use tokio::sync::watch;

#[cfg(test)]
mod failure;
#[cfg(test)]
use failure::ResolutionFailure;
#[cfg(test)]
use super::types::CommunityFailureCode;
// Per-task offline fixture: no global endpoint/credential override and no release hook.
#[cfg(test)]
tokio::task_local! { pub(super) static PREPARE_CATALOG_FIXTURE: Catalog; }
#[cfg(test)]
pub const MAX_RECURSION_DEPTH: usize = 8;
#[cfg(test)]
pub const MAX_DEPENDENCY_NODES: usize = 32;
#[cfg(test)]
pub const TOTAL_DEADLINE_SECS: u64 = 30;

#[cfg(test)]
fn loader_str(loader: ModLoaderType) -> &'static str {
    match loader {
        ModLoaderType::NeoForge => "neoforge",
        ModLoaderType::Forge => "forge",
        ModLoaderType::Fabric => "fabric",
        ModLoaderType::Quilt => "quilt",
    }
}

/// Validates raw upstream file name strictly.
///
/// Follows `api_mods::sanitize_file` leaf rules:
/// - Byte length 1..=255
/// - No path separators (`/`, `\`), null bytes (`\0`), traversal (`..`), or dot prefixes (`.`)
/// - No ASCII control characters
/// - Must end with `.jar` and cannot be solely `.jar`
/// - Never performs basename stripping/cleaning
pub fn validate_safe_mod_filename(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 255 {
        return Err(format!("模组文件名长度不合法 (必须在 1~255 字节之间, 实际 {} 字节): {name}", name.len()));
    }
    if name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains("..")
        || name.starts_with('.')
    {
        return Err(format!("模组文件名包含非法字符或路径片段 (禁止包含路径分隔符、回溯字符或以点开头): {name}"));
    }
    if name.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(format!("模组文件名包含控制字符: {name}"));
    }
    if !name.ends_with(".jar") {
        return Err(format!("模组文件必须以 .jar 结尾: {name}"));
    }
    if name == ".jar" {
        return Err("模组文件名不能仅为 .jar".into());
    }
    Ok(())
}

/// Verifies that artifact download URL uses HTTPS, strictly points to official CDN hosts,
/// and contains no userinfo or non-443 port.
pub fn is_trusted_cdn_url(provider: Provider, url_str: &str) -> bool {
    // URL parsers normalize backslashes/whitespace and erase empty userinfo.
    // Reject those raw spellings rather than blessing a different URL after parsing.
    if url_str.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\')
        || url_str.split_once("://").is_none_or(|(_, rest)| {
            rest.split(['/', '?', '#']).next().is_none_or(|authority| authority.contains('@'))
        })
    {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(url_str) else {
        return false;
    };
    if parsed.scheme() != "https" || parsed.fragment().is_some() {
        return false;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    if let Some(port) = parsed.port() {
        if port != 443 {
            return false;
        }
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();

    // Reject IP addresses (e.g. 127.0.0.1, 169.254.169.254, [::1])
    if host.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }

    match provider {
        Provider::Mr => {
            // Strictly Modrinth CDN
            host == "cdn.modrinth.com"
        }
        Provider::Cf => {
            // Strictly CurseForge official CDN delivery hosts, never broad *.curseforge.com or *.forgecdn.net
            host == "edge.forgecdn.net" || host == "mediafilez.forgecdn.net" || host == "media.forgecdn.net"
        }
    }
}

/// Exact verified platform association for an installed mod.
///
/// MUST be populated from `Enrichment.file_metadata` via `crate::mod_platform::verified_file_facts`.
/// Never inferred from display-only platform lists, filenames, or slugs.
#[cfg(test)]
pub use super::types::{InstalledModRecord, InstalledPlatformIdentity};

#[cfg(test)]
impl InstalledModRecord {
    pub fn new(
        file_name: String,
        mod_id: Option<String>,
        name: Option<String>,
        version: Option<String>,
        sha1: Option<String>,
        sha512: Option<String>,
        enabled: bool,
    ) -> Self {
        Self {
            file_name,
            mod_id,
            name,
            version,
            sha1,
            sha512,
            enabled,
            provided_ids: Vec::new(),
            platforms: Vec::new(),
        }
    }

    pub fn with_platform(
        mut self,
        provider: &str,
        project_id: &str,
        file_id: Option<&str>,
        version_id: Option<&str>,
    ) -> Self {
        self.platforms.push(InstalledPlatformIdentity {
            provider: provider.to_ascii_lowercase(),
            project_id: project_id.to_string(),
            file_id: file_id.map(str::to_string),
            version_id: version_id.map(str::to_string),
        });
        self
    }

}

#[cfg(test)]
pub struct ResolvedCommunityPlan {
    pub target_mod: TargetModView,
    pub target_artifact: InternalArtifact,
    pub dependency_artifacts: Vec<InternalArtifact>,
    pub dependencies: Vec<DependencyView>,
    pub risks: Vec<RiskView>,
    pub warnings: Vec<String>,
    pub blockers: Vec<String>,
}

#[cfg(test)]
async fn bounded_resolution<T>(
    mut cancel: watch::Receiver<bool>,
    deadline: tokio::time::Instant,
    future: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::select! {
        biased;
        _ = async {
            loop {
                if *cancel.borrow_and_update() { break; }
                if cancel.changed().await.is_err() { std::future::pending::<()>().await; }
            }
        } => Err("解析已取消".into()),
        result = tokio::time::timeout_at(deadline, future) => {
            result.map_err(|_| "依赖解析总耗时超过限制 (30 秒超时)".to_string())?
        }
    }
}
#[cfg(test)]
fn project_key(provider: Provider, project: &str) -> String {
    format!("{}:{project}", provider.name())
}

#[cfg(test)]
fn identity_version<'a>(identity: &'a InstalledPlatformIdentity, provider: Provider, project: &str) -> Option<&'a str> {
    if identity.provider != provider.name() || identity.project_id != project { return None; }
    let version = match provider {
        Provider::Mr => identity.version_id.as_deref(),
        Provider::Cf => identity.file_id.as_deref(),
    }?;
    crate::catalog::query::id(provider, project).ok()?;
    crate::catalog::query::id(provider, version).ok()?;
    Some(version)
}

#[cfg(test)]
fn valid_hash(hash: &str, length: usize) -> bool {
    hash.len() == length && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
fn hashes_match(record: &InstalledModRecord, sha1: Option<&str>, sha512: Option<&str>, require_hash: bool) -> bool {
    let mut matched = false;
    for (remote, local, length) in [(sha1, record.sha1.as_deref(), 40), (sha512, record.sha512.as_deref(), 128)] {
        if let Some(remote) = remote {
            if !valid_hash(remote, length) { return false; }
            if let Some(local) = local {
                if !valid_hash(local, length) || !remote.eq_ignore_ascii_case(local) { return false; }
                matched = true;
            }
        }
    }
    matched || (!require_hash && sha1.is_none() && sha512.is_none())
}

#[cfg(test)]
fn cf_sha1(value: &Value) -> Option<&str> {
    value["hashes"].as_array()?.iter()
        .find(|h| h["algo"].as_u64() == Some(1))?["value"].as_str()
}

#[cfg(test)]
fn installed_file_matches(provider: Provider, record: &InstalledModRecord, value: &Value) -> bool {
    match provider {
        Provider::Mr => value["files"].as_array().is_some_and(|files| files.iter().any(|file| {
            hashes_match(record, file.pointer("/hashes/sha1").and_then(Value::as_str),
                file.pointer("/hashes/sha512").and_then(Value::as_str), true)
        })),
        Provider::Cf => hashes_match(record, cf_sha1(value), None, true),
    }
}

#[cfg(test)]
fn version_id(provider: Provider, value: &Value) -> Option<String> {
    let id = match provider {
        Provider::Mr => value["id"].as_str()?.to_owned(),
        Provider::Cf => value["id"].as_u64()?.to_string(),
    };
    crate::catalog::query::id(provider, &id).ok()?;
    Some(id)
}

#[cfg(test)]
fn dependency_rows(provider: Provider, value: &Value) -> Result<&Vec<Value>, String> {
    value["dependencies"].as_array()
        .ok_or_else(|| format!("{} 缺失或无效的 dependencies 字段，依赖完整性无法证明", provider.name()))
}

pub(super) fn parse_dependency(provider: Provider, value: &Value) -> Result<(&'static str, Option<String>, Option<String>), String> {
    let (relation, project, version) = match provider {
        Provider::Mr => {
            let relation = match value["dependency_type"].as_str() {
                Some("required") => "required",
                Some("optional") => "optional",
                Some("incompatible") => "incompatible",
                Some("embedded") => "embedded",
                _ => return Err("Modrinth 未知依赖关系类型".into()),
            };
            for key in ["project_id", "version_id"] {
                if value.get(key).is_some_and(|v| !v.is_null() && !v.is_string()) {
                    return Err(format!("Modrinth 依赖 {key} 类型非法"));
                }
            }
            (relation, value["project_id"].as_str().map(str::to_owned), value["version_id"].as_str().map(str::to_owned))
        }
        Provider::Cf => {
            let relation = match value["relationType"].as_u64() {
                Some(1) => "embedded", Some(2) => "optional", Some(3) => "required", Some(5) => "incompatible",
                _ => return Err("CurseForge 未知或不支持的依赖关系类型".into()),
            };
            let project = value["modId"].as_u64().ok_or("CurseForge 依赖缺少有效的 modId")?;
            (relation, Some(project.to_string()), None)
        }
    };
    for id in project.iter().chain(version.iter()) {
        crate::catalog::query::id(provider, id).map_err(|_| "依赖标识不是规范 ID".to_string())?;
    }
    if project.is_none() && version.is_none() && relation != "embedded" {
        return Err("依赖缺少项目/版本标识".into());
    }
    Ok((relation, project, version))
}

#[cfg(test)]
fn dependency_artifact(provider: Provider, value: &Value) -> Result<InternalArtifact, String> {
    let (file, name_key, url_key, size_key) = if provider == Provider::Mr {
        let files = value["files"].as_array().ok_or("依赖缺少文件列表")?;
        let file = files.iter().find(|f| f["primary"].as_bool() == Some(true))
            .or_else(|| files.first()).ok_or("依赖文件列表为空")?;
        (file, "filename", "url", "size")
    } else {
        (value, "fileName", "downloadUrl", "fileLength")
    };
    let name = file[name_key].as_str().ok_or("依赖缺少文件名")?;
    validate_safe_mod_filename(name)?;
    let url = file[url_key].as_str().ok_or("依赖未提供直接下载地址，请手动下载后上传")?;
    if !is_trusted_cdn_url(provider, url) { return Err("依赖下载地址不属于受信任 CDN".into()); }
    let size = file[size_key].as_u64().ok_or("依赖缺少文件大小")?;
    if size == 0 || size > MAX_SINGLE_FILE_BYTES { return Err("依赖文件大小超出限制".into()); }
    let sha1 = if provider == Provider::Mr { file.pointer("/hashes/sha1").and_then(Value::as_str) } else { cf_sha1(file) };
    let sha512 = if provider == Provider::Mr { file.pointer("/hashes/sha512").and_then(Value::as_str) } else { None };
    if sha1.is_none_or(|hash| !valid_hash(hash, 40)) || sha512.is_some_and(|hash| !valid_hash(hash, 128)) {
        return Err("依赖缺少有效 SHA-1 或 SHA-512 校验哈希".into());
    }
    Ok(InternalArtifact {
        file_name: name.into(), download_url: Some(url.into()), size_bytes: size,
        sha1: sha1.map(str::to_owned), sha512: sha512.map(str::to_owned),
        is_dependency: true, relation: Some("required".into()), staged_path: None,
    })
}
#[cfg(test)]
pub struct Resolver<'a> {
    catalog: Catalog,
    installed: &'a [InstalledModRecord],
    mc_version: &'a str,
    loader: Option<ModLoaderType>,
    cancel_rx: watch::Receiver<bool>,
}

#[cfg(test)]
struct ResolutionContext {
    deadline: tokio::time::Instant,
    // Keys include the provider namespace. Register the root before following any edge.
    resolved_projects: HashMap<String, String>,
    incompatible: Vec<(String, Option<String>)>,
    examined_nodes: usize,
    metadata_lookups: usize,
    out_views: Vec<DependencyView>,
    out_artifacts: Vec<InternalArtifact>,
    risks: Vec<RiskView>,
    blockers: Vec<String>,
    warnings: Vec<String>,
    include_dependencies: bool,
}

#[cfg(test)]
impl ResolutionContext {
    fn consume_node(&mut self) -> Result<(), String> {
        if self.examined_nodes >= MAX_DEPENDENCY_NODES {
            return Err(format!("依赖节点总数超过上限 ({MAX_DEPENDENCY_NODES})"));
        }
        self.examined_nodes += 1;
        Ok(())
    }

    fn before_lookup(&mut self) -> Result<(), String> {
        // Also bound repeated installed candidates and failed metadata requests. Each
        // acquisition call performs at most three Catalog GETs; none bypass this budget.
        if self.metadata_lookups >= MAX_DEPENDENCY_NODES * 2 {
            return Err("依赖元数据查询预算耗尽".into());
        }
        self.metadata_lookups += 1;
        if tokio::time::Instant::now() >= self.deadline {
            return Err("依赖解析总耗时超过限制 (30 秒超时)".into());
        }
        Ok(())
    }

    fn check_selected(&self, key: &str, pin: Option<&str>) -> Result<bool, String> {
        if let Some(selected) = self.resolved_projects.get(key) {
            if pin.is_some_and(|pin| pin != selected) {
                return Err(format!("依赖版本冲突: {key} 已选 {selected}, 精确要求 {}", pin.unwrap()));
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn select(&mut self, key: String, version: String) -> Result<(), String> {
        if self.incompatible.iter().any(|(project, pin)| {
            project == &key && pin.as_ref().is_none_or(|pin| pin == &version)
        }) {
            return Err(format!("依赖声明与计划中的 {key}@{version} 不兼容"));
        }
        self.check_selected(&key, Some(&version))?;
        self.resolved_projects.insert(key, version);
        Ok(())
    }
}

#[cfg(test)]
impl<'a> Resolver<'a> {
    pub fn new(
        config_store: Arc<dyn ConfigStore>,
        installed: &'a [InstalledModRecord],
        mc_version: &'a str,
        loader: Option<ModLoaderType>,
        cancel_rx: watch::Receiver<bool>,
    ) -> Self {
        #[cfg(test)]
        if let Ok(catalog) = PREPARE_CATALOG_FIXTURE.try_with(Clone::clone) {
            return Self::with_catalog(catalog, installed, mc_version, loader, cancel_rx);
        }
        Self {
            catalog: Catalog::new(config_store),
            installed,
            mc_version,
            loader,
            cancel_rx,
        }
    }

    pub fn with_catalog(
        catalog: Catalog,
        installed: &'a [InstalledModRecord],
        mc_version: &'a str,
        loader: Option<ModLoaderType>,
        cancel_rx: watch::Receiver<bool>,
    ) -> Self {
        Self {
            catalog,
            installed,
            mc_version,
            loader,
            cancel_rx,
        }
    }

    fn is_cancelled(&self) -> bool {
        *self.cancel_rx.borrow()
    }

    /// Identity-only lookup. Records must originate from `verified_file_facts`;
    /// compatibility is checked separately against the exact installed version.
    /// Hashes never bypass the provider/project/version namespace.
    pub fn find_installed_exact(
        &self,
        provider: Provider,
        project_id: &str,
        version_id: Option<&str>,
        sha1: Option<&str>,
        sha512: Option<&str>,
    ) -> Option<&InstalledModRecord> {
        self.installed.iter().find(|record| {
            record.enabled
                && record.platforms.iter().any(|p| {
                    identity_version(p, provider, project_id)
                        .is_some_and(|v| version_id.is_none_or(|pin| pin == v))
                })
                && hashes_match(record, sha1, sha512, false)
        })
    }

    /// The timeout owns the entire future, including root metadata, queue waits,
    /// credentials/cache acquisition and all recursive HTTP bodies. Dropping it
    /// cancels in-flight requests; checking a clock before an await is insufficient.
    pub async fn resolve(
        &self,
        provider_name: &str,
        project_id: &str,
        version_id: &str,
        include_dependencies: bool,
    ) -> Result<ResolvedCommunityPlan, String> {
        self.resolve_with_failure(provider_name, project_id, version_id, include_dependencies).await.map_err(|failure| failure.message)
    }
    pub async fn resolve_with_failure(
        &self, provider_name: &str, project_id: &str, version_id: &str, include_dependencies: bool,
    ) -> Result<ResolvedCommunityPlan, ResolutionFailure> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(TOTAL_DEADLINE_SECS);
        bounded_resolution(self.cancel_rx.clone(), deadline, async {
            Ok(self.resolve_inner(provider_name, project_id, version_id, include_dependencies, deadline).await)
        }).await.map_err(ResolutionFailure::from)?
    }
    async fn resolve_inner(
        &self,
        provider_name: &str,
        project_id: &str,
        version_id: &str,
        include_dependencies: bool,
        deadline: tokio::time::Instant,
    ) -> Result<ResolvedCommunityPlan, ResolutionFailure> {
        if self.is_cancelled() {
            return Err("解析已取消".into());
        }

        let provider = Provider::parse(provider_name.trim().to_lowercase().as_str())
            .map_err(|e| format!("不支持的社区供方 ({}): {}", provider_name, e.message))?;


        // Fetch canonical project and version strictly
        let project_val = self
            .catalog
            .raw_project(provider, project_id)
            .await
            .map_err(|e| ResolutionFailure::metadata(provider, project_id, version_id,
                format!("获取官方项目 {} 元数据失败 ({})，无法确认本次自动安装；请稍后重试或检查平台设置。", project_id, e.message)))?;

        let version_val = self
            .catalog
            .raw_install_version(provider, project_id, version_id)
            .await
            .map_err(|e| ResolutionFailure::metadata(provider, project_id, version_id,
                format!("获取项目 {} 版本 {} 失败 ({}): 供方版本归属未通过校验", project_id, version_id, e.message)))?;

        if self.is_cancelled() {
            return Err("解析已取消".into());
        }

        let mut blockers = Vec::new();
        let mut root_failure_code = CommunityFailureCode::CandidateRejected;
        let mut warnings = Vec::new();
        let mut risks = Vec::new();

        // Extract primary file and attributes
        let (file_name, download_url, size_bytes, sha1, sha512, game_versions, _loaders) = match provider {
            Provider::Mr => {
                let files = version_val
                    .get("files")
                    .and_then(Value::as_array)
                    .ok_or_else(|| "Modrinth 版本未包含文件列表".to_string())?;

                let primary = files
                    .iter()
                    .find(|f| f.get("primary").and_then(Value::as_bool).unwrap_or(false))
                    .or_else(|| files.first())
                    .ok_or_else(|| "Modrinth 版本文件列表为空".to_string())?;

                let raw_filename = primary.get("filename").and_then(Value::as_str).unwrap_or("");
                validate_safe_mod_filename(raw_filename).map_err(|e| format!("主文件名称非法: {e}"))?;

                let dl_url = primary.get("url").and_then(Value::as_str).filter(|url| !url.trim().is_empty()).map(str::to_string);
                if let Some(ref url) = dl_url {
                    if !is_trusted_cdn_url(Provider::Mr, url) {
                        blockers.push("Modrinth 文件下载 URL 不属于受信任的官方 CDN".into());
                    }
                } else {
                    root_failure_code = CommunityFailureCode::DownloadUnavailable;
                    blockers.push(format!("Modrinth 未提供文件 {raw_filename} 的有效下载地址，无法自动安装；请前往项目官方页面下载对应版本后上传，或选择其他版本。"));
                }

                let size = primary.get("size").and_then(Value::as_u64).unwrap_or(0);
                if size > MAX_SINGLE_FILE_BYTES {
                    blockers.push(format!("模组文件大小超过 256 MiB 限制 (当前: {} MB)", size / (1024 * 1024)));
                }

                let hashes = primary.get("hashes");
                let sha1 = hashes.and_then(|h| h.get("sha1").and_then(Value::as_str)).map(str::to_string);
                let sha512 = hashes.and_then(|h| h.get("sha512").and_then(Value::as_str)).map(str::to_string);
                if sha1.is_none() {
                    blockers.push("Modrinth 制品缺少必需的 SHA-1 校验哈希".into());
                }

                let gv: Vec<String> = version_val
                    .get("game_versions")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();

                let ld: Vec<String> = version_val
                    .get("loaders")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();

                // Client-only environment risk check
                let env = version_val
                    .get("environment")
                    .or_else(|| project_val.get("server_side"))
                    .and_then(Value::as_str);
                if env == Some("unsupported") || env == Some("client_only") {
                    risks.push(RiskView {
                        code: "client_only_environment".into(),
                        message: "该模组在平台上声明为仅客户端支持，在服务端运行可能无效或引发崩溃".into(),
                    });
                }

                (raw_filename.to_string(), dl_url, size, sha1, sha512, gv, ld)
            }
            Provider::Cf => {
                let raw_filename = version_val.get("fileName").and_then(Value::as_str).unwrap_or("");
                validate_safe_mod_filename(raw_filename).map_err(|e| format!("CurseForge 文件名称非法: {e}"))?;

                let dl_url = version_val.get("downloadUrl").and_then(Value::as_str).filter(|url| !url.trim().is_empty()).map(str::to_string);
                // A missing URL alone does not establish why it is unavailable.
                // Only the canonical project's explicit false is distribution evidence.
                let distribution_disabled = project_val.get("allowModDistribution").and_then(Value::as_bool) == Some(false);
                if distribution_disabled {
                    root_failure_code = CommunityFailureCode::DistributionRestricted;
                    blockers.push(format!("CurseForge 明确标记该项目不允许第三方自动分发，无法自动安装文件 {raw_filename}；请前往项目官方页面获取对应版本后上传。"));
                }
                if let Some(ref url) = dl_url {
                    if !is_trusted_cdn_url(Provider::Cf, url) {
                        blockers.push("CurseForge 文件下载 URL 不属于受信任的官方 CDN".into());
                    }
                } else if !distribution_disabled {
                    root_failure_code = CommunityFailureCode::DownloadUnavailable;
                    blockers.push(format!("CurseForge 未提供文件 {raw_filename} 的有效下载地址，具体原因未说明；请前往项目官方页面下载对应版本后上传，或选择其他版本。"));
                }

                let size = version_val.get("fileLength").and_then(Value::as_u64).unwrap_or(0);
                if size > MAX_SINGLE_FILE_BYTES {
                    blockers.push(format!("模组文件大小超过 256 MiB 限制 (当前: {} MB)", size / (1024 * 1024)));
                }

                let sha1 = version_val
                    .get("hashes")
                    .and_then(Value::as_array)
                    .and_then(|hashes| {
                        hashes.iter().find(|h| h.get("algo").and_then(Value::as_u64) == Some(1))
                    })
                    .and_then(|h| h.get("value").and_then(Value::as_str))
                    .map(str::to_string);
                if sha1.is_none() {
                    blockers.push("CurseForge 制品缺少必需的 SHA-1 (algo 1) 校验哈希".into());
                }

                let gv: Vec<String> = version_val
                    .get("gameVersions")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();

                let ld: Vec<String> = gv
                    .iter()
                    .filter(|v| matches!(v.to_ascii_lowercase().as_str(), "forge" | "fabric" | "neoforge" | "quilt"))
                    .cloned()
                    .collect();

                (raw_filename.to_string(), dl_url, size, sha1, None, gv, ld)
            }
        };

        if !Catalog::install_version_compatible(provider, &version_val, self.mc_version, self.loader) {
            blockers.push("主模组的游戏版本/Loader 兼容性未通过验证（缺失信息也禁止安装）".into());
        }
        if sha1.as_deref().is_none_or(|hash| !valid_hash(hash, 40))
            || sha512.as_deref().is_some_and(|hash| !valid_hash(hash, 128))
        {
            blockers.push("主模组校验哈希格式无效".into());
        }
        if size_bytes == 0 {
            blockers.push("主模组文件大小无效".into());
        }
        // Root acquisition failures cannot produce a reviewable installation plan.
        // Reject BEFORE dependency lookups, staging reservation and any download.
        // Later required-dependency/selection blockers retain their existing review flow.
        if !blockers.is_empty() {
            return Err(ResolutionFailure::root(provider, project_id, version_id, &file_name, &project_val, root_failure_code,
                format!("无法准备主模组（{} 项目 {}，版本 {}）：{}", provider.name(), project_id, version_id, blockers.join("；"))));
        }

        let mod_name = project_val
            .get("title")
            .or_else(|| project_val.get("name"))
            .and_then(Value::as_str)
            .or_else(|| version_val.get("name").and_then(Value::as_str))
            .or_else(|| version_val.get("displayName").and_then(Value::as_str))
            .unwrap_or(project_id)
            .to_string();

        let target_mod = TargetModView {
            provider: Some(provider.name().into()),
            project_id: Some(project_id.into()),
            version_id: Some(version_id.into()),
            name: mod_name,
            file_name: file_name.clone(),
            size_bytes,
            sha512: sha512.clone(),
            loader: self.loader.map(|l| loader_str(l).to_string()),
            game_versions,
        };

        let target_artifact = InternalArtifact {
            file_name,
            download_url,
            size_bytes,
            sha1,
            sha512,
            is_dependency: false,
            relation: None,
            staged_path: None,
        };

        // Recursive dependency resolution
        let mut ctx = ResolutionContext {
            deadline,
            resolved_projects: HashMap::new(),
            incompatible: Vec::new(),
            examined_nodes: 1,
            metadata_lookups: 2,
            out_views: Vec::new(),
            out_artifacts: Vec::new(),
            risks: Vec::new(),
            blockers: Vec::new(),
            warnings: Vec::new(),
            include_dependencies,
        };
        ctx.select(project_key(provider, project_id), version_id.to_string())?;

        self.resolve_dependencies_recursive(provider, &version_val, 0, &mut ctx).await?;

        blockers.extend(ctx.blockers);
        warnings.extend(ctx.warnings);
        risks.extend(ctx.risks);

        // Enforce total plan bytes limit
        if ctx.out_artifacts.iter().any(|artifact| artifact.file_name == target_artifact.file_name) {
            blockers.push("依赖与主模组的目标文件名冲突".into());
        }
        let total_plan_bytes = ctx.out_artifacts.iter().fold(target_artifact.size_bytes,
            |sum, artifact| sum.saturating_add(artifact.size_bytes));
        if total_plan_bytes > MAX_PLAN_TOTAL_BYTES {
            blockers.push(format!(
                "计划总制品大小超过 512 MiB 限制 (当前: {:.2} MB)",
                total_plan_bytes as f64 / 1048576.0
            ));
        }

        Ok(ResolvedCommunityPlan {
            target_mod,
            target_artifact,
            dependency_artifacts: ctx.out_artifacts,
            dependencies: ctx.out_views,
            risks,
            warnings,
            blockers,
        })
    }

    async fn installed_version(
        &self,
        provider: Provider,
        project_id: &str,
        pin: Option<&str>,
        ctx: &mut ResolutionContext,
    ) -> Result<Option<(usize, String, Value)>, String> {
        let mut has_project = false;
        for (index, record) in self.installed.iter().enumerate() {
            for identity in &record.platforms {
                let Some(version) = identity_version(identity, provider, project_id) else { continue };
                has_project = true;
                if !record.enabled || pin.is_some_and(|pin| pin != version) { continue; }
                ctx.before_lookup()?;
                let value = self.catalog.raw_install_version(provider, project_id, version).await
                    .map_err(|e| format!("读取已安装项目 {project_id}@{version} 失败: {}", e.message))?;
                if Catalog::install_version_compatible(provider, &value, self.mc_version, self.loader)
                    && installed_file_matches(provider, record, &value)
                {
                    return Ok(Some((index, version.to_owned(), value)));
                }
            }
        }
        if has_project {
            // Never add another version beside an existing disabled/incompatible/pin-mismatched
            // provider. This workflow does not upgrade or enable installed files implicitly.
            return Err(format!("已安装项目 {project_id} 未满足启用、兼容性、哈希或精确版本要求"));
        }
        Ok(None)
    }

    fn resolve_dependencies_recursive<'b>(
        &'b self,
        provider: Provider,
        version_data: &'b Value,
        depth: usize,
        ctx: &'b mut ResolutionContext,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'b>> {
        Box::pin(async move {
            let deps = dependency_rows(provider, version_data)?;
            // Count declarations, including failed, duplicate, optional and version-only
            // edges, before any lookup. A missing view must not mean a free HTTP request.
            for dep in deps {
                if self.is_cancelled() { return Err("解析已取消".into()); }
                ctx.consume_node()?;
                let (relation, mut project, pin) = parse_dependency(provider, dep)?;
                if relation == "embedded" { continue; }
                if relation == "optional" {
                    ctx.out_views.push(DependencyView {
                        id: project.or_else(|| pin.clone()).ok_or("可选依赖缺少标识")?,
                        name: None, icon_url: None, version_range: pin,
                        relation: "optional".into(), required: false, state: "unknown".into(),
                        satisfied_by: None, file: None,
                        reason: Some("可选依赖仅展示，不请求元数据或自动安装".into()),
                        will_install: false,
                    });
                    continue;
                }
                // Reject an unresolved required edge at the depth limit before HTTP,
                // including version-only edges whose parent project is not yet known.
                if relation == "required" && depth >= MAX_RECURSION_DEPTH {
                    let already_selected = project.as_deref().is_some_and(|id| {
                        ctx.resolved_projects.contains_key(&project_key(provider, id))
                    });
                    if !already_selected { return Err("依赖递归深度超过限制 (8 层)".into()); }
                }
                let mut prefetched = None;
                if project.is_none() {
                    let version = pin.as_deref().ok_or("依赖缺少项目/版本标识")?;
                    ctx.before_lookup()?;
                    let value = self.catalog.raw_version_by_id(provider, version).await
                        .map_err(|e| format!("解析精确版本依赖 {version} 失败: {}", e.message))?;
                    project = value["project_id"].as_str().map(str::to_owned);
                    prefetched = Some(value);
                }
                let project = project.ok_or("依赖缺少规范项目标识")?;
                let key = project_key(provider, &project);

                if relation == "incompatible" {
                    if ctx.resolved_projects.get(&key).is_some_and(|selected| {
                        pin.as_ref().is_none_or(|pin| pin == selected)
                    }) || self.find_installed_exact(provider, &project, pin.as_deref(), None, None).is_some() {
                        return Err(format!("依赖声明与已安装或计划中的项目 {project} 不兼容"));
                    }
                    ctx.incompatible.push((key, pin));
                    continue;
                }

                // Check exact constraints BEFORE deduplication/cycle termination. A cycle
                // to root@other-version is a conflict, not a reason to silently skip it.
                if ctx.check_selected(&key, pin.as_deref())? { continue; }

                // Crucially pass the declared pin, NOT a newly selected latest version.
                // An enabled, exact-hash verified old compatible release satisfies no-pin edges.
                if let Some((index, version, value)) = self.installed_version(
                    provider, &project, pin.as_deref(), ctx,
                ).await? {
                    ctx.select(key, version.clone())?;
                    let record = &self.installed[index];
                    ctx.out_views.push(DependencyView {
                        id: project, name: record.name.clone(), icon_url: None,
                        version_range: pin, relation: "required".into(), required: true,
                        state: "satisfied".into(), satisfied_by: Some(record.file_name.clone()),
                        file: Some(record.file_name.clone()),
                        reason: Some(format!("已安装同供方兼容版本 {version}，精确文件哈希已验证")),
                        will_install: false,
                    });
                    self.resolve_dependencies_recursive(provider, &value, depth + 1, ctx).await?;
                    continue;
                }

                let value = if let Some(value) = prefetched {
                    value
                } else if let Some(version) = pin.as_deref() {
                    ctx.before_lookup()?;
                    self.catalog.raw_install_version(provider, &project, version).await
                        .map_err(|e| format!("读取必需依赖 {project}@{version} 失败: {}", e.message))?
                } else {
                    ctx.before_lookup()?;
                    self.catalog.raw_find_compatible_file(provider, &project, self.mc_version, self.loader).await
                        .map_err(|e| format!("查询必需依赖 {project} 失败: {}", e.message))?
                        .ok_or_else(|| format!("未找到项目 {project} 的兼容依赖版本"))?
                };
                if !Catalog::install_version_compatible(provider, &value, self.mc_version, self.loader) {
                    return Err(format!("必需依赖 {project} 的游戏版本/Loader 兼容性未通过验证"));
                }
                let version = version_id(provider, &value).ok_or("依赖缺少规范版本标识")?;
                if pin.as_ref().is_some_and(|pin| pin != &version) {
                    return Err(format!("依赖 {project} 未满足精确版本要求"));
                }
                let artifact = dependency_artifact(provider, &value)?;
                ctx.select(key, version)?;
                let will_install = ctx.include_dependencies;
                ctx.out_views.push(DependencyView {
                    id: project.clone(), name: Some(project.clone()), icon_url: None,
                    version_range: pin, relation: "required".into(), required: true,
                    state: "missing".into(), satisfied_by: None,
                    file: Some(artifact.file_name.clone()),
                    reason: Some(if will_install { "缺失必需依赖，将自动补齐" } else { "缺失必需依赖，用户选择不补齐" }.into()),
                    will_install,
                });
                if will_install {
                    if ctx.out_artifacts.iter().any(|old| old.file_name == artifact.file_name) {
                        return Err(format!("不同依赖使用相同文件名: {}", artifact.file_name));
                    }
                    ctx.out_artifacts.push(artifact);
                } else {
                    ctx.blockers.push(format!("缺失必需依赖 {project}，禁止不完整安装"));
                }
                self.resolve_dependencies_recursive(provider, &value, depth + 1, ctx).await?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_safe_mod_filename_allows_real_jars_and_rejects_unsafe() {
        // Allowed: standard ASCII, spaces, brackets, parentheses, unicode characters
        assert!(validate_safe_mod_filename("fabric-api-0.92.0+1.20.1.jar").is_ok());
        assert!(validate_safe_mod_filename("jei-1.20.1-forge-15.3.0.4.jar").is_ok());
        assert!(validate_safe_mod_filename("create_fabric-0.5.1.j.jar").is_ok());
        assert!(validate_safe_mod_filename("[1.20.1] Fabric API.jar").is_ok());
        assert!(validate_safe_mod_filename("AppleSkin 1.20.jar").is_ok());
        assert!(validate_safe_mod_filename("jei-1.20.1 (forge).jar").is_ok());
        assert!(validate_safe_mod_filename("中文模组-1.0.jar").is_ok());

        // Rejected: path traversal & separators
        assert!(validate_safe_mod_filename("../evil.jar").is_err());
        assert!(validate_safe_mod_filename("foo/bar.jar").is_err());
        assert!(validate_safe_mod_filename("foo\\bar.jar").is_err());
        assert!(validate_safe_mod_filename("a/../../b.jar").is_err());
        assert!(validate_safe_mod_filename("..jar").is_err());

        // Rejected: extensions other than .jar
        assert!(validate_safe_mod_filename("mod.zip").is_err());
        assert!(validate_safe_mod_filename("script.sh").is_err());
        assert!(validate_safe_mod_filename("mod.jar.disabled").is_err());
        assert!(validate_safe_mod_filename("mod.jar.client-only-disabled").is_err());

        // Rejected: hidden files, empty strings, just .jar, null & control chars
        assert!(validate_safe_mod_filename(".hidden.jar").is_err());
        assert!(validate_safe_mod_filename("").is_err());
        assert!(validate_safe_mod_filename(".jar").is_err());
        assert!(validate_safe_mod_filename("mod\0test.jar").is_err());
        assert!(validate_safe_mod_filename("mod\ntest.jar").is_err());
        assert!(validate_safe_mod_filename("mod\rtest.jar").is_err());

        // Rejected: length > 255 bytes
        let long_name = format!("{}.jar", "a".repeat(252));
        assert_eq!(long_name.len(), 256);
        assert!(validate_safe_mod_filename(&long_name).is_err());
    }

    #[test]
    fn test_is_trusted_cdn_url_strict_hosts_and_forbids_userinfo_and_ports() {
        // Modrinth CDN
        assert!(is_trusted_cdn_url(Provider::Mr, "https://cdn.modrinth.com/data/P7dR8mSH/versions/123/fabric-api.jar"));
        // Reject HTTP
        assert!(!is_trusted_cdn_url(Provider::Mr, "http://cdn.modrinth.com/data/test.jar"));
        // Reject userinfo
        assert!(!is_trusted_cdn_url(Provider::Mr, "https://user:pass@cdn.modrinth.com/data/test.jar"));
        // Reject non-443 port
        assert!(!is_trusted_cdn_url(Provider::Mr, "https://cdn.modrinth.com:8443/data/test.jar"));
        // Reject untrusted domains and broad domains
        assert!(!is_trusted_cdn_url(Provider::Mr, "https://evil.com/test.jar"));
        assert!(!is_trusted_cdn_url(Provider::Mr, "https://sub.modrinth.com/test.jar"));
        assert!(!is_trusted_cdn_url(Provider::Mr, "https://modrinth.com/test.jar"));
        assert!(!is_trusted_cdn_url(Provider::Mr, "https://169.254.169.254/test.jar"));

        // CurseForge CDN
        assert!(is_trusted_cdn_url(Provider::Cf, "https://edge.forgecdn.net/files/123/456/mod.jar"));
        assert!(is_trusted_cdn_url(Provider::Cf, "https://mediafilez.forgecdn.net/files/123/456/mod.jar"));
        assert!(is_trusted_cdn_url(Provider::Cf, "https://media.forgecdn.net/files/123/456/mod.jar"));
        // Reject CurseForge non-CDN / broad domains
        assert!(!is_trusted_cdn_url(Provider::Cf, "https://curseforge.com/files/123/mod.jar"));
        assert!(!is_trusted_cdn_url(Provider::Cf, "https://api.curseforge.com/files/123/mod.jar"));
        assert!(!is_trusted_cdn_url(Provider::Cf, "https://attacker.forgecdn.net/files/123/mod.jar"));
        assert!(!is_trusted_cdn_url(Provider::Cf, "https://user@edge.forgecdn.net/files/123/456/mod.jar"));
        assert!(!is_trusted_cdn_url(Provider::Cf, "https://edge.forgecdn.net:8080/files/123/456/mod.jar"));
        assert!(!is_trusted_cdn_url(Provider::Mr, "https://@cdn.modrinth.com/mod.jar"));
        assert!(!is_trusted_cdn_url(Provider::Mr, "https://cdn.modrinth.com\\evil/mod.jar"));
        assert!(!is_trusted_cdn_url(Provider::Mr, " https://cdn.modrinth.com/mod.jar"));
        assert!(!is_trusted_cdn_url(Provider::Mr, "https://cdn.modrinth.com/mod.jar#fragment"));
        assert!(is_trusted_cdn_url(Provider::Mr, "https://cdn.modrinth.com:443/mod.jar"));
    }

    #[test]
    fn test_find_installed_exact_requires_same_namespace_even_with_hash() {
        let store = Arc::new(crate::config::InMemoryConfigStore::new());
        let records = vec![
            InstalledModRecord::new(
                "appleskin-mc1.20.1-fabric-2.5.1.jar".into(),
                Some("appleskin".into()),
                Some("AppleSkin".into()),
                Some("2.5.1".into()),
                Some("da39a3ee5e6b4b0d3255bfef95601890afd80709".into()),
                Some("cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e".into()),
                true,
            ).with_platform("modrinth", "EsAfCjDx", None, Some("v1")),
        ];

        let (_tx, rx) = watch::channel(false);
        let resolver = Resolver::new(store, &records, "1.20.1", Some(ModLoaderType::Fabric), rx);

        // 1. Exact platform match succeeds (case-sensitive)
        let hit = resolver.find_installed_exact(Provider::Mr, "EsAfCjDx", Some("v1"), None, None);
        assert!(hit.is_some());
        assert_eq!(hit.unwrap().file_name, "appleskin-mc1.20.1-fabric-2.5.1.jar");

        // Case mismatch on project_id fails!
        let miss_case = resolver.find_installed_exact(Provider::Mr, "esafcjdx", Some("v1"), None, None);
        assert!(miss_case.is_none(), "Canonical platform ID comparison must be case-sensitive!");

        // 2. A hash match must not cross project/namespace boundaries
        let hit_hash = resolver.find_installed_exact(
            Provider::Mr,
            "any_project",
            None,
            Some("DA39A3EE5E6B4B0D3255BFEF95601890AFD80709"),
            None,
        );
        assert!(hit_hash.is_none());

        assert!(resolver.find_installed_exact(Provider::Mr, "EsAfCjDx", Some("other"),
            Some("da39a3ee5e6b4b0d3255bfef95601890afd80709"), None).is_none());
        assert!(resolver.find_installed_exact(Provider::Cf, "EsAfCjDx", None,
            Some("da39a3ee5e6b4b0d3255bfef95601890afd80709"), None).is_none());
        assert!(resolver.find_installed_exact(Provider::Mr, "EsAfCjDx", Some("v1"),
            Some("DA39A3EE5E6B4B0D3255BFEF95601890AFD80709"), None).is_some());
        // 3. Substring matching or local mod_id MUST NEVER match!
        let hit_substring = resolver.find_installed_exact(Provider::Cf, "20", None, None, None);
        assert!(hit_substring.is_none(), "Substring match on filename must strictly return None!");

        let hit_mod_id = resolver.find_installed_exact(Provider::Cf, "appleskin", None, None, None);
        assert!(hit_mod_id.is_none(), "Local mod_id must strictly return None when platform identity is unverified!");
    }

    fn context() -> ResolutionContext {
        ResolutionContext {
            deadline: tokio::time::Instant::now() + Duration::from_secs(30),
            resolved_projects: HashMap::new(), incompatible: Vec::new(),
            examined_nodes: 1, metadata_lookups: 0,
            out_views: Vec::new(), out_artifacts: Vec::new(), risks: Vec::new(),
            blockers: Vec::new(), warnings: Vec::new(), include_dependencies: true,
        }
    }

    fn mr_version(project: &str, id: &str, hash: &str, dependencies: Value) -> Value {
        serde_json::json!({
            "project_id": project, "id": id, "name": id,
            "game_versions": ["1.20.1"], "loaders": ["fabric"],
            "dependencies": dependencies,
            "files": [{"primary": true, "filename": format!("{project}.jar"),
                "url": format!("https://cdn.modrinth.com/{project}.jar"), "size": 100,
                "hashes": {"sha1": hash}}]
        })
    }

    fn fixture_catalog(dependencies: Value, installed_loaders: Value) -> Catalog {
        let mut old = mr_version("Dep", "Old", &"b".repeat(40), serde_json::json!([]));
        old["loaders"] = installed_loaders;
        Catalog::acquisition_fixture(&[
            ("/project/Root", serde_json::json!({"id":"Root","project_type":"mod","title":"Root"})),
            ("/version/RootV", mr_version("Root", "RootV", &"a".repeat(40), dependencies)),
            ("/project/Dep", serde_json::json!({"id":"Dep","project_type":"mod"})),
            ("/version/Old", old),
        ])
    }

    fn installed_dep(enabled: bool) -> InstalledModRecord {
        InstalledModRecord::new("old dependency.jar".into(), None, Some("Old dependency".into()),
            None, Some("b".repeat(40)), None, enabled)
            .with_platform("modrinth", "Dep", None, Some("Old"))
    }

    #[tokio::test]
    async fn unpinned_dependency_uses_old_verified_compatible_version_without_latest_lookup() {
        let catalog = fixture_catalog(serde_json::json!([
            {"dependency_type":"required","project_id":"Dep","version_id":null}
        ]), serde_json::json!(["fabric"]));
        let records = [installed_dep(true)];
        let (_tx, rx) = watch::channel(false);
        let resolver = Resolver::with_catalog(catalog, &records, "1.20.1", Some(ModLoaderType::Fabric), rx);
        // There is deliberately no latest-list fixture. A latest lookup fails closed.
        let plan = resolver.resolve("modrinth", "Root", "RootV", true).await.unwrap();
        assert!(plan.blockers.is_empty());
        assert!(plan.dependency_artifacts.is_empty());
        assert_eq!(plan.dependencies.len(), 1);
        assert_eq!(plan.dependencies[0].state, "satisfied");
        assert_eq!(plan.dependencies[0].satisfied_by.as_deref(), Some("old dependency.jar"));
    }

    #[tokio::test]
    async fn disabled_incompatible_and_pin_mismatched_installed_providers_fail_closed() {
        for (enabled, loaders, pin) in [
            (false, serde_json::json!(["fabric"]), Value::Null),
            (true, serde_json::json!(["forge"]), Value::Null),
            (true, serde_json::json!(["fabric"]), serde_json::json!("New")),
        ] {
            let catalog = fixture_catalog(serde_json::json!([
                {"dependency_type":"required","project_id":"Dep","version_id":pin}
            ]), loaders);
            let records = [installed_dep(enabled)];
            let (_tx, rx) = watch::channel(false);
            let resolver = Resolver::with_catalog(catalog, &records, "1.20.1", Some(ModLoaderType::Fabric), rx);
            let error = resolver.resolve("modrinth", "Root", "RootV", true).await.err().unwrap();
            assert!(error.contains("已安装项目 Dep"), "{error}");
        }
    }

    #[tokio::test]
    async fn root_cycles_reuse_selected_version_but_do_not_swallow_exact_conflicts() {
        for pin in [Value::Null, serde_json::json!("RootV"), serde_json::json!("OtherV")] {
            let catalog = fixture_catalog(serde_json::json!([
                {"dependency_type":"required","project_id":"Root","version_id":pin}
            ]), serde_json::json!(["fabric"]));
            let (_tx, rx) = watch::channel(false);
            let resolver = Resolver::with_catalog(catalog, &[], "1.20.1", Some(ModLoaderType::Fabric), rx);
            let result = resolver.resolve("modrinth", "Root", "RootV", true).await;
            if pin == "OtherV" {
                assert!(result.err().unwrap().contains("依赖版本冲突"));
            } else {
                assert!(result.unwrap().dependency_artifacts.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn later_exact_constraint_is_checked_after_installed_resolution() {
        let catalog = fixture_catalog(serde_json::json!([
            {"dependency_type":"required","project_id":"Dep"},
            {"dependency_type":"required","project_id":"Dep","version_id":"New"}
        ]), serde_json::json!(["fabric"]));
        let records = [installed_dep(true)];
        let (_tx, rx) = watch::channel(false);
        let resolver = Resolver::with_catalog(catalog, &records, "1.20.1", Some(ModLoaderType::Fabric), rx);
        assert!(resolver.resolve("modrinth", "Root", "RootV", true).await.err().unwrap().contains("依赖版本冲突"));
    }

    #[tokio::test]
    async fn graph_budgets_apply_before_metadata_queries_and_allow_depth_eight_leaf() {
        let (_tx, rx) = watch::channel(false);
        let resolver = Resolver::with_catalog(Catalog::acquisition_fixture(&[]), &[], "1.20.1", Some(ModLoaderType::Fabric), rx);
        let mut ctx = context();
        ctx.examined_nodes = MAX_DEPENDENCY_NODES;
        let edge = serde_json::json!({"dependencies":[{"dependency_type":"required","version_id":"Unknown"}]});
        assert!(resolver.resolve_dependencies_recursive(Provider::Mr, &edge, 0, &mut ctx).await.unwrap_err().contains("节点"));
        assert_eq!(ctx.metadata_lookups, 0);
        let mut ctx = context();
        assert!(resolver.resolve_dependencies_recursive(Provider::Mr, &edge, 8, &mut ctx).await.unwrap_err().contains("深度"));
        assert_eq!(ctx.metadata_lookups, 0);
        resolver.resolve_dependencies_recursive(Provider::Mr, &serde_json::json!({"dependencies":[]}), 8, &mut ctx).await.unwrap();
        ctx.metadata_lookups = MAX_DEPENDENCY_NODES * 2;
        assert!(ctx.before_lookup().is_err());
    }

    #[tokio::test]
    async fn optional_version_only_dependency_never_fetches_metadata() {
        let (_tx, rx) = watch::channel(false);
        let resolver = Resolver::with_catalog(Catalog::acquisition_fixture(&[]), &[], "1.20.1", Some(ModLoaderType::Fabric), rx);
        let mut ctx = context();
        let value = serde_json::json!({"dependencies":[{"dependency_type":"optional","version_id":"Unknown"}]});
        resolver.resolve_dependencies_recursive(Provider::Mr, &value, 0, &mut ctx).await.unwrap();
        assert_eq!(ctx.metadata_lookups, 0);
        assert!(!ctx.out_views[0].will_install);
    }

    #[test]
    fn dependency_metadata_and_hash_algorithms_fail_closed() {
        for provider in [Provider::Mr, Provider::Cf] {
            assert!(dependency_rows(provider, &serde_json::json!({})).is_err());
            assert!(dependency_rows(provider, &serde_json::json!({"dependencies":null})).is_err());
            assert!(parse_dependency(provider, &serde_json::json!({})).is_err());
        }
        assert!(parse_dependency(Provider::Mr, &serde_json::json!({"dependency_type":"future","project_id":"Dep"})).is_err());
        assert!(parse_dependency(Provider::Cf, &serde_json::json!({"relationType":99,"modId":12})).is_err());
        assert!(parse_dependency(Provider::Cf, &serde_json::json!({"relationType":3})).is_err());
        let mut file = serde_json::json!({"fileName":"[1.20.1] 中文 模组.jar", "fileLength":42,
            "downloadUrl":"https://edge.forgecdn.net/file.jar",
            "hashes":[{"algo":2,"value":"a".repeat(40)}]});
        assert!(dependency_artifact(Provider::Cf, &file).is_err());
        file["hashes"].as_array_mut().unwrap().push(serde_json::json!({"algo":1,"value":"b".repeat(40)}));
        assert_eq!(dependency_artifact(Provider::Cf, &file).unwrap().sha1.as_deref(), Some("b".repeat(40).as_str()));
        let mut record = installed_dep(true);
        record.sha512 = Some("c".repeat(128));
        assert!(!hashes_match(&record, Some(&"b".repeat(40)), Some(&"d".repeat(128)), true));
    }

    #[test]
    fn selected_versions_and_exclusions_are_namespaced_and_order_independent() {
        let mut ctx = context();
        let key = project_key(Provider::Mr, "123");
        ctx.select(key.clone(), "Old".into()).unwrap();
        assert!(ctx.check_selected(&key, None).unwrap());
        assert!(ctx.check_selected(&key, Some("Old")).unwrap());
        assert!(ctx.check_selected(&key, Some("New")).is_err());
        assert!(!ctx.check_selected(&project_key(Provider::Cf, "123"), None).unwrap());
        ctx.incompatible.push((project_key(Provider::Mr, "Excluded"), None));
        assert!(ctx.select(project_key(Provider::Mr, "Excluded"), "V1".into()).is_err());
    }

    #[tokio::test]
    async fn whole_operation_deadline_interrupts_a_pending_await() {
        let (_tx, rx) = watch::channel(false);
        let result = bounded_resolution(rx, tokio::time::Instant::now() + Duration::from_millis(1),
            std::future::pending::<Result<(), String>>()).await;
        assert!(result.unwrap_err().contains("超时"));
        let (tx, rx) = watch::channel(false);
        tx.send(true).unwrap();
        let result = bounded_resolution(rx, tokio::time::Instant::now() + Duration::from_secs(30),
            std::future::pending::<Result<(), String>>()).await;
        assert!(result.unwrap_err().contains("取消"));
    }
}
