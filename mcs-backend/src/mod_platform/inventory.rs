//! One bounded, read-only side policy for staging and registered-instance views.
use std::collections::{BTreeMap, VecDeque};
use super::*;
use crate::modmeta::{ModEnvironment, ModMetadata, ProvidedId, RangeMatch};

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
    // If a server root's declared dependency tree was truncated/corrupt, do not
    // claim that an unreferenced client file is definitely safe to filter out.
    let mut deferred = files.iter().zip(&kept).any(|(f, kept)| *kept && !f.metadata.server_facts_complete);
    let mut queue: VecDeque<_> = kept.iter().enumerate().filter_map(|(i, kept)| kept.then_some(i)).collect();
    let mut ids: BTreeMap<String, Vec<(usize, &ProvidedId)>> = BTreeMap::new();
    for (i, f) in files.iter().enumerate() {
        if !crate::modmeta::descriptor_matches_loader(f.metadata, loader) { continue }
        for provided in f.metadata.server_provided.as_deref().unwrap_or(f.provided) {
            ids.entry(provided.id.to_ascii_lowercase()).or_default().push((i, provided));
        }
    }
    let mut platform_ids: BTreeMap<(&str, &str, &str), Vec<(usize, &ProviderMatch)>> = BTreeMap::new();
    for (i, file) in files.iter().enumerate() {
        for matched in &file.matches {
            if verified_file_facts(matched, file.sha1, file.sha512, file.size).is_none() { continue }
            let provider = matched.provider.as_str();
            platform_ids.entry((provider, "project", &matched.project_id)).or_default().push((i, matched));
            if let Some(id) = &matched.version_id { platform_ids.entry((provider, "version", id)).or_default().push((i, matched)); }
            if provider == "curseforge" { if let Some(id) = &matched.file_id { platform_ids.entry((provider, "version", id)).or_default().push((i, matched)); } }
        }
    }
    let mut work = 0usize;
    'walk: while let Some(from) = queue.pop_front() {
        let file = &files[from];
        let mut edges: BTreeMap<usize, (String, String)> = BTreeMap::new();
        if crate::modmeta::descriptor_matches_loader(file.metadata, loader) {
            for dep in file.metadata.server_dependencies.as_deref().unwrap_or(&file.metadata.depends) {
                if matches!(dep.mod_id.as_str(), "minecraft" | "java" | "fabricloader" | "forge" | "neoforge") { continue }
                work += ids.get(&dep.mod_id.to_ascii_lowercase()).map_or(0, Vec::len) + 1;
                if work > 131072 { deferred = true; break 'walk }
                let possible: Vec<_> = ids.get(&dep.mod_id.to_ascii_lowercase()).into_iter().flatten().filter(|(_, provided)| {
                    match (&dep.version_range, &provided.provider_version) {
                        (None, _) => true,
                        (Some(range), Some(version)) => crate::modmeta::version_range_verdict(range, version) != RangeMatch::NoMatch,
                        (Some(_), None) => true, // uncertainty protects a possible dependency, never proves compatibility
                    }
                }).collect();
                if possible.iter().any(|(i, provided)| kept[*i] && match (&dep.version_range, &provided.provider_version) {
                    (None, _) => true, (Some(range), Some(version)) => crate::modmeta::version_range_verdict(range, version) == RangeMatch::Match, _ => false,
                }) { continue }
                for (i, _) in possible { edges.entry(*i).or_insert((dep.mod_id.clone(), "file".into())); }
            }
        }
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
                && dep.version_id.as_ref().is_none_or(|id| matched.version_id.as_ref() == Some(id) || (dep.provider == "curseforge" && matched.file_id.as_ref() == Some(id)))
            ).then_some(*i)).collect();
            if possible.iter().any(|i| kept[*i]) { continue }
            for i in possible {
                let evidence = (dep.project_id.as_ref().or(dep.version_id.as_ref()).cloned().unwrap_or_default(), dep.provider.clone());
                if dep.provider == "modrinth" { edges.insert(i, evidence); } else { edges.entry(i).or_insert(evidence); }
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
            if files[to].enabled && !kept[to] { kept[to] = true; deferred |= !files[to].metadata.server_facts_complete; queue.push_back(to); }
        }
    }
    if deferred {
        for (candidate, result) in candidates.iter().zip(&mut results) {
            if *candidate && result.required_by.is_empty() { result.auto_disable = false; result.filter_deferred = true; }
        }
    }
    results
}
