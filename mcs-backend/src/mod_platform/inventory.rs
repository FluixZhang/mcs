//! One bounded, read-only side policy for staging and registered-instance views.
use std::collections::{BTreeMap, VecDeque};
use super::*;
use crate::modmeta::{ModEnvironment, ModMetadata, ProvidedId};

pub struct InventoryFile<'a> {
    pub file: &'a str,
    pub sha1: &'a str,
    pub sha512: &'a str,
    pub size: u64,
    pub metadata: &'a ModMetadata,
    pub provided: &'a [ProvidedId],
    pub matches: Vec<&'a ProviderMatch>,
    pub enabled: bool,
}

pub fn assess_inventory(files: &[InventoryFile<'_>], minecraft: &str, loader: Option<crate::modpack::ModLoaderType>, loader_version: Option<&str>) -> Vec<EffectiveMetadata> {
    let mut results: Vec<_> = files.iter().map(|f| assess(&f.matches, f.sha1, f.sha512, f.size, f.metadata, minecraft, loader, loader_version)).collect();
    let candidates: Vec<_> = results.iter().map(|r| r.environment == Some(ModEnvironment::Client)).collect();
    let mut kept: Vec<_> = files.iter().zip(&results).map(|(f, r)| f.enabled && r.server_compatible != Some(false) && r.server_loadable != Some(false) && r.non_side_compatible != Some(false)).collect();
    // Missing platform evidence is not an empty dependency list. Without a
    // complete active inventory, no candidate may be automatically filtered.
    let mut deferred = files.iter().zip(&results).any(|(f,r)| f.enabled && !r.platform.dependencies_complete);
    let mut queue: VecDeque<_> = kept.iter().enumerate().filter_map(|(i, kept)| kept.then_some(i)).collect();
    let mut platform_ids: BTreeMap<(&str, &str, &str), Vec<(usize, &ProviderMatch)>> = BTreeMap::new();
    for (i, file) in files.iter().enumerate() {
        for matched in &file.matches {
            if matched.provider != crate::mod_enrichment::Provider::Modrinth { continue }
            if verified_file_facts(matched, file.sha1, file.sha512, file.size).is_none() { continue }
            let provider = matched.provider.as_str();
            platform_ids.entry((provider, "project", &matched.project_id)).or_default().push((i, matched));
            if let Some(id) = &matched.version_id { platform_ids.entry((provider, "version", id)).or_default().push((i, matched)); }
        }
    }
    let mut work = 0usize;
    'walk: while let Some(from) = queue.pop_front() {
        let file = &files[from];
        let mut edges: BTreeMap<usize, (String, String)> = BTreeMap::new();
        // Exact project/version relations are useful even when recursive graph
        // expansion is incomplete. Never compare IDs across provider namespaces.
        for dep in &results[from].platform.dependencies {
            if dep.kind != DependencyKind::Required { continue }
            let key = if let Some(id) = &dep.version_id { (dep.provider.as_str(), "version", id.as_str()) }
                else if let Some(id) = &dep.project_id { (dep.provider.as_str(), "project", id.as_str()) } else { continue };
            let matches = platform_ids.get(&key).map(Vec::as_slice).unwrap_or(&[]);
            work += matches.len() + 1;
            if work > 131072 { deferred = true; break 'walk }
            let possible: Vec<_> = matches.iter().filter_map(|(i, matched)| (
                dep.project_id.as_ref().is_none_or(|id| id == &matched.project_id)
                && dep.version_id.as_ref().is_none_or(|id| matched.version_id.as_ref() == Some(id))
            ).then_some(*i)).collect();
            if possible.iter().any(|i| kept[*i]) { continue }
            for i in possible {
                let evidence = (dep.project_id.as_ref().or(dep.version_id.as_ref()).cloned().unwrap_or_default(), dep.provider.clone());
                edges.insert(i, evidence);
            }
        }
        for (to, (dependency, source)) in edges {
            if to == from || !candidates[to] || results[to].server_loadable != Some(true) || results[to].non_side_compatible == Some(false) { continue }
            if results[to].required_by.len() < 16 && !results[to].required_by.iter().any(|r| r.file == file.file) {
                results[to].required_by.push(RequiredBy { file: file.file.into(), dependency, source });
            }
            // Keep the Modrinth client classification. Dependency retention is
            // conditional, not a claim that the mod has server functionality.
            results[to].auto_disable = false;
            results[to].compatible = None; results[to].server_compatible = None;
            results[to].incompatible_reason = None; results[to].side_source = "required_dependency".into();
            if files[to].enabled && !kept[to] { kept[to] = true; queue.push_back(to); }
        }
    }
    if deferred {
        for (candidate, result) in candidates.iter().zip(&mut results) {
            if *candidate && result.required_by.is_empty() { result.auto_disable = false; result.filter_deferred = true; }
        }
    }
    results
}
