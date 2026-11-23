//! Shared, reusable mod-jar metadata parsing.
//!
//! This module extracts the metadata readers that the installer already uses
//! (`installer/staging.rs`) into one place so the mods API can report the same
//! facts without re-implementing (and drifting from) them. `staging.rs` cannot
//! yet be refactored onto these helpers without touching installer internals, so
//! for now the parsing behaviour is intentionally duplicated here and kept
//! byte-for-byte compatible where it matters:
//!
//! * `fabric.mod.json` is parsed LENIENTLY, exactly like Fabric Loader: raw
//!   control characters inside string literals (a newline in a description is
//!   common) are escaped before `serde_json` sees them. A strict parse would
//!   silently treat perfectly loadable mods as unreadable.
//! * Forge/NeoForge `META-INF/mods.toml` and `META-INF/neoforge.mods.toml`.
//! * Legacy `mcmod.info` (Minecraft 1.7.10/1.12.2).
//! * Jar-in-jar (JiJ) bundles are followed only to collect the ids they provide
//!   (`fabric.mod.json` `jars[].file`, Forge `META-INF/jarjar/metadata.json`),
//!   never to extract anything to disk.
//!
//! Every read is bounded by [`MAX_MOD_METADATA_BYTES`]; a missing or oversized
//! entry is treated as absent, never guessed at. A jar with no recognisable
//! metadata still returns a [`ModMetadata`] with `parse_error` set: callers must
//! never hide an unreadable file from the user.
//!
//! Version predicates are checked with explicit Match/NoMatch/Unknown evidence:
//! Fabric suffixes and prereleases remain significant, build metadata does not,
//! and unsupported or malformed ranges never become an assumed match. Numeric
//! Maven intervals/unions are supported; uncertain qualifier ordering stays unknown.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::io::{Read, Seek};
use std::path::Path;

/// Upper bound for any single embedded metadata entry (manifest, nested jar,
/// class file). Matches the installer's bound so both readers agree.
pub const MAX_MOD_METADATA_BYTES: u64 = 8 * 1024 * 1024;

/// The declared side a mod runs on, when it declares one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModEnvironment {
    Client,
    Server,
    Both,
}

/// One named dependency (a `depends`/`recommends`/`breaks` entry) with its
/// optional version requirement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModDependencyRef {
    pub mod_id: String,
    pub version_range: Option<String>,
}

/// Explicit diagnostic evidence of a nested descriptor's own required edge.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NestedDependencyDeclarer {
    pub mod_id: String,
    pub version_range: Option<String>,
    pub declarer_mod_id: String,
}

/// Root descriptor evidence for relationship displays only. Never a server-policy input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayDependency {
    pub mod_id: String,
    pub version_range: Option<String>,
    pub kind: String,
    pub side: Option<ModEnvironment>,
}

/// One id a jar makes available, together with the mod that declares it and how
/// deep the declaration sits.
///
/// Dependency resolution must point at the *declaring* mod, never at whatever
/// jar happened to carry it: a jar-in-jar bundle (e.g. `coroutil` ships a
/// nested Fabric API) declares the nested mod's own id and version, and that
/// nested mod is the real provider. `depth` lets callers prefer a direct
/// declaration (`0` own id, `1` top-level `provides`) over a nested one (`2`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProvidedId {
    /// The id being provided.
    pub id: String,
    /// The mod id of the metadata block that declares `id`.
    pub provider_mod_id: String,
    /// The version declared by that metadata block.
    pub provider_version: Option<String>,
    /// `0` own primary id, `1` top-level `provides`, `2` nested (jar-in-jar).
    pub depth: u8,
}

/// Everything this MVP knows about one mod jar.
///
/// Fields are optional because legacy or unusual jars genuinely do not declare
/// them; a missing value is surfaced as `None`/`null`, never invented.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ModMetadata {
    /// Actual selected descriptor; old cache rows without provenance are unknown.
    #[serde(default)]
    pub descriptor: Option<String>,
    pub mod_id: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub authors: Vec<String>,
    pub description: Option<String>,
    pub environment: Option<ModEnvironment>,
    /// Root Forge-family declarations before dedicated-server filtering. Old rows have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_dependencies: Option<Vec<DisplayDependency>>,
    /// Explicit Fabric diagnostic only. Never used for dedicated-server policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_provider_inventory: Option<ClientProviderInventory>,
    /// Server-visible declarations, including bounded declared jar-in-jar mods.
    #[serde(default)]
    pub server_dependencies: Option<Vec<ModDependencyRef>>,
    /// None for legacy reports, descriptor-only reads, incomplete traversal or attribution budget overflow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested_dependency_declarers: Option<Vec<NestedDependencyDeclarer>>,
    #[serde(default)]
    pub server_provided: Option<Vec<ProvidedId>>,
    /// Root language declarations; None is legacy/unreadable, Some([]) is known empty.
    #[serde(default)]
    pub language_requirements: Option<Vec<(String, String)>>,
    /// Complete server-visible root and declared nested language requirements.
    #[serde(default)]
    pub server_language_requirements: Option<Vec<(String, String)>>,
    /// A custom/duplicate language provider exists in this root or declared nested jars.
    /// Its executable name()/version() contract is not inferred from the filename.
    #[serde(default)]
    pub server_has_language_providers: bool,
    #[serde(default)]
    pub server_facts_complete: bool,
    #[serde(default)]
    pub server_fact_issues: Vec<String>,
    pub depends: Vec<ModDependencyRef>,
    pub recommends: Vec<ModDependencyRef>,
    pub breaks: Vec<ModDependencyRef>,
    pub provides: Vec<String>,
    pub nested_jars: Vec<String>,
    pub mc_range: Option<String>,
    pub loader_range: Option<String>,
    /// Set when the jar has no recognisable metadata (or cannot be read). The
    /// file is still reported; this explains why its fields are empty.
    pub parse_error: Option<String>,
}

mod library;
/// Explicit loader-library metadata, not an inferred mod identity.
pub fn is_declared_library(meta: &ModMetadata) -> bool {
    meta.descriptor.as_deref()==Some("META-INF/MANIFEST.MF") && meta.mod_id.is_none()
}
mod module_services;
/// Inspect actual Module.provides declarations, not ordinary module/API references.
/// Malformed or unsupported module descriptors remain conservatively unknown.
pub(crate) fn module_declares_language_provider<R: Read + Seek>(archive: &mut zip::ZipArchive<R>) -> bool {
    let modules: Vec<_> = archive.file_names().filter(|name| *name == "module-info.class" || name.starts_with("META-INF/versions/") && name.ends_with("/module-info.class")).map(str::to_owned).collect();
    if modules.len() > 16 { return true; }
    for name in modules {
        let Ok(file) = archive.by_name(&name) else { return true };
        if file.size() > 64 * 1024 { return true; }
        let mut bytes = Vec::new();
        if file.take(64 * 1024 + 1).read_to_end(&mut bytes).is_err() || bytes.len() > 64 * 1024 { return true; }
        if module_services::language_provider(&bytes).unwrap_or(true) { return true; }
    }
    false
}
mod client_inventory;
pub use client_inventory::ClientProviderInventory;
mod server_facts;
/// Read metadata from a jar on disk. Never panics and never returns an error:
/// an unreadable jar yields a defaulted value with `parse_error` set.
pub fn read_mod_metadata(jar_path: &Path) -> ModMetadata {
    read_mod_metadata_for_loader(jar_path, None)
}

/// Read only the selected descriptor. Server dependency traversal belongs to
/// explicit diagnostics, not metadata synchronisation.
pub fn read_mod_info_for_loader(jar_path: &Path, loader: Option<crate::modpack::ModLoaderType>) -> ModMetadata {
    let file = match std::fs::File::open(jar_path) {
        Ok(file) => file,
        Err(error) => return fallback(jar_path, format!("无法打开模组文件: {error}")),
    };
    match zip::ZipArchive::new(file) {
        Ok(mut archive) => parse_archive(&mut archive, jar_path, loader),
        Err(error) => fallback(jar_path, format!("无法读取 Jar 归档: {error}")),
    }
}

pub fn read_mod_metadata_for_loader(jar_path: &Path, loader: Option<crate::modpack::ModLoaderType>) -> ModMetadata {
    read_archive_facts(jar_path, loader, false)
}

/// Explicit diagnostic operation only. Cache refresh, GET and policy readers do
/// not traverse client-side archives or require this display evidence.
pub fn read_diagnostic_metadata(jar_path: &Path, loader: Option<crate::modpack::ModLoaderType>) -> ModMetadata {
    let mut metadata = read_archive_facts(jar_path, loader, true);
    // An unreadable root archive is an attempted but incomplete inventory.
    if loader == Some(crate::modpack::ModLoaderType::Fabric) && metadata.client_provider_inventory.is_none() {
        metadata.client_provider_inventory = Some(ClientProviderInventory { complete: false, provided: Vec::new() });
    }
    metadata
}

fn read_archive_facts(jar_path: &Path, loader: Option<crate::modpack::ModLoaderType>, diagnostic: bool) -> ModMetadata {
    let file = match std::fs::File::open(jar_path) {
        Ok(file) => file,
        Err(error) => return fallback(jar_path, format!("无法打开模组文件: {error}")),
    };
    match zip::ZipArchive::new(file) {
        Ok(mut archive) => {
            let mut metadata = parse_archive(&mut archive, jar_path, loader);
            if diagnostic && loader == Some(crate::modpack::ModLoaderType::Fabric) {
                metadata.client_provider_inventory = Some(client_inventory::collect(&mut archive));
            }
            if loader.is_some() {
                let facts = server_facts::collect(&mut archive, &metadata, loader);
                metadata.server_dependencies = Some(facts.dependencies);
                metadata.nested_dependency_declarers = facts.nested_declarers;
                metadata.server_provided = Some(facts.provided);
                metadata.server_language_requirements = Some(facts.languages);
                metadata.server_has_language_providers = facts.has_language_providers;
                metadata.server_facts_complete = facts.complete;
                metadata.server_fact_issues = facts.issues;
            }
            metadata
        },
        Err(error) => fallback(jar_path, format!("无法读取 Jar 归档: {error}")),
    }
}

/// A jar can contain stale descriptors for another loader (for example the
/// NeoForge Illager Warship jar bundles an old Fabric 1.20 descriptor).
pub(crate) fn metadata_entries(loader: Option<crate::modpack::ModLoaderType>) -> [&'static str; 3] {
    use crate::modpack::ModLoaderType::*;
    match loader {
        Some(NeoForge) => ["META-INF/neoforge.mods.toml", "META-INF/mods.toml", "fabric.mod.json"],
        Some(Forge) => ["META-INF/mods.toml", "META-INF/neoforge.mods.toml", "fabric.mod.json"],
        _ => ["fabric.mod.json", "META-INF/mods.toml", "META-INF/neoforge.mods.toml"],
    }
}

/// A fallback descriptor for a different loader is display data, not authority.
pub fn descriptor_matches_loader(meta: &ModMetadata, loader: Option<crate::modpack::ModLoaderType>) -> bool {
    use crate::modpack::ModLoaderType::*;
    if meta.parse_error.is_some() || meta.mod_id.is_none() { return false }
    matches!((loader, meta.descriptor.as_deref()),
        (Some(Fabric), Some("fabric.mod.json")) |
        (Some(Forge), Some("META-INF/mods.toml" | "mcmod.info")) |
        (Some(NeoForge), Some("META-INF/neoforge.mods.toml" | "META-INF/mods.toml")))
}

fn parse_archive<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, jar_path: &Path, loader: Option<crate::modpack::ModLoaderType>) -> ModMetadata {
    for meta in metadata_entries(loader) {
        if meta == "fabric.mod.json" {
            if let Some(bytes) = read_bounded_entry(archive, meta) {
                return match parse_fabric_mod_json(&bytes) {
                    Some(value) => parse_fabric(&value, archive),
                    None => fallback(jar_path, "fabric.mod.json 无法解析".into()),
                };
            }
            continue;
        }
        if let Some(bytes) = read_bounded_entry(archive, meta) {
            let text = match std::str::from_utf8(&bytes) {
                Ok(text) => text,
                Err(_) => return fallback(jar_path, format!("{meta} 不是合法的 UTF-8")),
            };
            let value: toml::Value = match toml::from_str(text) {
                Ok(value) => value,
                Err(error) => return fallback(jar_path, format!("{meta} 解析失败: {error}")),
            };
            let mut parsed = parse_forge(&value, archive);
            parsed.descriptor = Some(meta.into());
            return parsed;
        }
    }

    if let Some(bytes) = read_bounded_entry(archive, "mcmod.info") {
        return match serde_json::from_slice::<serde_json::Value>(&bytes) {
            Ok(value) => parse_mcmod_info(&value),
            Err(error) => fallback(jar_path, format!("mcmod.info 解析失败: {error}")),
        };
    }

    if let Some(metadata)=library::read(archive,jar_path,loader) { return metadata; }
    fallback(
        jar_path,
        "未找到可识别的模组元数据（fabric.mod.json / mods.toml / neoforge.mods.toml / mcmod.info）".into(),
    )
}

fn fallback(jar_path: &Path, reason: String) -> ModMetadata {
    ModMetadata {
        name: jar_stem(jar_path),
        parse_error: Some(reason),
        ..ModMetadata::default()
    }
}

/// The enabled-filename stem of a jar (without the `.jar` extension), used as a
/// display fallback when no metadata is readable.
pub fn jar_stem(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy();
    let base = name
        .strip_suffix(".jar")
        .or_else(|| name.strip_suffix(".jar.disabled"))
        .or_else(|| name.strip_suffix(".jar.client-only-disabled"))
        .unwrap_or(&name);
    let base = base.trim_end_matches(".jar");
    if base.is_empty() {
        None
    } else {
        Some(base.to_string())
    }
}

// ---------------------------------------------------------------------------
// Fabric
// ---------------------------------------------------------------------------

fn parse_fabric<R: Read + Seek>(value: &serde_json::Value, archive: &mut zip::ZipArchive<R>) -> ModMetadata {
    let mod_id = string_field(value, "id");
    let name = string_field(value, "name").or_else(|| mod_id.clone());
    let version = string_field(value, "version");
    let description = string_or_localized(value.get("description"));
    let authors = fabric_authors(value.get("authors"));
    let environment = value
        .get("environment")
        .and_then(serde_json::Value::as_str)
        .and_then(|env| match env {
            "client" => Some(ModEnvironment::Client),
            "server" => Some(ModEnvironment::Server),
            "*" => Some(ModEnvironment::Both),
            _ => None,
        });

    let depends = fabric_dependency_map(value.get("depends"));
    let recommends = fabric_dependency_map(value.get("recommends"));
    let breaks = fabric_dependency_map(value.get("breaks"))
        .into_iter()
        .chain(fabric_dependency_map(value.get("conflicts")))
        .collect();
    let provides = string_array(value.get("provides"));

    let mut nested_jars = Vec::new();
    if let Some(jars) = value.get("jars").and_then(serde_json::Value::as_array) {
        for nested in jars {
            if let Some(path) = nested.get("file").and_then(serde_json::Value::as_str) {
                nested_jars.push(path.to_string());
            }
        }
    }
    let _ = archive; // Fabric nested metadata is read on demand by `read_mod_provided_ids`.

    let mc_range = depends
        .iter()
        .find(|dep| dep.mod_id.eq_ignore_ascii_case("minecraft"))
        .and_then(|dep| dep.version_range.clone());
    let loader_range = depends
        .iter()
        .find(|dep| dep.mod_id.eq_ignore_ascii_case("fabricloader"))
        .and_then(|dep| dep.version_range.clone());

    ModMetadata {
        descriptor: Some("fabric.mod.json".into()),
        display_dependencies: None,
        mod_id,
        name,
        version,
        authors,
        description,
        environment,
        client_provider_inventory: None,
        nested_dependency_declarers: None,
        server_dependencies: None, server_provided: None, server_facts_complete: false, server_fact_issues: Vec::new(),
        language_requirements: Some(Vec::new()), server_language_requirements: None,
        server_has_language_providers: false,
        depends,
        recommends,
        breaks,
        provides,
        nested_jars,
        mc_range,
        loader_range,
        parse_error: (value.get("environment").is_some() && environment.is_none()).then(|| "fabric.mod.json 的 environment 无效".into()),
    }
}

fn fabric_dependency_map(value: Option<&serde_json::Value>) -> Vec<ModDependencyRef> {
    let Some(map) = value.and_then(serde_json::Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (mod_id, requirement) in map {
        let version_range = match requirement {
            serde_json::Value::String(text) => Some(text.clone()),
            serde_json::Value::Array(parts) => {
                let joined: Vec<String> = parts
                    .iter()
                    .filter_map(|part| part.as_str().map(str::to_string))
                    .collect();
                if joined.is_empty() {
                    None
                } else {
                    Some(joined.join(" || "))
                }
            }
            _ => None,
        };
        out.push(ModDependencyRef {
            mod_id: mod_id.clone(),
            version_range,
        });
    }
    out.sort_by(|a, b| a.mod_id.cmp(&b.mod_id));
    out
}

fn fabric_authors(value: Option<&serde_json::Value>) -> Vec<String> {
    let Some(array) = value.and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    array
        .iter()
        .filter_map(|author| match author {
            serde_json::Value::String(name) => Some(name.clone()),
            serde_json::Value::Object(map) => map
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            _ => None,
        })
        .collect()
}

fn string_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

fn string_or_localized(value: Option<&serde_json::Value>) -> Option<String> {
    match value {
        Some(serde_json::Value::String(text)) => non_empty(text),
        Some(serde_json::Value::Object(map)) => map
            .get("en_us")
            .or_else(|| map.values().next())
            .and_then(serde_json::Value::as_str)
            .and_then(non_empty),
        _ => None,
    }
}

fn string_array(value: Option<&serde_json::Value>) -> Vec<String> {
    value
        .and_then(serde_json::Value::as_array)
        .map(|array| {
            array
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn non_empty(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

// ---------------------------------------------------------------------------
// Forge / NeoForge
// ---------------------------------------------------------------------------

fn forge_language_requirements(value: &toml::Value) -> Result<Vec<(String, String)>, String> {
    match (value.get("modLoader"), value.get("loaderVersion")) {
        (None, None) => Ok(Vec::new()),
        (Some(language), Some(range)) => {
            let language = language.as_str().filter(|s| !s.trim().is_empty()).ok_or("modLoader 格式无效")?;
            if language.len() > 128 { return Err("modLoader 声明超过长度预算".into()); }
            let range = range.as_str().filter(|s| !s.trim().is_empty()).ok_or("loaderVersion 格式无效")?;
            if range.len() > 1024 { return Err("loaderVersion 声明超过长度预算".into()); }
            Ok(vec![(language.to_owned(), range.to_owned())])
        }
        _ => Err("modLoader/loaderVersion 声明不完整".into()),
    }
}
fn parse_forge<R: Read + Seek>(value: &toml::Value, archive: &mut zip::ZipArchive<R>) -> ModMetadata {
    let mods = value
        .get("mods")
        .and_then(toml::Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mod_id = mods
        .first()
        .and_then(|entry| entry.get("modId"))
        .and_then(toml::Value::as_str)
        .map(str::to_string);
    let name = mods
        .first()
        .and_then(|entry| entry.get("displayName"))
        .and_then(toml::Value::as_str)
        .map(str::to_string)
        .or_else(|| mod_id.clone());
    let version = mods
        .first()
        .and_then(|entry| entry.get("version"))
        .and_then(toml::Value::as_str)
        .and_then(|version| if version.contains("${") { None } else { non_empty(version) });
    let description = mods
        .first()
        .and_then(|entry| entry.get("description"))
        .and_then(toml::Value::as_str)
        .and_then(|text| if text.contains("${") { None } else { non_empty(text) });
    let authors = mods
        .first()
        .map(|entry| forge_authors(entry.get("authors")))
        .unwrap_or_default();
    let environment = forge_environment(&mods);

    let mut provides: Vec<String> = mods
        .iter()
        .filter_map(|entry| entry.get("modId").and_then(toml::Value::as_str))
        .map(str::to_string)
        .collect();
    provides.sort();
    provides.dedup();

    let (depends, recommends, breaks, mc_range, loader_range, display_dependencies) = forge_dependencies(value);

    let mut nested_jars = Vec::new();
    if let Some(bytes) = read_bounded_entry(archive, "META-INF/jarjar/metadata.json") {
        if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            if let Some(jars) = json.get("jars").and_then(serde_json::Value::as_array) {
                for nested in jars {
                    if let Some(path) = nested.get("path").and_then(serde_json::Value::as_str) {
                        nested_jars.push(path.to_string());
                    }
                }
            }
        }
    }

    ModMetadata {
        descriptor: None, // The archive reader records Forge vs NeoForge.
        display_dependencies: Some(display_dependencies),
        mod_id,
        name,
        version,
        authors,
        description,
        environment: Some(environment),
        client_provider_inventory: None,
        nested_dependency_declarers: None,
        server_dependencies: None, server_provided: None, server_facts_complete: false, server_fact_issues: Vec::new(),
        language_requirements: forge_language_requirements(value).ok(), server_language_requirements: None,
        server_has_language_providers: false,
        depends,
        recommends,
        breaks,
        provides,
        nested_jars,
        mc_range,
        loader_range,
        parse_error: forge_language_requirements(value).err(),
    }
}

fn forge_authors(value: Option<&toml::Value>) -> Vec<String> {
    match value {
        Some(toml::Value::String(text)) => text
            .split(',')
            .map(str::trim)
            .filter(|author| !author.is_empty())
            .map(str::to_string)
            .collect(),
        Some(toml::Value::Array(array)) => array
            .iter()
            .filter_map(toml::Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

fn forge_environment(mods: &[toml::Value]) -> ModEnvironment {
    if mods.is_empty() {
        return ModEnvironment::Both;
    }
    let side_of = |entry: &toml::Value| -> Option<&'static str> {
        if entry
            .get("clientSideOnly")
            .and_then(toml::Value::as_bool)
            .unwrap_or(false)
        {
            return Some("client");
        }
        match entry.get("side").and_then(toml::Value::as_str) {
            Some(side) if side.eq_ignore_ascii_case("client") => Some("client"),
            Some(side) if side.eq_ignore_ascii_case("server") => Some("server"),
            _ => None,
        }
    };
    let sides: Vec<Option<&str>> = mods.iter().map(side_of).collect();
    if sides.iter().all(|side| *side == Some("client")) {
        ModEnvironment::Client
    } else if sides.iter().all(|side| *side == Some("server")) {
        ModEnvironment::Server
    } else {
        ModEnvironment::Both
    }
}

type ForgeDeps = (
    Vec<ModDependencyRef>,
    Vec<ModDependencyRef>,
    Vec<ModDependencyRef>,
    Option<String>,
    Option<String>,
    Vec<DisplayDependency>,
);

fn forge_dependencies(value: &toml::Value) -> ForgeDeps {
    let mut depends = Vec::new();
    let mut recommends = Vec::new();
    let mut breaks = Vec::new();
    let mut mc_range = None;
    let mut loader_range = None;
    let mut display = Vec::new();

    visit_forge_dependencies(value, |_, mod_id, range, kind, side, server_visible| {
        let version_range = range.map(str::to_owned);
        display.push(DisplayDependency {
            mod_id: mod_id.into(), version_range: version_range.clone(), kind: kind.into(), side,
        });
        if !server_visible { return; }
        let policy_list = match kind { "required" => &mut depends, "incompatible" => &mut breaks, _ => &mut recommends };
        policy_list.push(ModDependencyRef { mod_id: mod_id.into(), version_range: version_range.clone() });
        if mod_id.eq_ignore_ascii_case("minecraft") && mc_range.is_none() {
            mc_range = version_range.clone();
        }
        if (mod_id.eq_ignore_ascii_case("forge") || mod_id.eq_ignore_ascii_case("neoforge")) && loader_range.is_none() {
            loader_range = version_range;
        }
    });
    for list in [&mut depends, &mut recommends, &mut breaks] {
        list.sort_by(|a, b| a.mod_id.cmp(&b.mod_id));
    }
    (depends, recommends, breaks, mc_range, loader_range, display)
}

// ---------------------------------------------------------------------------
// Iterate the same side/kind-filtered declarations for policy and diagnostic attribution.
fn visit_forge_dependencies(value: &toml::Value, mut visit: impl FnMut(&str, &str, Option<&str>, &str, Option<ModEnvironment>, bool)) {
    let Some(table) = value.get("dependencies").and_then(toml::Value::as_table) else {
        return;
    };
    for (owner, entries) in table {
        let mods = value.get("mods").and_then(toml::Value::as_array);
        let skip_server_owner = mods.is_some_and(|mods| {
            mods.iter().any(|m| forge_environment(std::slice::from_ref(m)) != ModEnvironment::Client)
                && mods.iter().any(|m| m.get("modId").and_then(toml::Value::as_str) == Some(owner.as_str())
                    && forge_environment(std::slice::from_ref(m)) == ModEnvironment::Client)
        });
        let Some(entries) = entries.as_array() else {
            continue;
        };
        for dep in entries {
            let side = dep.get("side").and_then(toml::Value::as_str).and_then(|side| {
                if side.eq_ignore_ascii_case("client") { Some(ModEnvironment::Client) }
                else if side.eq_ignore_ascii_case("server") { Some(ModEnvironment::Server) }
                else if side.eq_ignore_ascii_case("both") { Some(ModEnvironment::Both) }
                else { None }
            });
            let Some(mod_id) = dep.get("modId").and_then(toml::Value::as_str) else {
                continue;
            };
            let version_range = dep
                .get("versionRange")
                .and_then(toml::Value::as_str);
            let mandatory = dep
                .get("mandatory")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false);
            let kind = dep
                .get("type")
                .and_then(toml::Value::as_str)
                .map(str::to_ascii_lowercase);
            let kind = match kind.as_deref() {
                Some("required") => "required",
                None if mandatory => "required",
                Some("incompatible" | "discouraged") => "incompatible",
                _ => "optional",
            };
            visit(owner, mod_id, version_range, kind, side, !skip_server_owner && side != Some(ModEnvironment::Client));
        }
    }
}

// ---------------------------------------------------------------------------
// Legacy mcmod.info
// ---------------------------------------------------------------------------

fn parse_mcmod_info(value: &serde_json::Value) -> ModMetadata {
    let entry = value
        .as_array()
        .and_then(|array| array.first())
        .or_else(|| {
            value
                .get("modList")
                .and_then(serde_json::Value::as_array)
                .and_then(|array| array.first())
        })
        .unwrap_or(value);

    let mod_id = entry.get("modid").and_then(serde_json::Value::as_str).map(str::to_string);
    let name = entry
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .or_else(|| mod_id.clone());
    let version = entry
        .get("version")
        .and_then(serde_json::Value::as_str)
        .and_then(non_empty);
    let description = entry
        .get("description")
        .and_then(serde_json::Value::as_str)
        .and_then(non_empty);
    let authors = entry
        .get("authorList")
        .and_then(serde_json::Value::as_array)
        .map(|array| {
            array
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let mc_range = entry
        .get("mcversion")
        .and_then(serde_json::Value::as_str)
        .and_then(non_empty);
    let depends = entry
        .get("dependencies")
        .and_then(serde_json::Value::as_array)
        .map(|array| {
            array
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(|mod_id| ModDependencyRef {
                    mod_id: mod_id.to_string(),
                    version_range: None,
                })
                .collect()
        })
        .unwrap_or_default();

    ModMetadata {
        descriptor: Some("mcmod.info".into()),
        display_dependencies: None,
        mod_id,
        name,
        version,
        authors,
        description,
        environment: None,
        client_provider_inventory: None,
        nested_dependency_declarers: None,
        server_dependencies: None, server_provided: None, server_facts_complete: false, server_fact_issues: Vec::new(),
        language_requirements: Some(Vec::new()), server_language_requirements: None,
        server_has_language_providers: false,
        depends,
        recommends: Vec::new(),
        breaks: Vec::new(),
        provides: Vec::new(),
        nested_jars: Vec::new(),
        mc_range,
        loader_range: None,
        parse_error: None,
    }
}

// ---------------------------------------------------------------------------
// Provided ids (own id + `provides` + jar-in-jar)
// ---------------------------------------------------------------------------

/// Every mod id a jar provides: its own id, its declared `provides`, and the
/// ids declared by nested (jar-in-jar) bundles, each carrying the *declaring*
/// mod's id and version. Used to satisfy dependencies without inventing a
/// provider.
///
/// Explicit diagnostics must include nested provider ids: Fabric API
/// ships 50+ API modules as nested jars and `provides` `fabric`, so following
/// them is what stops ordinary mods from looking dependency-less. Crucially,
/// the identity of a nested provider is the nested mod's own id (e.g. the
/// `coroutil` bundle ships `fabric-api`, so `fabric` is served by `fabric-api`,
/// never by `coroutil`).
pub fn read_mod_provided_ids_detailed(jar_path: &Path) -> Vec<ProvidedId> {
    read_mod_provided_ids_for_loader(jar_path, None)
}

pub fn read_mod_provided_ids_for_loader(jar_path: &Path, loader: Option<crate::modpack::ModLoaderType>) -> Vec<ProvidedId> {
    let fallback = jar_stem(jar_path);
    let Ok(file) = std::fs::File::open(jar_path) else {
        return Vec::new();
    };
    let Ok(mut archive) = zip::ZipArchive::new(file) else {
        return Vec::new();
    };
    let mut ids = Vec::new();

    for meta in metadata_entries(loader).into_iter().take_while(|m| *m != "fabric.mod.json") {
        if let Some(bytes) = read_bounded_entry(&mut archive, meta) {
            if let Some(value) = std::str::from_utf8(&bytes).ok().and_then(|s| toml::from_str::<toml::Value>(s).ok()) {
                ids.extend(forge_provided(&value, 0));
                collect_nested_forge_provided(&mut archive, &mut ids);
                dedup_provided(&mut ids);
            }
            return ids;
        }
    }
    if let Some(bytes) = read_bounded_entry(&mut archive, "fabric.mod.json") {
        if let Some(value) = parse_fabric_mod_json(&bytes) {
            collect_fabric_provided(&value, 0, fallback.as_deref(), &mut ids);
            if let Some(jars) = value.get("jars").and_then(serde_json::Value::as_array) {
                for nested in jars {
                    if let Some(path) = nested.get("file").and_then(serde_json::Value::as_str) {
                        collect_nested_fabric_provided(&mut archive, path, &mut ids);
                    }
                }
            }
            dedup_provided(&mut ids);
            return ids;
        }
    }

    for meta in ["META-INF/mods.toml", "META-INF/neoforge.mods.toml"] {
        if let Some(bytes) = read_bounded_entry(&mut archive, meta) {
            if let Ok(text) = std::str::from_utf8(&bytes) {
                if let Ok(value) = toml::from_str::<toml::Value>(text) {
                    ids.extend(forge_provided(&value, 0));
                }
            }
        }
    }
    if !ids.is_empty() {
        collect_nested_forge_provided(&mut archive, &mut ids);
        dedup_provided(&mut ids);
        return ids;
    }

    if let Some(bytes) = read_bounded_entry(&mut archive, "mcmod.info") {
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            let entry = value
                .as_array()
                .and_then(|array| array.first())
                .or_else(|| {
                    value
                        .get("modList")
                        .and_then(serde_json::Value::as_array)
                        .and_then(|array| array.first())
                })
                .unwrap_or(&value);
            if let Some(mod_id) = entry.get("modid").and_then(serde_json::Value::as_str) {
                let version = entry
                    .get("version")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string);
                ids.push(ProvidedId {
                    id: mod_id.to_string(),
                    provider_mod_id: mod_id.to_string(),
                    provider_version: version,
                    depth: 0,
                });
            }
        }
    }
    dedup_provided(&mut ids);
    ids
}

/// Just the provided id strings (deduplicated), kept for callers/tests that do
/// not care which mod declares them.
pub fn read_mod_provided_ids(jar_path: &Path) -> Vec<String> {
    let mut ids: Vec<String> = read_mod_provided_ids_detailed(jar_path)
        .into_iter()
        .map(|provided| provided.id)
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Collect one Fabric metadata block's own id and `provides` entries. The
/// block's `id`/`version` identify the provider; `depth` distinguishes the
/// top-level mod (`0`/`1`) from a nested jar (`2`).
fn collect_fabric_provided(
    value: &serde_json::Value,
    depth: u8,
    fallback: Option<&str>,
    ids: &mut Vec<ProvidedId>,
) {
    let own_id = value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .or_else(|| fallback.map(str::to_string));
    let Some(own_id) = own_id else {
        return;
    };
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    ids.push(ProvidedId {
        id: own_id.clone(),
        provider_mod_id: own_id.clone(),
        provider_version: version.clone(),
        depth,
    });
    // A nested block's `provides` stay nested; only a top-level block's
    // `provides` rank one step above anything jar-in-jar.
    let provides_depth = if depth == 0 { 1 } else { depth };
    if let Some(provides) = value.get("provides").and_then(serde_json::Value::as_array) {
        for provided in provides {
            if let Some(provided) = provided.as_str() {
                ids.push(ProvidedId {
                    id: provided.to_string(),
                    provider_mod_id: own_id.clone(),
                    provider_version: version.clone(),
                    depth: provides_depth,
                });
            }
        }
    }
}

fn collect_nested_fabric_provided<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    nested_path: &str,
    ids: &mut Vec<ProvidedId>,
) {
    let Some(bytes) = read_bounded_entry(archive, nested_path) else {
        return;
    };
    let Ok(mut inner) = zip::ZipArchive::new(std::io::Cursor::new(bytes)) else {
        return;
    };
    let Some(meta) = read_bounded_entry(&mut inner, "fabric.mod.json") else {
        return;
    };
    let Some(value) = parse_fabric_mod_json(&meta) else {
        return;
    };
    collect_fabric_provided(&value, 2, None, ids);
}

fn collect_nested_forge_provided<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    ids: &mut Vec<ProvidedId>,
) {
    let Some(bytes) = read_bounded_entry(archive, "META-INF/jarjar/metadata.json") else {
        return;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return;
    };
    let Some(jars) = value.get("jars").and_then(serde_json::Value::as_array) else {
        return;
    };
    for nested in jars {
        let Some(path) = nested.get("path").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(bytes) = read_bounded_entry(archive, path) else {
            continue;
        };
        let Ok(mut inner) = zip::ZipArchive::new(std::io::Cursor::new(bytes)) else {
            continue;
        };
        for meta in ["META-INF/mods.toml", "META-INF/neoforge.mods.toml"] {
            if let Some(bytes) = read_bounded_entry(&mut inner, meta) {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    if let Ok(value) = toml::from_str::<toml::Value>(text) {
                        ids.extend(forge_provided(&value, 2));
                    }
                }
            }
        }
    }
}

fn forge_provided(value: &toml::Value, depth: u8) -> Vec<ProvidedId> {
    value
        .get("mods")
        .and_then(toml::Value::as_array)
        .map(|mods| {
            mods.iter()
                .filter_map(|entry| {
                    let mod_id = entry.get("modId").and_then(toml::Value::as_str)?;
                    let version = entry
                        .get("version")
                        .and_then(toml::Value::as_str)
                        .filter(|version| !version.contains("${"))
                        .map(str::to_string);
                    Some(ProvidedId {
                        id: mod_id.to_string(),
                        provider_mod_id: mod_id.to_string(),
                        provider_version: version,
                        depth,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn dedup_provided(ids: &mut Vec<ProvidedId>) {
    ids.sort();
    ids.dedup();
}

// ---------------------------------------------------------------------------
// Bounded zip reader + lenient fabric parser (shared behaviour with staging.rs)
// ---------------------------------------------------------------------------

/// Read one zip entry into memory, bounded by [`MAX_MOD_METADATA_BYTES`].
/// Missing/oversized entries return `None` (treated as absent).
pub fn read_bounded_entry<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, name: &str) -> Option<Vec<u8>> {
    let mut entry = archive.by_name(name).ok()?;
    if entry.is_dir() || entry.size() > MAX_MOD_METADATA_BYTES {
        return None;
    }
    let mut buffer = Vec::with_capacity(entry.size().min(64 * 1024) as usize);
    entry
        .by_ref()
        .take(MAX_MOD_METADATA_BYTES + 1)
        .read_to_end(&mut buffer)
        .ok()?;
    if buffer.len() as u64 > MAX_MOD_METADATA_BYTES {
        return None;
    }
    Some(buffer)
}

/// Parse `fabric.mod.json` the way Fabric Loader's lenient parser does.
///
/// `serde_json` rejects raw control characters inside strings, which several
/// real mods ship (typically a newline in the description). Escaping those
/// bytes first lets us read the same metadata the loader reads, instead of
/// silently treating the mod as unreadable.
pub fn parse_fabric_mod_json(bytes: &[u8]) -> Option<serde_json::Value> {
    if let Ok(value) = serde_json::from_slice(bytes) {
        return Some(value);
    }
    let mut escaped = Vec::with_capacity(bytes.len() + 16);
    let mut in_string = false;
    let mut after_backslash = false;
    for &byte in bytes {
        if !in_string {
            if byte == b'"' {
                in_string = true;
            }
            escaped.push(byte);
            continue;
        }
        if after_backslash {
            after_backslash = false;
            escaped.push(byte);
        } else if byte == b'\\' {
            after_backslash = true;
            escaped.push(byte);
        } else if byte == b'"' {
            in_string = false;
            escaped.push(byte);
        } else if byte < 0x20 {
            escaped.extend_from_slice(format!("\\u{byte:04x}").as_bytes());
        } else {
            escaped.push(byte);
        }
    }
    serde_json::from_slice(&escaped).ok()
}

// ---------------------------------------------------------------------------
// Version ranges: Fabric predicates and the numeric subset of Maven ranges.
// ---------------------------------------------------------------------------

/// A range check is evidence, not a guess. In particular, `Unknown` must not
/// satisfy a dependency or trigger a `breaks` conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeMatch {
    Match,
    NoMatch,
    Unknown,
}

impl RangeMatch {
    fn from_bool(value: bool) -> Self {
        if value { Self::Match } else { Self::NoMatch }
    }

    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::NoMatch, _) | (_, Self::NoMatch) => Self::NoMatch,
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            _ => Self::Match,
        }
    }

    fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::Match, _) | (_, Self::Match) => Self::Match,
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            _ => Self::NoMatch,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum VerPart {
    Num(u64),
    Text(String),
}

#[derive(Debug, Clone)]
struct RangeVersion {
    core: Vec<u64>,
    // None is a release; Some([]) is Fabric's empty prerelease (`6.2-`).
    // Build metadata is validated, then ignored for precedence, not flattened
    // into numeric components. Hyphen suffixes remain significant.
    prerelease: Option<Vec<VerPart>>,
}

fn numeric_components(text: &str) -> Option<Vec<u64>> {
    text.split('.')
        .map(|part| {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                None
            } else {
                part.parse().ok()
            }
        })
        .collect()
}

fn valid_identifiers(text: &str) -> bool {
    text.split('.').all(|part| {
        !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn parse_range_version(text: &str) -> Option<RangeVersion> {
    let text = text.trim();
    // Retain the old helper's tolerance of a conventional leading `v`.
    let text = text.strip_prefix('v').unwrap_or(text);
    let version = if let Some((version, build)) = text.split_once('+') {
        if !valid_identifiers(build) {
            return None;
        }
        version
    } else {
        text
    };
    let (core, prerelease) = if let Some((core, suffix)) = version.split_once('-') {
        if suffix.is_empty() {
            (core, Some(Vec::new()))
        } else {
            if !valid_identifiers(suffix) {
                return None;
            }
            let parts: Option<Vec<_>> = suffix.split('.').map(|part| {
                if part.bytes().all(|b| b.is_ascii_digit()) {
                    part.parse().ok().map(VerPart::Num)
                } else {
                    Some(VerPart::Text(part.to_string()))
                }
            }).collect();
            (core, Some(parts?))
        }
    } else {
        (version, None)
    };
    Some(RangeVersion { core: numeric_components(core)?, prerelease })
}

fn compare_core(a: &[u64], b: &[u64]) -> Ordering {
    for index in 0..a.len().max(b.len()) {
        let order = a.get(index).unwrap_or(&0).cmp(b.get(index).unwrap_or(&0));
        if order != Ordering::Equal {
            return order;
        }
    }
    Ordering::Equal
}

fn compare_prerelease(a: &Option<Vec<VerPart>>, b: &Option<Vec<VerPart>>) -> Ordering {
    let (a, b) = match (a, b) {
        (None, None) => return Ordering::Equal,
        (None, Some(_)) => return Ordering::Greater,
        (Some(_), None) => return Ordering::Less,
        (Some(a), Some(b)) => (a, b),
    };
    for (a, b) in a.iter().zip(b) {
        let order = match (a, b) {
            (VerPart::Num(a), VerPart::Num(b)) => a.cmp(b),
            (VerPart::Text(a), VerPart::Text(b)) => a.cmp(b),
            (VerPart::Num(_), VerPart::Text(_)) => Ordering::Less,
            (VerPart::Text(_), VerPart::Num(_)) => Ordering::Greater,
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    a.len().cmp(&b.len())
}

fn compare_range_versions(a: &RangeVersion, b: &RangeVersion, maven: bool) -> Option<Ordering> {
    let core = compare_core(&a.core, &b.core);
    if core != Ordering::Equal {
        return Some(core);
    }
    // NeoForge publishes -alpha.N snapshots and -beta builds. Maven orders
    // those qualifiers before the release, with numeric milestone numbers.
    if maven && a.prerelease != b.prerelease {
        let stage = |v: &RangeVersion| {
            let (name, n) = match v.prerelease.as_deref() {
                None => return Some((2, 0)),
                Some([VerPart::Text(name)]) => (name, 0),
                Some([VerPart::Text(name), VerPart::Num(n)]) => (name, *n),
                _ => return None,
            };
            if name.eq_ignore_ascii_case("alpha") { Some((0, n)) }
            else if name.eq_ignore_ascii_case("beta") { Some((1, n)) }
            else { None }
        };
        return Some(stage(a)?.cmp(&stage(b)?));
    }
    Some(compare_prerelease(&a.prerelease, &b.prerelease))
}

pub(crate) fn compare_neoforge_loader_versions(a: &str, b: &str) -> Option<Ordering> {
    // Fabric allows an empty prerelease as a range sentinel; bridge pins do not.
    // NeoForge's +snapshot-N/+pre-N names a different Minecraft runtime,
    // not interchangeable build metadata. Do not cross those boundaries.
    let a = a.trim();
    let b = b.trim();
    if a.ends_with('-') || b.ends_with('-') || a.split_once('+').map(|(_, tag)| tag) != b.split_once('+').map(|(_, tag)| tag) {
        return None;
    }
    compare_range_versions(&parse_range_version(a)?, &parse_range_version(b)?, true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Comparator { Ge, Gt, Le, Lt, Eq }

impl Comparator {
    fn matches(self, order: Ordering) -> bool {
        match self {
            Self::Ge => order != Ordering::Less,
            Self::Gt => order == Ordering::Greater,
            Self::Le => order != Ordering::Greater,
            Self::Lt => order == Ordering::Less,
            Self::Eq => order == Ordering::Equal,
        }
    }
}

fn split_comparator(token: &str) -> (Comparator, &str) {
    for (prefix, comparator) in [(">=", Comparator::Ge), ("<=", Comparator::Le),
        (">", Comparator::Gt), ("<", Comparator::Lt), ("=", Comparator::Eq)] {
        if let Some(rest) = token.strip_prefix(prefix) {
            return (comparator, rest);
        }
    }
    (Comparator::Eq, token)
}

#[derive(Debug)]
enum RangePredicate {
    Any,
    Compare(Comparator, RangeVersion, bool),
    Interval(Option<(RangeVersion, bool)>, Option<(RangeVersion, bool)>, bool),
    Prefix(Vec<u64>),
}

impl RangePredicate {
    fn evaluate(&self, target: &RangeVersion) -> RangeMatch {
        let check = |bound: &RangeVersion, comparator: Comparator, maven| {
            compare_range_versions(target, bound, maven)
                .map(|order| RangeMatch::from_bool(comparator.matches(order)))
                .unwrap_or(RangeMatch::Unknown)
        };
        match self {
            Self::Any => RangeMatch::Match,
            Self::Compare(comparator, bound, maven) => check(bound, *comparator, *maven),
            Self::Prefix(prefix) => RangeMatch::from_bool(prefix.iter().enumerate()
                .all(|(index, part)| target.core.get(index).unwrap_or(&0) == part)),
            Self::Interval(lower, upper, maven) => {
                let lower = lower.as_ref().map(|(bound, inclusive)| check(bound,
                    if *inclusive { Comparator::Ge } else { Comparator::Gt }, *maven))
                    .unwrap_or(RangeMatch::Match);
                let upper = upper.as_ref().map(|(bound, inclusive)| check(bound,
                    if *inclusive { Comparator::Le } else { Comparator::Lt }, *maven))
                    .unwrap_or(RangeMatch::Match);
                lower.and(upper)
            }
        }
    }
}

fn parse_predicate(token: &str) -> Option<RangePredicate> {
    if let Some(rest) = token.strip_prefix('~').or_else(|| token.strip_prefix('^')) {
        let lower = parse_range_version(rest)?;
        let index = if token.starts_with('~') {
            usize::from(lower.core.len() > 1)
        } else {
            lower.core.iter().position(|part| *part != 0).unwrap_or(lower.core.len() - 1)
        };
        let mut core = lower.core[..=index].to_vec();
        core[index] = core[index].checked_add(1)?;
        // Exclude prereleases of the next incompatible core as well.
        let upper = RangeVersion { core, prerelease: Some(Vec::new()) };
        return Some(RangePredicate::Interval(Some((lower, true)), Some((upper, false)), false));
    }
    let (comparator, rest) = split_comparator(token);
    let parts: Vec<_> = rest.split('.').collect();
    if let Some(index) = parts.iter().position(|part| matches!(*part, "x" | "X" | "*")) {
        if comparator != Comparator::Eq || parts[index..].iter()
            .any(|part| !matches!(*part, "x" | "X" | "*")) {
            return None;
        }
        if index == 0 {
            return Some(RangePredicate::Any);
        }
        return Some(RangePredicate::Prefix(numeric_components(&parts[..index].join("."))?));
    }
    Some(RangePredicate::Compare(comparator, parse_range_version(rest)?, false))
}

// Parse an entire Maven union before evaluation: never accept the first interval
// while silently ignoring a malformed tail (`[1,2),garbage`).
fn parse_maven_ranges(mut text: &str) -> Option<Vec<Vec<RangePredicate>>> {
    let mut ranges = Vec::new();
    loop {
        text = text.trim();
        let left = *text.as_bytes().first()?;
        if !matches!(left, b'[' | b'(') { return None; }
        let end = text.find([']', ')'])?;
        let right = text.as_bytes()[end];
        let inner = &text[1..end];
        let predicate = if let Some((lower, upper)) = inner.split_once(',') {
            let lower = lower.trim();
            let upper = upper.trim();
            if lower.is_empty() && (left == b'[' || upper.is_empty())
                || upper.is_empty() && right == b']' {
                return None;
            }
            let lower = if lower.is_empty() { None } else { Some((parse_range_version(lower)?, left == b'[')) };
            let upper = if upper.is_empty() { None } else { Some((parse_range_version(upper)?, right == b']')) };
            if let (Some((lower, _)), Some((upper, _))) = (&lower, &upper) {
                if compare_range_versions(lower, upper, true) == Some(Ordering::Greater) {
                    return None;
                }
            }
            RangePredicate::Interval(lower, upper, true)
        } else {
            if left != b'[' || right != b']' { return None; }
            RangePredicate::Compare(Comparator::Eq, parse_range_version(inner)?, true)
        };
        ranges.push(vec![predicate]);
        text = text[end + 1..].trim();
        if text.is_empty() { return Some(ranges); }
        text = text.strip_prefix(',')?;
    }
}

fn parse_range(range: &str) -> Option<Vec<Vec<RangePredicate>>> {
    let mut alternatives = Vec::new();
    for branch in range.split("||") {
        let branch = branch.trim();
        if branch.is_empty() { return None; }
        if branch.starts_with(['[', '(']) {
            alternatives.extend(parse_maven_ranges(branch)?);
            continue;
        }
        let mut predicates = Vec::new();
        for conjunction in branch.split(',') {
            let mut tokens = conjunction.split_whitespace();
            let mut found = false;
            while let Some(token) = tokens.next() {
                found = true;
                // Fabric predicates also occur with whitespace after the operator.
                let joined;
                let token = if matches!(token, ">=" | ">" | "<=" | "<" | "=" | "~" | "^") {
                    joined = format!("{}{}", token, tokens.next()?);
                    &joined
                } else { token };
                predicates.push(parse_predicate(token)?);
            }
            if !found { return None; }
        }
        alternatives.push(predicates);
    }
    Some(alternatives)
}

/// Check Fabric exact/comparator/AND/OR/wildcard/tilde/caret predicates, or Maven
/// numeric intervals, exact `[version]` restrictions and interval unions.
///
/// Numeric cores are zero-padded for comparison; `-prerelease` remains significant
/// and sorts below a release; `+build` does not affect precedence. Unsupported
/// opaque versions, unsupported Maven qualifier precedence, malformed expressions and integer
/// overflow yield `Unknown`, never an assumed match. The entire expression is
/// parsed before evaluation, including OR branches and Maven union tails.
pub fn range_match(range: &str, target: &str) -> RangeMatch {
    let Some(alternatives) = parse_range(range.trim()) else { return RangeMatch::Unknown; };
    // An unrestricted requirement does not need an interpretable target version.
    if alternatives.iter().any(|branch| branch.iter().all(|p| matches!(p, RangePredicate::Any))) {
        return RangeMatch::Match;
    }
    let Some(target) = parse_range_version(target) else { return RangeMatch::Unknown; };
    alternatives.iter().fold(RangeMatch::NoMatch, |result, branch| {
        result.or(branch.iter().fold(RangeMatch::Match, |result, predicate| {
            result.and(predicate.evaluate(&target))
        }))
    })
}

/// Backwards-compatible name for the tri-state API.
pub fn version_range_verdict(range: &str, target: &str) -> RangeMatch {
    range_match(range, target)
}

/// Compatibility-only boolean check: `true` is positive evidence of a match.
/// Callers that distinguish unknown from mismatch MUST use [`range_match`]. In
/// particular, dependency/compatibility diagnostics must keep `Unknown` neutral,
/// and `breaks` must fire only for [`RangeMatch::Match`].
pub fn version_in_range(range: &str, target: &str) -> bool {
    range_match(range, target) == RangeMatch::Match
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    fn build_jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buffer = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(Cursor::new(&mut buffer));
            for (name, bytes) in entries {
                zip.start_file(name.to_string(), SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(bytes).unwrap();
            }
            zip.finish().unwrap();
        }
        buffer
    }

    fn write_jar(dir: &Path, name: &str, entries: &[(&str, &[u8])]) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, build_jar(entries)).unwrap();
        path
    }

    #[test]
    fn fabric_metadata_is_parsed_including_dependencies_and_environment() {
        let dir = tempfile::tempdir().unwrap();
        let json = br#"{
            "schemaVersion": 1,
            "id": "sodium",
            "name": "Sodium",
            "version": "0.5.8",
            "environment": "client",
            "description": "Rendering engine",
            "authors": ["Jelly", {"name": "Other"}],
            "depends": {"minecraft": ">=1.20.1", "fabricloader": ">=0.15.0", "fabric-api": "*"},
            "recommends": {"modmenu": "*"},
            "provides": ["sodium-api"],
            "jars": [{"file": "META-INF/jars/nested.jar"}]
        }"#;
        let path = write_jar(dir.path(), "sodium.jar", &[("fabric.mod.json", json)]);
        let meta = read_mod_metadata(&path);
        assert_eq!(meta.mod_id.as_deref(), Some("sodium"));
        assert_eq!(meta.name.as_deref(), Some("Sodium"));
        assert_eq!(meta.version.as_deref(), Some("0.5.8"));
        assert_eq!(meta.environment, Some(ModEnvironment::Client));
        assert_eq!(meta.authors, vec!["Jelly".to_string(), "Other".to_string()]);
        assert_eq!(meta.provides, vec!["sodium-api".to_string()]);
        assert_eq!(meta.nested_jars, vec!["META-INF/jars/nested.jar".to_string()]);
        assert_eq!(meta.mc_range.as_deref(), Some(">=1.20.1"));
        assert_eq!(meta.loader_range.as_deref(), Some(">=0.15.0"));
        assert!(meta.depends.iter().any(|dep| dep.mod_id == "fabric-api"));
        assert!(meta.recommends.iter().any(|dep| dep.mod_id == "modmenu"));
        assert!(meta.parse_error.is_none());
    }

    #[test]
    fn fabric_metadata_tolerates_raw_control_characters() {
        let dir = tempfile::tempdir().unwrap();
        let mut json = Vec::new();
        json.extend_from_slice(b"{\"id\":\"lenient\",\"name\":\"Lenient\",\"description\":\"line one\nline two\ttabbed\"}");
        let path = write_jar(dir.path(), "lenient.jar", &[("fabric.mod.json", &json)]);
        let meta = read_mod_metadata(&path);
        assert_eq!(meta.mod_id.as_deref(), Some("lenient"));
        assert!(meta.parse_error.is_none(), "{:?}", meta.parse_error);
        assert!(meta.description.unwrap().contains("line two"));
    }

    #[test]
    fn forge_and_neoforge_metadata_are_parsed() {
        let dir = tempfile::tempdir().unwrap();
        let forge = br#"
            modLoader="javafml"
            [[mods]]
            modId="create"
            displayName="Create"
            version="0.5.1"
            authors="simibubi"
            description="Kinetics"
            [[dependencies.create]]
            modId="minecraft"
            mandatory=true
            versionRange="[1.20.1,1.21)"
            [[dependencies.create]]
            modId="flywheel"
            mandatory=true
            versionRange=">=0.6"
            [[dependencies.create]]
            modId="jei"
            mandatory=false
            versionRange="*"
        "#;
        let path = write_jar(dir.path(), "create.jar", &[("META-INF/mods.toml", forge)]);
        let meta = read_mod_metadata(&path);
        assert_eq!(meta.mod_id.as_deref(), Some("create"));
        assert_eq!(meta.version.as_deref(), Some("0.5.1"));
        assert_eq!(meta.authors, vec!["simibubi".to_string()]);
        assert_eq!(meta.mc_range.as_deref(), Some("[1.20.1,1.21)"));
        assert!(meta.depends.iter().any(|dep| dep.mod_id == "flywheel" && dep.version_range.as_deref() == Some(">=0.6")));
        assert!(meta.recommends.iter().any(|dep| dep.mod_id == "jei"));

        let neo = br#"
            [[mods]]
            modId="neomod"
            side="CLIENT"
            [[dependencies.neomod]]
            modId="neoforge"
            type="required"
            versionRange="[20.4,)"
        "#;
        let path = write_jar(dir.path(), "neomod.jar", &[("META-INF/neoforge.mods.toml", neo)]);
        let meta = read_mod_metadata(&path);
        assert_eq!(meta.mod_id.as_deref(), Some("neomod"));
        assert_eq!(meta.environment, Some(ModEnvironment::Client));
        assert_eq!(meta.loader_range.as_deref(), Some("[20.4,)"));
        assert!(meta.depends.iter().any(|dep| dep.mod_id == "neoforge"));
    }

    #[test]
    fn neoforge_dependency_scope_is_display_only_and_legacy_absence_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let descriptor = br#"
            modLoader="javafml"
            loaderVersion="[1,)"
            [[mods]]
            modId="jei"
            [[dependencies.jei]]
            modId="mezz_config_gui"
            type="optional"
            side="CLIENT"
            versionRange="[1,2)"
            [[dependencies.jei]]
            modId="mezz_config"
            type="required"
            side="BOTH"
            [[dependencies.jei]]
            modId="dedicated"
            type="required"
            side="server"
            [[dependencies.jei]]
            modId="unspecified"
            [[dependencies.jei]]
            modId="unsupported"
            side="other"
            [[dependencies.jei]]
            modId="client_required"
            type="required"
            side="client"
        "#;
        let path = write_jar(dir.path(), "jei.jar", &[("META-INF/neoforge.mods.toml", descriptor)]);
        let loader = Some(crate::modpack::ModLoaderType::NeoForge);
        let sync = read_mod_info_for_loader(&path, loader);
        let diagnosed = read_mod_metadata_for_loader(&path, loader);
        assert_eq!(sync.display_dependencies, diagnosed.display_dependencies);
        let deps = sync.display_dependencies.as_ref().unwrap();
        let get = |id: &str| deps.iter().find(|d| d.mod_id == id).unwrap();
        assert_eq!(get("mezz_config_gui").kind, "optional");
        assert_eq!(get("mezz_config_gui").side, Some(ModEnvironment::Client));
        assert_eq!(get("mezz_config_gui").version_range.as_deref(), Some("[1,2)"));
        assert_eq!(get("mezz_config").side, Some(ModEnvironment::Both));
        assert_eq!(get("dedicated").side, Some(ModEnvironment::Server));
        assert_eq!(get("unspecified").side, None);
        assert_eq!(get("unsupported").side, None);
        assert!(sync.recommends.iter().all(|d| d.mod_id != "mezz_config_gui"));
        let server = diagnosed.server_dependencies.as_ref().unwrap();
        assert!(server.iter().any(|d| d.mod_id == "mezz_config"));
        assert!(server.iter().all(|d| d.mod_id != "client_required"));
        let mut legacy = serde_json::to_value(&sync).unwrap();
        assert_eq!(legacy["display_dependencies"][0]["side"], "client");
        legacy.as_object_mut().unwrap().remove("display_dependencies");
        assert_eq!(serde_json::from_value::<ModMetadata>(legacy).unwrap().display_dependencies, None);
    }

    #[test]
    fn legacy_mcmod_info_is_parsed() {
        let dir = tempfile::tempdir().unwrap();
        let info = br#"[{"modid":"oldmod","name":"Old Mod","version":"1.0.0","mcversion":"1.7.10","description":"legacy","authorList":["Someone"]}]"#;
        let path = write_jar(dir.path(), "oldmod.jar", &[("mcmod.info", info)]);
        let meta = read_mod_metadata(&path);
        assert_eq!(meta.mod_id.as_deref(), Some("oldmod"));
        assert_eq!(meta.version.as_deref(), Some("1.0.0"));
        assert_eq!(meta.mc_range.as_deref(), Some("1.7.10"));
        assert_eq!(meta.authors, vec!["Someone".to_string()]);
        assert!(meta.parse_error.is_none());
    }

    #[test]
    fn jar_without_metadata_reports_parse_error_and_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_jar(dir.path(), "mystery-1.2.3.jar", &[("README.txt", b"nothing to see")]);
        let meta = read_mod_metadata(&path);
        assert!(meta.parse_error.is_some());
        assert!(meta.mod_id.is_none());
        // The file is still represented (name falls back to the filename stem).
        assert_eq!(meta.name.as_deref(), Some("mystery-1.2.3"));
    }

    #[test]
    fn provided_ids_follow_fabric_provides_and_nested_jars() {
        let dir = tempfile::tempdir().unwrap();
        let nested = build_jar(&[(
            "fabric.mod.json",
            br#"{"id":"nested_module","provides":["nested_alias"]}"#,
        )]);
        let outer = build_jar(&[
            (
                "fabric.mod.json",
                br#"{"id":"fabric-api","provides":["fabric"],"jars":[{"file":"META-INF/jars/nested.jar"}]}"#,
            ),
            ("META-INF/jars/nested.jar", &nested),
        ]);
        let path = dir.path().join("fabric-api.jar");
        std::fs::write(&path, outer).unwrap();
        let ids = read_mod_provided_ids(&path);
        assert!(ids.contains(&"fabric-api".to_string()));
        assert!(ids.contains(&"fabric".to_string()));
        assert!(ids.contains(&"nested_module".to_string()));
        assert!(ids.contains(&"nested_alias".to_string()));
    }

    #[test]
    fn detailed_provided_ids_keep_the_declaring_mod_identity_and_version() {
        let dir = tempfile::tempdir().unwrap();
        // A bundle that ships a nested provider with its own id and version.
        let nested = build_jar(&[(
            "fabric.mod.json",
            br#"{"id":"nested-api","version":"0.83.0","provides":["nested"]}"#,
        )]);
        let outer = build_jar(&[
            (
                "fabric.mod.json",
                br#"{"id":"bundle","version":"1.3.7","provides":["bundle-alias"],"jars":[{"file":"META-INF/jars/nested.jar"}]}"#,
            ),
            ("META-INF/jars/nested.jar", &nested),
        ]);
        let path = dir.path().join("bundle.jar");
        std::fs::write(&path, outer).unwrap();
        let provided = read_mod_provided_ids_detailed(&path);
        let find = |id: &str| provided.iter().find(|p| p.id == id).unwrap();
        // The bundle's own id is depth 0; a top-level `provides` is depth 1.
        let own = find("bundle");
        assert_eq!(own.provider_mod_id, "bundle");
        assert_eq!(own.provider_version.as_deref(), Some("1.3.7"));
        assert_eq!(own.depth, 0);
        assert_eq!(find("bundle-alias").depth, 1);
        // The nested mod declares `nested`/`nested-api` under ITS OWN identity
        // and version, never the container's.
        let nested_id = find("nested-api");
        assert_eq!(nested_id.provider_mod_id, "nested-api");
        assert_eq!(nested_id.provider_version.as_deref(), Some("0.83.0"));
        assert_eq!(nested_id.depth, 2);
        let nested_alias = find("nested");
        assert_eq!(nested_alias.provider_mod_id, "nested-api");
        assert_eq!(nested_alias.provider_version.as_deref(), Some("0.83.0"));
        assert_eq!(nested_alias.depth, 2);
    }

    #[test]
    fn version_ranges_accept_and_reject_real_case() {
        // The brief's real assertion: a `>=1.20.1` mod on 1.7.10 is incompatible.
        assert!(!version_in_range(">=1.20.1", "1.7.10"));
        assert!(version_in_range(">=1.20.1", "1.20.1"));
        assert!(version_in_range("*", "1.7.10"));
        assert!(version_in_range(">=1.20.1 <1.21", "1.20.4"));
        assert!(!version_in_range(">=1.20.1 <1.21", "1.21.1"));
        assert!(version_in_range("[1.20.1,1.21)", "1.20.4"));
        assert!(!version_in_range("[1.20.1,1.21)", "1.21.0"));
        assert!(version_in_range("[1.20.1,)", "1.21.9"));
        // The greater numeric core wins even with a prerelease qualifier.
        assert!(version_in_range(">=20.4", "20.4.166-beta"));
        // `~` is now parsed: `~1.20.1` means `>=1.20.1 <1.21.0`, so 1.7.10 is a
        // definite mismatch (no longer "never block").
        assert!(!version_in_range("~1.20.1", "1.7.10"));
        assert!(version_in_range("~1.20.1", "1.20.5"));
    }

    /// Regression cases from the independent dependency-diagnostics audit
    /// (`/tmp/diag-audit`): the old parser dropped a significant `-suffix` and
    /// returned `None` for a trailing `-`, both of which made a real `breaks`
    /// fire when it must not, and treated `~`/`x` as match-everything.
    #[test]
    fn version_ranges_reject_the_audited_false_matches() {
        use RangeMatch::{Match, NoMatch, Unknown};
        let v = |range, target| version_range_verdict(range, target);
        // The `-suffix` is significant: `1.20.1-4.5` does not equal `1.20.1-4.8`.
        assert_eq!(v("=1.20.1-4.5", "1.20.1-4.8"), NoMatch);
        assert_eq!(v("=1.20.1-4.5", "1.20.1-4.5"), Match);
        // A trailing `-` is simply the separator, not "unparseable everything".
        assert_eq!(v("<6.2-", "11.1.136"), NoMatch);
        assert_eq!(v("<=1.20-2.7.32", "1.20-3.1.41"), NoMatch);
        assert_eq!(v(">=0.6.0-", "0.5.13+mc1.20.1"), NoMatch);
        // `~` is "compatible with" the next significant version.
        assert_eq!(v("~0.5.11", "0.6.0"), NoMatch);
        assert_eq!(v("~0.5.11", "0.5.13"), Match);
        assert_eq!(v("^1.2.3", "1.9.0"), Match);
        assert_eq!(v("^1.2.3", "2.0.0"), NoMatch);
        // `x` wildcards match a prefix.
        assert_eq!(v("1.0.x", "2.0.0"), NoMatch);
        assert_eq!(v("1.1.x", "2.0.0"), NoMatch);
        assert_eq!(v("1.20.x", "1.21.0"), NoMatch);
        assert_eq!(v("1.20.x", "1.20.4"), Match);
        // A comparator applied to a wildcard cannot be decided: `Unknown`, not a
        // definite match, and never a definite NoMatch either.
        assert_eq!(v(">1.x", "1.0.0"), Unknown);
        // The bool wrapper must never turn Unknown into positive evidence.
        assert!(!version_in_range(">1.x", "1.0.0"));
        assert!(!version_in_range("1.0.x", "2.0.0"));
    }

    #[test]
    fn range_prereleases_and_build_metadata_keep_their_meaning() {
        use RangeMatch::{Match, NoMatch};
        for (range, target, expected) in [
            ("=1.20.1-4.5", "1.20.1-4.8", NoMatch),
            (">1.20-2.7.32", "1.20-3.1.41", Match),
            ("<1.0.0", "1.0.0-rc.1", Match),
            (">=1.0.0", "1.0.0-rc.1", NoMatch),
            (">1.0.0-beta.2", "1.0.0-beta.11", Match),
            ("<1.0.0-beta", "1.0.0-2", Match),
            (">1.0.0-beta", "1.0.0-beta.1", Match),
            ("=1.0.0-beta", "1.0.0-beta.0", NoMatch),
            ("=1.0.0+mc1.20.1", "1.0+another-build", Match),
            ("=0.5.13", "0.5.13+mc1.20.1", Match),
            ("<6.2-", "6.2-alpha", NoMatch),
            (">=0.6.0-", "0.6.0-beta", Match),
            ("<6.2-", "6.1.99", Match),
            ("~1.2.3", "1.3.0-beta", NoMatch),
            ("^1.2.3", "2.0.0-beta", NoMatch),
        ] {
            assert_eq!(range_match(range, target), expected, "{range:?} vs {target:?}");
        }
    }

    #[test]
    fn fabric_range_operators_and_composition() {
        use RangeMatch::{Match, NoMatch};
        for (range, target, expected) in [
            ("1.20 || 1.20.1", "1.20.1", Match),
            ("1.20 || 1.20.1", "1.20.4", NoMatch),
            (">= 1.20.1, < 1.21", "1.20.4", Match),
            (">=1.20.1,<1.21", "1.21", NoMatch),
            ("=1.2", "1.2.0.0", Match),
            ("1.0.x", "1.0.9+mc1.20.1", Match),
            ("1.X", "1.9.2", Match),
            ("1.*", "2.0", NoMatch),
            ("1.0.x.x", "1.0.2.9", Match),
            ("~0.5.11", "0.5.10", NoMatch),
            ("~1", "1.9.9", Match),
            ("~1", "2.0", NoMatch),
            ("^0.2.3", "0.2.99", Match),
            ("^0.2.3", "0.3.0", NoMatch),
            ("^0.0.3", "0.0.4", NoMatch),
            ("^0.0", "0.1.0", NoMatch),
            ("^0", "0.9.0", Match),
            ("^0", "1.0", NoMatch),
            ("*", "opaque-version", Match),
        ] {
            assert_eq!(range_match(range, target), expected, "{range:?} vs {target:?}");
        }
    }

    #[test]
    fn malformed_ranges_are_unknown_never_fake_truth() {
        use RangeMatch::Unknown;
        for range in [
            "", " ", ",", "garbage", ">=garbage", ">=", "=>1.0", "==1.0", ">>1.0",
            "~", "^", "~x", "^banana", "1..0", "1_0", "1.0+", "1.0+bad+build",
            "1.0-beta..1", "1.0-!", "1.x.2", "*.2", "1.*.suffix", ">1.x",
            "1.0 ||", "|| 1.0", "1.0 || || 2.0", "* || nonsense", "* nonsense",
            "1.0,", ",1.0", "1.0,,2.0", "[1.0,2.0", "[1.0,2.0,3.0)",
            "(1.0)", "[1.0)", "(,)", "[,2.0]", "[1.0,]", "[2.0,1.0)",
            "[1.0,2.0),", "[1.0,2.0),junk", "[1.0,2.0),[3.0,",
            "18446744073709551616.0", "~18446744073709551615", "^0.18446744073709551615",
        ] {
            assert_eq!(range_match(range, "1.0"), Unknown, "range={range:?}");
            assert!(!version_in_range(range, "1.0"), "wrapper range={range:?}");
        }
        for target in ["", "unparsed-version", "1..0", "1.0+", "18446744073709551616"] {
            assert_eq!(range_match(">=1", target), Unknown, "target={target:?}");
        }
        assert_eq!(version_range_verdict(">1.x", "1.0"), Unknown);
    }

    #[test]
    fn maven_exact_intervals_and_unions_are_fully_parsed() {
        use RangeMatch::{Match, NoMatch, Unknown};
        for (range, target, expected) in [
            ("[1.20.1]", "1.20.1+build", Match),
            ("[1.20.1]", "1.20.4", NoMatch),
            ("[1.20.1,1.21)", "1.20.4", Match),
            ("[1.20.1,1.21)", "1.21", NoMatch),
            ("(1.0,2.0]", "1.0", NoMatch),
            ("(1.0,2.0]", "2.0", Match),
            ("(,1.0]", "0.9", Match),
            ("[1.0,)", "99.0", Match),
            ("(,1.0],[1.2,)", "1.0", Match),
            ("(,1.0], [1.2,)", "1.1", NoMatch),
            ("(,1.0],[1.2,)", "1.2", Match),
            ("[1.0],[2.0,3.0)", "2.5", Match),
            ("[1.0],[2.0,3.0)", "3.0", NoMatch),
            ("[1.0,2.0) || [3.0,4.0)", "3.5", Match),
            ("[26.1.0.0-alpha.2,26.1.0.0-beta)", "26.1.0.0-alpha.10", Match),
            ("[26.1.0.19-alpha,26.1.0.19)", "26.1.0.19-beta", Match),
            ("[26.1.0.19-beta,)", "26.1.0.19-alpha", NoMatch),
            ("[26.1.0.19-beta]", "26.1.0.19", NoMatch),
            // Unsupported Maven qualifier aliases/ordering: stay neutral.
            ("[1.0,2.0)", "1.0-final", Unknown),
            ("[1.0-rc,1.0]", "1.0-beta", Unknown),
        ] {
            assert_eq!(range_match(range, target), expected, "{range:?} vs {target:?}");
        }
    }

    #[test]
    fn coroutil_nested_fabric_provider_keeps_actual_version_and_depth() {
        let dir = tempfile::tempdir().unwrap();
        let nested = build_jar(&[("fabric.mod.json",
            br#"{"id":"fabric-api","version":"0.83.0+1.20.1","provides":["fabric"]}"#)]);
        let bundled = write_jar(dir.path(), "coroutil.jar", &[
            ("fabric.mod.json", br#"{"id":"coroutil","version":"1.3.7","jars":[{"file":"META-INF/jars/fabric-api-0.83.0+1.20.1.jar"}]}"#),
            ("META-INF/jars/fabric-api-0.83.0+1.20.1.jar", &nested),
        ]);
        let top_level = write_jar(dir.path(), "fabric-api.jar", &[("fabric.mod.json",
            br#"{"id":"fabric-api","version":"0.92.7+1.20.1","provides":["fabric"]}"#)]);
        let bundled_ids = read_mod_provided_ids_detailed(&bundled);
        let nested_fabric = bundled_ids.iter().find(|id| id.id == "fabric").unwrap();
        assert_eq!(nested_fabric.provider_mod_id, "fabric-api");
        assert_eq!(nested_fabric.provider_version.as_deref(), Some("0.83.0+1.20.1"));
        assert_eq!(nested_fabric.depth, 2);
        let top_ids = read_mod_provided_ids_detailed(&top_level);
        let direct_fabric = top_ids.iter().find(|id| id.id == "fabric").unwrap();
        assert_eq!(direct_fabric.provider_version.as_deref(), Some("0.92.7+1.20.1"));
        assert_eq!(direct_fabric.depth, 1);
        assert!(direct_fabric.depth < nested_fabric.depth);
        // Choosing the top-level candidate is the resolver's (api_mods) job.
    }
}
