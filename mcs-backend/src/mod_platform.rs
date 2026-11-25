//! Verified exact-file metadata, with Modrinth-first per-field selection.
//!
//! Project labels, filenames and Jar identifiers are never identity evidence.
//! `None` dependencies means unavailable; `Some([])` means explicitly declared
//! empty. Neither state justifies automatically pruning an installed mod.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use crate::mod_enrichment::ProviderMatch;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExactFileMetadata {
    pub sha1: Option<String>,
    pub sha512: Option<String>,
    pub size: Option<u64>,
    /// Only a complete, single-file release can prove a negative from one digest.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_file_count: Option<usize>,
    pub game_versions: Option<Vec<String>>,
    pub loaders: Option<Vec<String>>,
    pub environment: Option<String>,
    pub environment_scope: Option<String>,
    pub dependencies: Option<Vec<PlatformDependency>>,
    pub issues: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyKind { Required, Optional, Incompatible, Embedded, Tool, Include, Unknown }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformDependency {
    pub project_id: Option<String>,
    pub version_id: Option<String>,
    pub kind: DependencyKind,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourcedDependency {
    pub provider: String,
    pub project_id: Option<String>,
    pub version_id: Option<String>,
    pub kind: DependencyKind,
    pub source_project_id: String,
    pub source_version_id: Option<String>,
    pub source_file_id: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MetadataWarning { pub code: String, pub field: String, pub message: String }
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PlatformDecision {
    pub verified_providers: Vec<String>,
    pub minecraft_provider: Option<String>,
    pub loader_provider: Option<String>,
    pub side_provider: Option<String>,
    pub dependency_provider: Option<String>,
    /// None is unknown/conflicting, not compatible or incompatible.
    pub minecraft_compatible: Option<bool>,
    pub loader_compatible: Option<bool>,
    pub server_compatible: Option<bool>,
    pub dependencies: Vec<SourcedDependency>,
    pub dependencies_complete: bool,
    pub warnings: Vec<MetadataWarning>,
}

fn strings(value: Option<&Value>) -> Option<Vec<String>> {
    let values = value?.as_array()?;
    if values.len() > 256 { return None }
    values.iter().map(|v| v.as_str().filter(|s| !s.is_empty() && s.len() <= 128).map(str::to_string)).collect()
}
pub(crate) fn dependency_rows(value: Option<&Value>, curseforge: bool) -> Option<Vec<PlatformDependency>> {
    let rows = value?.as_array()?;
    if rows.len() > 256 { return None }
    rows.iter().map(|row| {
        let (project_id, version_id, kind) = if curseforge {
            (row.get("modId").and_then(Value::as_u64).filter(|id| *id > 0).map(|id| id.to_string()), None,
             match row.get("relationType").and_then(Value::as_u64) {
                 Some(1) => DependencyKind::Embedded, Some(2) => DependencyKind::Optional, Some(3) => DependencyKind::Required,
                 Some(4) => DependencyKind::Tool, Some(5) => DependencyKind::Incompatible, Some(6) => DependencyKind::Include, _ => DependencyKind::Unknown,
             })
        } else {
            let id = |key| row.get(key).and_then(Value::as_str).filter(|id| !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')).map(str::to_string);
            (id("project_id"), id("version_id"), match row.get("dependency_type").and_then(Value::as_str) {
                Some("required") => DependencyKind::Required, Some("optional") => DependencyKind::Optional,
                Some("incompatible") => DependencyKind::Incompatible, Some("embedded") => DependencyKind::Embedded, _ => DependencyKind::Unknown,
            })
        };
        if project_id.is_none() && version_id.is_none() { return None }
        Some(PlatformDependency { project_id, version_id, kind })
    }).collect()
}

/// Select the matching physical file, never the primary file or a filename.
pub fn modrinth_file_facts(version: &Value, algorithm: &str, hash: &str) -> Option<ExactFileMetadata> {
    if !matches!(algorithm, "sha1" | "sha512") { return None }
    let files = version.get("files")?.as_array()?;
    let mut matches = files.iter().filter(|file| file.get("hashes").and_then(|v| v.get(algorithm)).and_then(Value::as_str).is_some_and(|v| v.eq_ignore_ascii_case(hash)));
    let file = matches.next()?;
    // Conflicting duplicate representations are not authoritative.
    if matches.any(|other| other != file) { return None }
    let environment = file.get("environment").and_then(Value::as_str)
        .or_else(|| version.pointer("/minecraft_mod/environment").and_then(Value::as_str))
        .or_else(|| version.get("environment").and_then(Value::as_str));
    Some(ExactFileMetadata {
        sha1: file.pointer("/hashes/sha1").and_then(Value::as_str).map(str::to_ascii_lowercase),
        sha512: file.pointer("/hashes/sha512").and_then(Value::as_str).map(str::to_ascii_lowercase),
        size: file.get("size").and_then(Value::as_u64),
        release_file_count: Some(files.len()),
        game_versions: strings(version.pointer("/minecraft_mod/game_versions")).or_else(|| strings(version.get("game_versions"))), loaders: strings(version.get("loaders")),
        environment: environment.map(str::to_string), environment_scope: environment.map(|_| if file.get("environment").and_then(Value::as_str).is_some() { "file" } else { "version" }.into()),
        dependencies: dependency_rows(version.get("dependencies"), false), issues: Vec::new(),
    })
}
fn release_version_tag(value: &str) -> bool {
    let parts: Vec<_> = value.split('.').collect();
    (2..=3).contains(&parts.len()) && parts.iter().all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}
fn loader_tag(value: &str) -> Option<String> {
    let value = value.to_ascii_lowercase();
    ["fabric", "forge", "neoforge", "quilt", "liteloader", "rift", "bukkit", "paper", "spigot", "purpur", "folia", "velocity", "waterfall", "bungeecord", "sponge"].contains(&value.as_str()).then_some(value)
}
pub fn curseforge_file_facts(file: &Value) -> ExactFileMetadata {
    let hashes = file.get("hashes").and_then(Value::as_array);
    let sha1 = hashes.and_then(|rows| rows.iter().find(|r| r.get("algo").and_then(Value::as_u64) == Some(1))).and_then(|v| v.get("value")).and_then(Value::as_str).map(str::to_ascii_lowercase);
    let tags = strings(file.get("gameVersions"));
    let game_versions = tags.as_ref().map(|tags| tags.iter().filter(|v| release_version_tag(v)).cloned().collect());
    let loaders = tags.as_ref().map(|tags| tags.iter().filter_map(|v| loader_tag(v)).collect());
    ExactFileMetadata { sha1, size: file.get("fileLength").and_then(Value::as_u64), game_versions, loaders,
        dependencies: dependency_rows(file.get("dependencies"), true), ..Default::default() }
}

fn valid_hash(value: &str, length: usize) -> bool { value.len() == length && value.bytes().all(|b| b.is_ascii_hexdigit()) }
fn verified(facts: &ExactFileMetadata, sha1: &str, sha512: &str, size: u64) -> bool {
    if size == 0 || facts.size != Some(size) { return false }
    let mut matched = false;
    for (remote, local, length) in [(&facts.sha1, sha1, 40), (&facts.sha512, sha512, 128)] {
        if let Some(remote) = remote {
            if !valid_hash(remote, length) { return false }
            if !local.is_empty() {
                if !valid_hash(local, length) || !remote.eq_ignore_ascii_case(local) { return false }
                matched = true;
            }
        }
    }
    matched
}
pub fn verified_file_facts<'a>(provider: &'a ProviderMatch, sha1: &str, sha512: &str, size: u64) -> Option<&'a ExactFileMetadata> {
    let identified = !provider.project_id.is_empty() && match provider.provider {
        crate::mod_enrichment::Provider::Modrinth => provider.version_id.as_ref().is_some_and(|id| !id.is_empty()),
        crate::mod_enrichment::Provider::CurseForge => provider.file_id.as_ref().is_some_and(|id| !id.is_empty()),
    };
    provider.exact_file.as_ref().filter(|f| identified && verified(f, sha1, sha512, size))
}
/// Modrinth-first nondependency fields, with CurseForge filling gaps. Direct
/// dependencies used in diagnosis must come from a verified Modrinth version.
pub fn decide(matches: &[&ProviderMatch], sha1: &str, sha512: &str, size: u64, minecraft: &str, loader: Option<&str>) -> PlatformDecision {
    let mut out = PlatformDecision::default();
    let mut providers: Vec<_> = matches.iter().filter_map(|provider| verified_file_facts(provider, sha1, sha512, size).map(|facts| (*provider, facts))).collect();
    providers.sort_by_key(|(provider, _)| if provider.provider == crate::mod_enrichment::Provider::Modrinth { 0 } else { 1 });
    for (provider, facts) in providers {
        let name = provider.provider.as_str();
        out.verified_providers.push(name.into());
        if out.minecraft_compatible.is_none() {
            if let Some(versions) = facts.game_versions.as_ref().filter(|v| !v.is_empty()) {
                out.minecraft_compatible = Some(versions.iter().any(|v| v == minecraft)); out.minecraft_provider = Some(name.into());
            }
        }
        if out.loader_compatible.is_none() {
            if let (Some(target), Some(loaders)) = (loader, facts.loaders.as_ref().filter(|v| !v.is_empty() && v.iter().all(|t| loader_tag(t).is_some()))) {
                out.loader_compatible = Some(loaders.iter().any(|v| v.eq_ignore_ascii_case(target))); out.loader_provider = Some(name.into());
            }
        }
        if out.server_compatible.is_none() && matches!(facts.environment_scope.as_deref(), Some("file" | "version")) {
            out.server_compatible = match facts.environment.as_deref() {
                Some("client_only") => Some(false), Some("client_and_server" | "server_only" | "client_only_server_optional" | "client_or_server") => Some(true), _ => None,
            };
            if out.server_compatible.is_some() { out.side_provider = Some(name.into()); }
        }
        // CurseForge relations remain in provider metadata, not in diagnosis.
        if provider.provider != crate::mod_enrichment::Provider::Modrinth { continue }
        if let Some(dependencies) = &facts.dependencies {
            out.dependency_provider = Some(name.into());
            out.dependencies_complete = dependencies.iter().all(|dep| dep.kind != DependencyKind::Unknown);
            for dependency in dependencies {
                let sourced = SourcedDependency { provider: name.into(), project_id: dependency.project_id.clone(), version_id: dependency.version_id.clone(), kind: dependency.kind.clone(),
                    source_project_id: provider.project_id.clone(), source_version_id: provider.version_id.clone(), source_file_id: provider.file_id.clone() };
                out.dependencies.push(sourced);
            }
        }
    }
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct EffectiveMetadata {
    pub platform: PlatformDecision,
    pub compatible: Option<bool>,
    pub minecraft_compatible: Option<bool>,
    pub loader_compatible: Option<bool>,
    pub server_compatible: Option<bool>,
    pub incompatible_reason: Option<String>,
    pub environment: Option<crate::modmeta::ModEnvironment>,
    pub minecraft_source: String,
    pub loader_source: String,
    pub side_source: String,
    pub dependency_source: String,
    pub descriptor: Option<String>,
    pub jar_fallback_allowed: bool,
    /// Loader admission only, not proof of server functionality.
    pub server_loadable: Option<bool>,
    pub required_by: Vec<RequiredBy>,
    pub auto_disable: bool,
    pub filter_deferred: bool,
    #[serde(skip)]
    non_side_compatible: Option<bool>,
}
#[derive(Debug, Clone, Serialize)]
pub struct RequiredBy {
    pub file: String,
    pub dependency: String,
    pub source: String,
}
mod inventory;
#[cfg(test)]
mod inventory_tests;
pub use inventory::{assess_inventory, InventoryFile};
pub fn loader_name(loader: crate::modpack::ModLoaderType) -> &'static str {
    use crate::modpack::ModLoaderType::*;
    match loader { Fabric => "fabric", Forge => "forge", NeoForge => "neoforge", Quilt => "quilt" }
}
/// Platform file facts outrank local descriptors for compatibility and side.
/// Coherent descriptors may fill nondependency gaps; dependency evidence is platform-only.
pub fn assess(matches: &[&ProviderMatch], sha1: &str, sha512: &str, size: u64, local: &crate::modmeta::ModMetadata,
    minecraft: &str, loader: Option<crate::modpack::ModLoaderType>, loader_version: Option<&str>) -> EffectiveMetadata {
    use crate::modmeta::{ModEnvironment, RangeMatch};
    let mut platform = decide(matches, sha1, sha512, size, minecraft, loader.map(loader_name));
    let coherent = crate::modmeta::descriptor_matches_loader(local, loader);
    let conflict = |field: &str| platform.warnings.iter().any(|w| w.code == "platform_conflict" && w.field == field);
    let (mc_conflict, loader_conflict, side_conflict, dep_conflict) = (conflict("minecraft"), conflict("loader"), conflict("side"), conflict("dependencies"));
    let source = |known: bool, conflicted: bool, fallback: bool| if conflicted { "conflict" } else if known { "platform" } else if fallback { "jar_fallback" } else { "unknown" }.to_string();
    let local_mc = if coherent { local.mc_range.as_deref().and_then(|range| match crate::modmeta::version_range_verdict(range, minecraft) {
        RangeMatch::Match => Some(true), RangeMatch::NoMatch => Some(false), _ => None,
    }) } else { None };
    if platform.minecraft_compatible.is_some() && local_mc.is_some() && platform.minecraft_compatible != local_mc {
        let provider = if platform.minecraft_provider.as_deref() == Some("modrinth") { "Modrinth" } else { "CurseForge" };
        platform.warnings.push(MetadataWarning { code: "jar_platform_disagreement".into(), field: "minecraft".into(), message: format!("版本说明不同，采用 {provider} 记录") });
    }
    let mc = platform.minecraft_compatible.or_else(|| if mc_conflict { None } else { local_mc });
    let family = platform.loader_compatible.or_else(|| if loader_conflict { None } else { coherent.then_some(true) });
    let local_side = coherent.then_some(local.environment).flatten();
    // Loader admission is not evidence of server functionality.
    let server_loadable = if coherent { Some(local.environment != Some(ModEnvironment::Client)) } else { None };
    let side = platform.server_compatible.or_else(|| local_side.map(|side| side != ModEnvironment::Client));
    let environment = if let Some(server) = platform.server_compatible {
        if !server { Some(ModEnvironment::Client) } else {
            let label = matches.iter().filter(|p| Some(p.provider.as_str()) == platform.side_provider.as_deref()).filter_map(|p| verified_file_facts(p, sha1, sha512, size)).find_map(|f| f.environment.as_deref());
            match label { Some("server_only") => Some(ModEnvironment::Server), Some("client_and_server" | "client_only_server_optional" | "client_or_server") => Some(ModEnvironment::Both), _ => None }
        }
    } else { local_side };
    let mut reasons = Vec::new();
    if mc == Some(false) { reasons.push(if platform.minecraft_compatible.is_some() { format!("平台精确文件未标记支持 Minecraft {minecraft}") } else { format!("当前 Loader 的 Jar 描述要求 Minecraft {}", local.mc_range.as_deref().unwrap_or("未知")) }); }
    if family == Some(false) { reasons.push("平台精确文件未标记支持当前 Loader".into()); }
    let mut loader_range_known = true;
    if coherent {
        if let Some(range) = local.loader_range.as_deref() {
            match loader_version.map(|version| crate::modmeta::version_range_verdict(range, version)) {
                Some(RangeMatch::NoMatch) => reasons.push(format!("当前 Loader 的 Jar 描述要求加载器版本 {range}")),
                Some(RangeMatch::Match) => (), _ => loader_range_known = false,
            }
        }
    }
    let non_side_compatible = if !reasons.is_empty() { Some(false) } else if mc == Some(true) && family == Some(true) && loader_range_known { Some(true) } else { None };
    if side == Some(false) { reasons.push("仅客户端模组".into()); }
    // Direct-only analysis needs verified exact-file declarations, not a
    // recursively expanded presentation graph. Missing declarations stay unknown.
    platform.dependencies_complete &= !dep_conflict;
    let minecraft_source = source(platform.minecraft_compatible.is_some(), mc_conflict, local_mc.is_some());
    let loader_source = source(platform.loader_compatible.is_some(), loader_conflict, coherent);
    let side_source = source(platform.server_compatible.is_some(), side_conflict, local_side.is_some());
    let dependency_source = source(platform.dependency_provider.is_some(), dep_conflict, false);
    let platform_client = platform.server_compatible == Some(false) && platform.dependencies_complete;
    let compatible = if !reasons.is_empty() { Some(false) } else if mc == Some(true) && family == Some(true) && side == Some(true) && loader_range_known { Some(true) } else { None };
    EffectiveMetadata { platform, compatible, minecraft_compatible: mc, loader_compatible: family, server_compatible: side, incompatible_reason: (!reasons.is_empty()).then(|| reasons.join("；")), environment,
        minecraft_source, loader_source, side_source, dependency_source, descriptor: local.descriptor.clone(), jar_fallback_allowed: coherent, server_loadable, required_by: Vec::new(), non_side_compatible, auto_disable: platform_client && environment == Some(ModEnvironment::Client), filter_deferred: false }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mod_enrichment::Provider;
    use serde_json::json;
    fn provider(kind: Provider) -> ProviderMatch {
        ProviderMatch { provider: kind, project_id: "project".into(), version_id: Some("version".into()), file_id: Some("456".into()),
            exact_file: Some(ExactFileMetadata { sha1: Some("a".repeat(40)), size: Some(200), game_versions: Some(vec!["1.21.1".into()]), loaders: Some(vec!["neoforge".into()]),
                environment: Some("client_and_server".into()), environment_scope: Some("version".into()), dependencies: Some(Vec::new()), ..Default::default() }), ..Default::default() }
    }
    fn evaluate(matches: &[&ProviderMatch]) -> PlatformDecision { decide(matches, &"a".repeat(40), "", 200, "1.21.1", Some("neoforge")) }
    #[test]
    fn v3_canonical_fields_win_over_null_or_stale_legacy_aliases() {
        let mut version: Value = serde_json::from_str(include_str!("../testdata/modrinth-athena-3.1.2.json")).unwrap();
        let sha1 = "53014ceff1e10085609c16adbe246df51113bfe9";
        version["environment"] = Value::Null; version["game_versions"] = Value::Null;
        version["minecraft_mod"] = json!({"environment":"client_only","game_versions":["1.20.1"]});
        let facts = modrinth_file_facts(&version, "sha1", sha1).unwrap();
        assert_eq!(facts.environment.as_deref(), Some("client_only")); assert_eq!(facts.game_versions, Some(vec!["1.20.1".into()]));
        version["environment"] = json!("client_only"); version["minecraft_mod"]["environment"] = json!("client_only_server_optional");
        assert_eq!(modrinth_file_facts(&version, "sha1", sha1).unwrap().environment.as_deref(), Some("client_only_server_optional"));
    }
    #[test]
    fn athena_without_dependency_context_keeps_modrinth_client_classification() {
        use crate::{modmeta::{ModMetadata, ModEnvironment}, modpack::ModLoaderType};
        let version: Value = serde_json::from_str(include_str!("../testdata/modrinth-athena-3.1.2.json")).unwrap();
        let sha1 = "53014ceff1e10085609c16adbe246df51113bfe9";
        let mr = ProviderMatch { provider: Provider::Modrinth, project_id: "b1ZV3DIJ".into(), version_id: Some("mXJWSwbJ".into()), exact_file: modrinth_file_facts(&version, "sha1", sha1), ..Default::default() };
        let local = ModMetadata { descriptor: Some("fabric.mod.json".into()), mod_id: Some("athena".into()), environment: Some(ModEnvironment::Both), mc_range: Some(">=1.20".into()), ..Default::default() };
        let result = assess(&[&mr], sha1, "", 74370, &local, "1.20.1", Some(ModLoaderType::Fabric), Some("0.16.10"));
        assert_eq!(result.platform.server_compatible, Some(false), "preserve what the API really reported");
        assert_eq!(result.server_compatible, Some(false)); assert_eq!(result.environment, Some(ModEnvironment::Client));
        assert_eq!(result.server_loadable, Some(true)); assert!(result.auto_disable);
        assert!(result.platform.dependencies_complete, "direct declaration does not require a recursive graph");
        assert_eq!(result.side_source, "platform"); assert_ne!(result.dependency_source, "jar_fallback");
        assert_eq!(result.compatible, Some(false)); assert!(result.platform.warnings.is_empty());
    }

    #[test]
    fn platform_overrides_stale_jar_but_conflict_never_uses_jar_as_tiebreaker() {
        use crate::{modmeta::{ModMetadata, ModEnvironment}, modpack::ModLoaderType};
        let local = ModMetadata { descriptor: Some("META-INF/neoforge.mods.toml".into()), mod_id: Some("illager".into()), mc_range: Some("~1.20".into()), environment: Some(ModEnvironment::Client), ..Default::default() };
        let mr = provider(Provider::Modrinth);
        let result = assess(&[&mr], &"a".repeat(40), "", 200, &local, "1.21.1", Some(ModLoaderType::NeoForge), None);
        assert_eq!(result.compatible, Some(true)); assert_eq!(result.environment, Some(ModEnvironment::Both));
        assert_eq!(result.dependency_source, "platform");
        assert!(result.platform.warnings.iter().any(|w| w.code == "jar_platform_disagreement"));
        let mut cf = provider(Provider::CurseForge); cf.exact_file.as_mut().unwrap().game_versions = Some(vec!["1.20".into()]);
        let conflict = assess(&[&mr, &cf], &"a".repeat(40), "", 200, &local, "1.21.1", Some(ModLoaderType::NeoForge), None);
        assert_eq!(conflict.compatible, Some(true)); assert_eq!(conflict.minecraft_source, "platform");
        let unconfirmed = assess(&[], &"a".repeat(40), "", 200, &local, "1.21.1", Some(ModLoaderType::Fabric), None);
        assert_eq!(unconfirmed.compatible, None); assert!(!unconfirmed.jar_fallback_allowed);
        assert_eq!(unconfirmed.dependency_source, "unknown");
    }

    #[test]
    fn coherent_descriptors_fill_nondependency_gaps_but_never_dependencies() {
        use crate::{modmeta::{ModMetadata, ModEnvironment}, modpack::ModLoaderType};
        let local = ModMetadata { descriptor: Some("META-INF/neoforge.mods.toml".into()), mod_id: Some("local".into()),
            mc_range: Some("[1.21.1]".into()), environment: Some(ModEnvironment::Client), ..Default::default() };
        let mut matched = provider(Provider::Modrinth);
        let facts = matched.exact_file.as_mut().unwrap();
        facts.game_versions = None; facts.loaders = None; facts.environment = None; facts.dependencies = None;
        for matches in [vec![], vec![&matched]] {
            let result = assess(&matches, &"a".repeat(40), "", 200, &local, "1.21.1", Some(ModLoaderType::NeoForge), Some("1"));
            assert_eq!(result.compatible, Some(false)); assert_eq!(result.minecraft_compatible, Some(true));
            assert_eq!(result.loader_compatible, Some(true)); assert_eq!(result.server_compatible, Some(false));
            assert_eq!(result.environment, Some(ModEnvironment::Client)); assert_eq!(result.server_loadable, Some(false));
            assert_eq!(result.minecraft_source, "jar_fallback"); assert_eq!(result.loader_source, "jar_fallback");
            assert_eq!(result.side_source, "jar_fallback"); assert_eq!(result.dependency_source, "unknown");
            assert!(result.jar_fallback_allowed); assert_eq!(result.descriptor, local.descriptor);
            assert!(!result.platform.dependencies_complete); assert!(result.platform.dependencies.is_empty());
        }
    }

    #[test]
    fn coherent_jar_loader_version_requirement_is_preserved() {
        use crate::{modmeta::{ModMetadata, ModEnvironment}, modpack::ModLoaderType};
        let local = ModMetadata { mod_id: Some("example".into()), descriptor: Some("META-INF/neoforge.mods.toml".into()),
            mc_range: Some("[1.0]".into()), loader_range: Some("[99,)".into()), environment: Some(ModEnvironment::Client), ..Default::default() };
        let matched = provider(Provider::Modrinth);
        let result = assess(&[&matched], &"a".repeat(40), "", 200, &local, "1.21.1", Some(ModLoaderType::NeoForge), Some("1"));
        assert_eq!(result.minecraft_compatible, Some(true)); assert_eq!(result.compatible, Some(false));
        assert!(result.jar_fallback_allowed); assert!(result.incompatible_reason.as_ref().unwrap().contains("99"));
        assert!(result.platform.warnings.iter().any(|w| w.code == "jar_platform_disagreement"));
    }

    #[test]
    fn exact_modrinth_declaration_is_authoritative_even_when_empty() {
        use crate::modmeta::ModMetadata;
        let mr = provider(Provider::Modrinth);
        let mut cf = provider(Provider::CurseForge);
        cf.exact_file.as_mut().unwrap().dependencies = Some(vec![PlatformDependency {
            project_id: Some("cf-library".into()), version_id: None, kind: DependencyKind::Required,
        }]);
        for graph in [None, Some(crate::platform_dependencies::Graph { complete: false, conflicts: 1, ..Default::default() })] {
            cf.dependency_graph = graph;
            let result = assess(&[&mr, &cf], &"a".repeat(40), "", 200, &ModMetadata::default(), "1.21.1", None, None);
            assert!(result.platform.dependencies_complete);
            assert!(result.platform.dependencies.is_empty());
            assert_eq!(result.platform.dependency_provider.as_deref(), Some("modrinth"));
        }
        let mut mr = mr;
        mr.exact_file.as_mut().unwrap().dependencies = Some(vec![PlatformDependency {
            project_id: Some("mr-lib".into()), version_id: None, kind: DependencyKind::Required,
        }]);
        let result = evaluate(&[&cf, &mr]);
        assert_eq!(result.dependencies.len(), 1);
        assert_eq!(result.dependencies[0].project_id.as_deref(), Some("mr-lib"));
        assert_eq!(result.dependencies[0].provider, "modrinth");
    }

    #[test]
    fn modrinth_selects_exact_nonprimary_bytes_and_file_side_not_filename_or_project() {
        let a = "a".repeat(40); let b = "b".repeat(40);
        let version = json!({"game_versions":["1.21.1"],"loaders":["neoforge"],"environment":"client_and_server","dependencies":[],"files":[
            {"filename":"same.jar","primary":true,"hashes":{"sha1":a},"size":100,"environment":"server_only"},
            {"filename":"same.jar","primary":false,"hashes":{"sha1":b},"size":200,"environment":"client_only"}
        ]});
        let facts = modrinth_file_facts(&version, "sha1", &b).unwrap();
        assert_eq!(facts.size, Some(200)); assert_eq!(facts.environment.as_deref(), Some("client_only"));
        assert_eq!(facts.environment_scope.as_deref(), Some("file"));
        assert!(modrinth_file_facts(&version, "sha1", &"c".repeat(40)).is_none());
    }
    #[test]
    fn identity_requires_hash_and_size_not_murmur_or_project_labels() {
        let mut matched = provider(Provider::CurseForge);
        matched.server_side = Some("unsupported".into());
        let facts = matched.exact_file.as_mut().unwrap(); facts.sha1 = None;
        let unknown = evaluate(&[&matched]);
        assert_eq!(unknown.server_compatible, None); assert!(unknown.verified_providers.is_empty());
        matched.exact_file.as_mut().unwrap().sha1 = Some("b".repeat(40));
        assert!(evaluate(&[&matched]).verified_providers.is_empty());
        matched.exact_file.as_mut().unwrap().sha1 = Some("a".repeat(40));
        matched.exact_file.as_mut().unwrap().size = Some(199);
        assert!(evaluate(&[&matched]).verified_providers.is_empty());
    }
    #[test]
    fn modrinth_fields_take_priority_and_curseforge_only_fills_gaps() {
        let mr = provider(Provider::Modrinth); let mut cf = provider(Provider::CurseForge);
        let facts = cf.exact_file.as_mut().unwrap(); facts.game_versions = Some(vec!["1.20.1".into()]); facts.environment = Some("client_only".into());
        let result = evaluate(&[&mr, &cf]);
        assert_eq!(result.minecraft_compatible, Some(true)); assert_eq!(result.server_compatible, Some(true));
        assert_eq!(result.minecraft_provider.as_deref(), Some("modrinth"));
        assert_eq!(result.loader_compatible, Some(true));
        assert!(result.warnings.is_empty());
        assert_eq!(result, evaluate(&[&mr, &cf]));
    }
    #[test]
    fn missing_dependency_field_is_not_empty_and_other_provider_can_supply_fields() {
        let mut mr = provider(Provider::Modrinth); let cf = provider(Provider::CurseForge);
        mr.exact_file.as_mut().unwrap().dependencies = None;
        mr.exact_file.as_mut().unwrap().loaders = None;
        let unknown = evaluate(&[&mr, &cf]);
        assert!(!unknown.dependencies_complete); assert!(unknown.dependencies.is_empty());
        assert!(unknown.dependency_provider.is_none());
        assert_eq!(unknown.loader_provider.as_deref(), Some("curseforge")); assert_eq!(unknown.loader_compatible, Some(true));
        assert!(unknown.warnings.is_empty());
        mr.exact_file.as_mut().unwrap().dependencies = Some(vec![]);
        assert!(evaluate(&[&mr, &cf]).dependencies_complete);
    }
    #[test]
    fn curseforge_relations_keep_project_namespace_and_do_not_invent_version_ranges() {
        let facts = curseforge_file_facts(&json!({"fileLength":200,"hashes":[{"algo":1,"value":"a".repeat(40)}],"gameVersions":["NeoForge","1.21.1","Java 21"],
            "dependencies":[{"modId":123,"relationType":3},{"modId":456,"relationType":1},{"modId":789,"relationType":5}]}));
        assert_eq!(facts.loaders.as_ref().unwrap(), &["neoforge"]); assert_eq!(facts.game_versions.as_ref().unwrap(), &["1.21.1"]);
        let rows = facts.dependencies.as_ref().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].kind, DependencyKind::Required);
        assert_eq!(rows[1].kind, DependencyKind::Embedded);
        assert_eq!(rows[2].kind, DependencyKind::Incompatible);
        assert!(rows.iter().all(|d| d.version_id.is_none()));
        let mut cf = provider(Provider::CurseForge); cf.exact_file = Some(facts);
        let result = evaluate(&[&cf]);
        assert!(result.dependencies.is_empty() && !result.dependencies_complete);
        assert!(result.dependency_provider.is_none());
    }
    #[test]
    fn malformed_dependency_and_unknown_relation_preserve_uncertainty() {
        let malformed = json!({"dependencies":[{"modId":123,"relationType":3},{"relationType":3}]});
        assert!(curseforge_file_facts(&malformed).dependencies.is_none());
        let mut matched = provider(Provider::Modrinth);
        matched.exact_file.as_mut().unwrap().dependencies = Some(vec![PlatformDependency { project_id: Some("123".into()), version_id: None, kind: DependencyKind::Unknown }]);
        assert!(!evaluate(&[&matched]).dependencies_complete);
    }
}
