use super::*;
use crate::modmeta::{self, ModDependencyRef, ModEnvironment, RangeMatch};

#[derive(Clone)]
struct Provider {
    file: String,
    declaration: ProvidedId,
}

// None = not a built-in. Some(None) = present, but runtime version unknown.
fn builtin<'a>(id: &str, env: ValidationEnvironment<'a>) -> Option<Result<Option<&'a str>, String>> {
    let id = id.to_ascii_lowercase();
    match id.as_str() {
        "minecraft" => Some(Ok((!env.mc_version.is_empty()).then_some(env.mc_version))),
        "java" => Some(Ok(env.java_version.filter(|s| !s.is_empty()))),
        "fabricloader" | "fabric-loader" | "fabric" | "quilt_loader" | "quiltloader" | "quilt" | "forge" | "neoforge" => {
            let expected = match id.as_str() {
                "forge" => ModLoaderType::Forge,
                "neoforge" => ModLoaderType::NeoForge,
                "quilt_loader" | "quiltloader" | "quilt" => ModLoaderType::Quilt,
                _ => ModLoaderType::Fabric,
            };
            Some(if env.loader == Some(expected) { Ok(env.loader_version.filter(|s| !s.is_empty())) }
                else { Err(format!("依赖 Loader {id}，实际为 {}", env.loader.map(loader_str).unwrap_or("无 Loader"))) })
        }
        _ => None,
    }
}

fn verdict(dependency: &ModDependencyRef, version: Option<&str>) -> RangeMatch {
    match dependency.version_range.as_deref() {
        None | Some("*") => RangeMatch::Match,
        Some(range) => version.map(|v| modmeta::version_range_verdict(range, v)).unwrap_or(RangeMatch::Unknown),
    }
}

pub(super) fn declarations(meta: &ModMetadata, loader: Option<ModLoaderType>) -> Vec<ModDependencyRef> {
    let mut deps = meta.depends.clone();
    if let Some(server) = &meta.server_dependencies {
        for dep in server { if !deps.contains(dep) { deps.push(dep.clone()); } }
    }
    // Forge's display mc_range/loader_range can come from optional or breaks
    // entries. Only the typed required list is authoritative for TOML mods.
    if !meta.descriptor.as_deref().is_some_and(|d| d.ends_with(".toml")) {
    if let Some(range) = &meta.mc_range {
        let dep = ModDependencyRef { mod_id: "minecraft".into(), version_range: Some(range.clone()) };
        if !deps.contains(&dep) { deps.push(dep); }
    }
    if let (Some(range), Some(loader)) = (&meta.loader_range, loader) {
        let dep = ModDependencyRef {
            mod_id: match loader { ModLoaderType::Fabric => "fabricloader", ModLoaderType::Quilt => "quilt_loader", _ => loader_str(loader) }.into(),
            version_range: Some(range.clone()),
        };
        if !deps.contains(&dep) { deps.push(dep); }
    }
    }
    deps
}

fn provider_metadata_ok(meta: &ModMetadata, env: ValidationEnvironment<'_>) -> bool {
    meta.environment != Some(ModEnvironment::Client) && meta.parse_error.is_none()
        && (modmeta::descriptor_matches_loader(meta, env.loader) || inspection::declared_library(meta, env.loader))
        && meta.server_facts_complete && meta.server_provided.is_some() && meta.server_dependencies.is_some()
}

fn compatible(meta: &ModMetadata, env: ValidationEnvironment<'_>) -> bool {
    provider_metadata_ok(meta, env) && declarations(meta, env.loader).iter().all(|dep| match builtin(&dep.mod_id, env) {
        None => true,
        Some(Err(_)) => false,
        Some(Ok(version)) => version.is_some() && verdict(dep, version) == RangeMatch::Match,
    })
}

fn check_required(result: &mut ArtifactValidation, dep: &ModDependencyRef, matched: RangeMatch, absent: bool) {
    let range = dep.version_range.as_deref().unwrap_or("*");
    if absent {
        if !result.missing_server_dependencies.contains(&dep.mod_id) { result.missing_server_dependencies.push(dep.mod_id.clone()); }
        result.risk(format!("missing_dependency_{}", dep.mod_id), format!("未找到已启用且兼容的依赖 {} ({range})", dep.mod_id));
    } else {
        match matched {
            RangeMatch::Match => {}
            RangeMatch::NoMatch => result.blockers.push(format!("依赖 {} 版本不兼容，需要 {range}", dep.mod_id)),
            RangeMatch::Unknown => result.risk("dependency_version_unknown", format!("无法确定依赖 {} 是否满足 {range}（未知版本或不支持的约束）", dep.mod_id)),
        }
    }
}

fn matches_providers(dep: &ModDependencyRef, providers: &[Provider]) -> (RangeMatch, bool) {
    let mut matched = RangeMatch::NoMatch;
    let mut absent = true;
    for p in providers.iter().filter(|p| p.declaration.id.eq_ignore_ascii_case(&dep.mod_id)) {
        absent = false;
        match verdict(dep, p.declaration.provider_version.as_deref()) {
            RangeMatch::Match => return (RangeMatch::Match, false),
            RangeMatch::Unknown => matched = RangeMatch::Unknown,
            RangeMatch::NoMatch => {}
        }
    }
    (matched, absent)
}

fn check_break(result: &mut ArtifactValidation, dep: &ModDependencyRef, matched: RangeMatch, context: &str) {
    match matched {
        RangeMatch::Match => result.blockers.push(format!("breaks 冲突: {context} 与 {} ({})", dep.mod_id, dep.version_range.as_deref().unwrap_or("*"))),
        RangeMatch::Unknown => result.risk("breaks_version_unknown", format!("无法确定 breaks 冲突: {context} 与 {}", dep.mod_id)),
        RangeMatch::NoMatch => {}
    }
}

fn language_version<'a>(language: &str, env: ValidationEnvironment<'a>) -> Option<&'a str> {
    if env.language_providers_ambiguous { None } else if env.loader == Some(ModLoaderType::Forge) && matches!(language, "javafml" | "lowcodefml") {
        env.loader_version
    } else {
        env.language_versions.iter().find(|(id, _)| id == language).map(|(_, version)| version.as_str())
    }
}

fn check_language(result: &mut ArtifactValidation, language: &str, range: &str, env: ValidationEnvironment<'_>, context: &str) {
    let actual = language_version(language, env);
    match actual.map(|version| modmeta::version_range_verdict(range, version)).unwrap_or(RangeMatch::Unknown) {
        RangeMatch::Match => {},
        RangeMatch::NoMatch => result.blockers.push(format!("{context}: 语言 Loader {language} 版本 {} 不兼容，需要 {range}", actual.unwrap_or_default())),
        RangeMatch::Unknown => result.risk("loader_language_version_unknown", format!("{context}: 缺少语言 Loader {language} 的实际版本或约束不可判定，无法验证 {range}")),
    }
}
/// Installed constraints belong to the shared snapshot, not each candidate.
/// Group by (language, range, verdict), preserve all failure counts, and render
/// bounded examples once for the batch. Full declarations remain in local_facts.
fn check_installed_languages(result: &mut ArtifactValidation, env: ValidationEnvironment<'_>, installed: &[CachedFile]) {
    use std::collections::{BTreeMap, BTreeSet};
    let mut groups: BTreeMap<(String, String, u8), (usize, BTreeSet<String>)> = BTreeMap::new();
    let mut affected = [BTreeSet::new(), BTreeSet::new()];
    for row in installed.iter().filter(|r| r.enabled && r.missing_ms.is_none() && r.hashes.is_valid() && compatible(&r.metadata, env)) {
        for (language, range) in row.metadata.server_language_requirements.as_deref().unwrap_or_default().iter().collect::<BTreeSet<_>>() {
            let verdict = language_version(language, env).map(|version| modmeta::version_range_verdict(range, version)).unwrap_or(RangeMatch::Unknown);
            let kind = match verdict { RangeMatch::Match => continue, RangeMatch::Unknown => 0, RangeMatch::NoMatch => 1 };
            affected[kind].insert(row.file.as_str());
            let group = groups.entry((language.clone(), range.clone(), kind as u8)).or_default();
            group.0 += 1;
            group.1.insert(row.file.clone());
            if group.1.len() > 2 { group.1.pop_last(); }
        }
    }
    let brief = |s: &str| -> String { s.chars().take(80).collect() };
    for (kind, files) in affected.iter().enumerate() {
        if files.is_empty() { continue; }
        let grouped: Vec<_> = groups.iter().filter(|((_, _, verdict), _)| *verdict == kind as u8).collect();
        let examples: Vec<_> = grouped.iter().take(4).map(|((language, range, _), (count, names))| {
            let current = language_version(language, env).map(|v| format!("，当前 {}", brief(v))).unwrap_or_default();
            format!("{} {}{}（{} 个文件，例如 {}）", brief(language), brief(range), current, count, names.iter().map(|name| brief(name)).collect::<Vec<_>>().join("、"))
        }).collect();
        let state = if kind == 0 { "实际版本未知或约束不可判定" } else { "版本不兼容" };
        let message = format!("已安装语言 Loader {state}：{} 项不同约束，影响 {} 个文件。示例：{}。完整约束见详细分析记录。", grouped.len(), files.len(), examples.join("；"));
        if kind == 0 { result.risk("loader_language_version_unknown", message); }
        else { result.blockers.push(message); }
    }
}
pub(super) fn resolve(results: &mut [ArtifactValidation], mut env: ValidationEnvironment<'_>, installed: &[CachedFile]) {
    env.language_providers_ambiguous |= results.iter().any(|r| r.metadata.server_has_language_providers)
        || installed.iter().any(|r| r.enabled && r.missing_ms.is_none() && r.metadata.server_has_language_providers);
    // Evaluate built-ins first: a wrong-MC/wrong-loader planned file cannot be
    // used as an authoritative provider by another artifact in this batch.
    let mut providers = Vec::new();
    for result in results.iter_mut() {
        let mut builtins_known = true;
        if result.metadata.environment == Some(ModEnvironment::Client) {
            result.risk("client_only_environment", "模组声明仅客户端运行；服务端发布必须先明确确认风险");
        }
        for (language, range) in result.language_requirements.clone() {
            check_language(result, &language, &range, env, "待安装模组");
        }
        let mut deps = declarations(&result.metadata, env.loader);
        for dep in &result.declared_dependencies { if !deps.contains(dep) { deps.push(dep.clone()); } }
        for dep in &deps {
            if let Some(actual) = builtin(&dep.mod_id, env) {
                match actual {
                    Err(error) => result.blockers.push(error),
                    Ok(None) => {
                        builtins_known = false;
                        result.risk(if dep.mod_id.eq_ignore_ascii_case("java") { "java_version_unknown" } else { "environment_version_unknown" },
                            format!("实际 {} 版本未知，无法验证依赖", dep.mod_id));
                    }
                    Ok(Some(current)) => match verdict(dep, Some(current)) {
                        RangeMatch::Match => {},
                        RangeMatch::Unknown => {
                            builtins_known = false;
                            check_required(result, dep, RangeMatch::Unknown, false);
                        }
                        RangeMatch::NoMatch => {
                            let range = dep.version_range.as_deref().unwrap_or("*");
                            let message = format!("依赖 {} 版本不兼容，当前 {current}，需要 {range}", dep.mod_id);
                            if dep.mod_id.eq_ignore_ascii_case("neoforge") {
                                result.risk("neoforge_version_mismatch", message);
                            } else {
                                result.blockers.push(message);
                            }
                        }
                    },
                }
            }
        }
        // A known NeoForge mismatch requires consent, not a missing-dependency
        // warning on every other artifact that depends on this provider.
        if builtins_known && result.blockers.is_empty() && provider_metadata_ok(&result.metadata, env) {
            for declaration in &result.provided {
                providers.push(Provider { file: result.file_name.clone(), declaration: declaration.clone() });
            }
        }
    }
    for row in installed.iter().filter(|r| r.enabled && r.missing_ms.is_none() && r.hashes.is_valid()) {
        if compatible(&row.metadata, env) {
            // server_provided contains the declaring nested mod's own version.
            // Do not substitute root metadata.version or unversioned record IDs.
            for declaration in row.metadata.server_provided.as_deref().unwrap_or_default() {
                providers.push(Provider { file: row.file.clone(), declaration: declaration.clone() });
            }
        }
    }
    let incomplete_cache = installed.iter().any(|r| r.enabled && r.missing_ms.is_none()
        && (!r.hashes.is_valid() || !r.metadata.server_facts_complete));
    let language_cache_gap = installed.iter().any(|r| r.enabled && r.missing_ms.is_none()
        && compatible(&r.metadata, env) && r.metadata.server_language_requirements.is_none() && (r.metadata.descriptor.as_deref().is_some_and(|d| d.ends_with(".toml")) || !r.metadata.nested_jars.is_empty()));
    if let Some(result) = results.first_mut() {
        if language_cache_gap { result.risk("installed_language_requirements_unknown", "已安装缓存未保留 modLoader/loaderVersion 语言约束，无法据缓存完整验证语言 Loader 兼容性"); }
        check_installed_languages(result, env, installed);
    }
    let filenames: Vec<_> = results.iter().map(|r| r.file_name.clone()).collect();
    for (index, result) in results.iter_mut().enumerate() {
        if incomplete_cache { result.risk("installed_facts_incomplete", "部分已启用缓存缺少完整核验事实，未用作依赖满足证据"); }
        let mut deps = declarations(&result.metadata, env.loader);
        for dep in &result.declared_dependencies { if !deps.contains(dep) { deps.push(dep.clone()); } }
        for dep in deps {
            if builtin(&dep.mod_id, env).is_some() { continue; }
            let mut files = providers.iter().filter(|p| p.declaration.id.eq_ignore_ascii_case(&dep.mod_id)).map(|p| &p.file);
            if files.next().is_some_and(|first| files.any(|file| file != first)) {
                result.risk("ambiguous_dependency_provider", format!("多个启用文件提供 {}，无法确认实际加载版本", dep.mod_id));
                continue;
            }
            let (matched, absent) = matches_providers(&dep, &providers);
            check_required(result, &dep, matched, absent);
        }
        let mut breaks = result.breaks.clone();
        for dep in &result.metadata.breaks { if !breaks.contains(dep) { breaks.push(dep.clone()); } }
        for dep in breaks {
            let matched = match builtin(&dep.mod_id, env) {
                Some(Ok(version)) => verdict(&dep, version),
                Some(Err(_)) => RangeMatch::NoMatch,
                None => { let (matched, absent) = matches_providers(&dep, &providers); if absent { RangeMatch::NoMatch } else { matched } }
            };
            check_break(result, &dep, matched, "待安装模组");
        }
        for row in installed.iter().filter(|r| r.missing_ms.is_none()) {
            if base_jar_name(&row.file).is_some_and(|name| name.eq_ignore_ascii_case(&result.file_name)) {
                result.blockers.push(format!("同名文件或停用变体已存在: {}", row.file));
            }
        }
        for (other_index, other) in filenames.iter().enumerate() {
            if index == other_index { continue; }
            if result.file_name.eq_ignore_ascii_case(other) {
                result.blockers.push(format!("计划中重复文件名: {other}"));
            }
        }
        result.blockers.sort(); result.blockers.dedup();
    }
}
