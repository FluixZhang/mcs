use super::*;
use crate::modmeta::{self, ModDependencyRef, ModEnvironment, RangeMatch};

#[derive(Clone)]
struct Provider {
    file: String,
    planned: Option<usize>,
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

fn compatible(meta: &ModMetadata, env: ValidationEnvironment<'_>) -> bool {
    meta.environment != Some(ModEnvironment::Client) && meta.parse_error.is_none()
        && (modmeta::descriptor_matches_loader(meta, env.loader) || inspection::declared_library(meta, env.loader))
        && meta.server_facts_complete && meta.server_provided.is_some() && meta.server_dependencies.is_some()
        && declarations(meta, env.loader).iter().all(|dep| match builtin(&dep.mod_id, env) {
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

pub(super) fn resolve(results: &mut [ArtifactValidation], env: ValidationEnvironment<'_>, installed: &[CachedFile]) {
    // Evaluate built-ins first: a wrong-MC/wrong-loader planned file cannot be
    // used as an authoritative provider by another artifact in this batch.
    for result in results.iter_mut() {
        if result.metadata.environment == Some(ModEnvironment::Client) {
            result.risk("client_only_environment", "模组声明仅客户端运行；服务端发布必须先明确确认风险");
        }
        for (language, range) in result.language_requirements.clone() {
            if env.loader == Some(ModLoaderType::Forge) && matches!(language.as_str(), "javafml" | "lowcodefml") {
                let dependency = ModDependencyRef { mod_id: format!("forge_language_{language}"), version_range: Some(range) };
                check_required(result, &dependency, verdict(&dependency, env.loader_version), false);
            } else {
                // NeoForge's FML language version is independent of the
                // NeoForge distribution version; custom languages are separate
                // providers as well. The environment API has neither fact.
                result.risk("loader_language_version_unknown", format!("缺少语言 Loader {language} 的实际版本，无法验证 {range}"));
            }
        }
        let mut deps = declarations(&result.metadata, env.loader);
        for dep in &result.declared_dependencies { if !deps.contains(dep) { deps.push(dep.clone()); } }
        for dep in &deps {
            if let Some(actual) = builtin(&dep.mod_id, env) {
                match actual {
                    Err(error) => result.blockers.push(error),
                    Ok(version) => {
                        // Java presence/version is not invented, even for '*'.
                        if version.is_none() {
                            result.risk(if dep.mod_id.eq_ignore_ascii_case("java") { "java_version_unknown" } else { "environment_version_unknown" },
                                format!("实际 {} 版本未知，无法验证依赖", dep.mod_id));
                        } else { check_required(result, dep, verdict(dep, version), false); }
                    }
                }
            }
        }
    }
    let mut providers = Vec::new();
    for row in installed.iter().filter(|r| r.enabled && r.missing_ms.is_none() && r.hashes.is_valid()) {
        if compatible(&row.metadata, env) {
            // server_provided contains the declaring nested mod's own version.
            // Do not substitute root metadata.version or unversioned record IDs.
            for declaration in row.metadata.server_provided.as_deref().unwrap_or_default() {
                providers.push(Provider { file: row.file.clone(), planned: None, declaration: declaration.clone() });
            }
        }
    }
    for (index, result) in results.iter().enumerate() {
        if result.blockers.is_empty() && compatible(&result.metadata, env) && result.declared_dependencies.iter().all(|dep| match builtin(&dep.mod_id, env) {
            None => true, Some(Err(_)) => false, Some(Ok(version)) => version.is_some() && verdict(dep, version) == RangeMatch::Match,
        }) {
            for declaration in &result.provided {
                providers.push(Provider { file: result.file_name.clone(), planned: Some(index), declaration: declaration.clone() });
            }
        }
    }
    // A cache cannot report nested breaks today; make that gap explicit, rather
    // than claiming that a fully traversed dependency list proves no conflicts.
    let nested_cache_gap = installed.iter().any(|r| r.enabled && r.missing_ms.is_none()
        && compatible(&r.metadata, env) && !r.metadata.nested_jars.is_empty());
    let incomplete_cache = installed.iter().any(|r| r.enabled && r.missing_ms.is_none()
        && (!r.hashes.is_valid() || !r.metadata.server_facts_complete));
    let language_cache_gap = installed.iter().any(|r| r.enabled && r.missing_ms.is_none()
        && compatible(&r.metadata, env) && r.metadata.descriptor.as_deref().is_some_and(|d| d.ends_with(".toml")));
    let snapshot = results.to_vec();
    for (index, result) in results.iter_mut().enumerate() {
        if language_cache_gap { result.risk("installed_language_requirements_unknown", "已安装缓存未保留 modLoader/loaderVersion 语言约束，无法据缓存完整验证语言 Loader 兼容性"); }
        if nested_cache_gap { result.risk("installed_nested_breaks_unknown", "已安装缓存没有嵌套 breaks 字段，无法完整排除其反向冲突"); }
        if incomplete_cache { result.risk("installed_facts_incomplete", "部分已启用缓存缺少完整核验事实，未用作依赖满足证据"); }
        let mut deps = declarations(&result.metadata, env.loader);
        for dep in &result.declared_dependencies { if !deps.contains(dep) { deps.push(dep.clone()); } }
        for dep in deps {
            if builtin(&dep.mod_id, env).is_some() { continue; }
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
        // Installed root breaks can prohibit the newly planned provider too.
        for row in installed.iter().filter(|r| r.enabled && r.missing_ms.is_none() && r.hashes.is_valid() && compatible(&r.metadata, env)) {
            for dep in &row.metadata.breaks {
                for declaration in &snapshot[index].provided {
                    if declaration.id.eq_ignore_ascii_case(&dep.mod_id) {
                        check_break(result, dep, verdict(dep, declaration.provider_version.as_deref()), &row.file);
                    }
                }
            }
        }
        for row in installed.iter().filter(|r| r.missing_ms.is_none()) {
            if base_jar_name(&row.file).is_some_and(|name| name.eq_ignore_ascii_case(&result.file_name)) {
                result.blockers.push(format!("同名文件或停用变体已存在: {}", row.file));
            }
            if !result.sha512.is_empty() && row.hashes.is_valid() && row.hashes.sha512 == result.sha512 {
                result.blockers.push(format!("相同 SHA-512 文件已存在: {}", row.file));
            }
        }
        for (other_index, other) in snapshot.iter().enumerate() {
            if index == other_index { continue; }
            if result.file_name.eq_ignore_ascii_case(&other.file_name) {
                result.blockers.push(format!("计划中重复文件名: {}", other.file_name));
            }
            if !result.sha512.is_empty() && result.sha512 == other.sha512 {
                result.blockers.push(format!("计划中重复 SHA-512: {}", other.file_name));
            }
        }
        // Include client root IDs for collision detection, never for satisfaction.
        let mut ids: Vec<_> = result.provided.iter().map(|p| p.id.clone()).collect();
        if let Some(id) = &result.metadata.mod_id { if !ids.contains(id) { ids.push(id.clone()); } }
        for id in ids {
            for row in installed.iter().filter(|r| r.enabled && r.missing_ms.is_none() && r.hashes.is_valid()
                && (modmeta::descriptor_matches_loader(&r.metadata, env.loader) || inspection::declared_library(&r.metadata, env.loader))) {
                if row.metadata.mod_id.as_deref().is_some_and(|v| v.eq_ignore_ascii_case(&id))
                    || row.metadata.server_provided.as_deref().unwrap_or_default().iter().any(|p| p.id.eq_ignore_ascii_case(&id)) {
                    result.blockers.push(format!("模组 ID {id} 与 {} 冲突", row.file));
                }
            }
            for provider in providers.iter().filter(|p| p.planned != Some(index) && p.declaration.id.eq_ignore_ascii_case(&id)) {
                result.blockers.push(format!("模组 ID {id} 与 {} 冲突", provider.file));
            }
            for (other_index, other) in snapshot.iter().enumerate() {
                if other_index != index && (other.metadata.mod_id.as_deref().is_some_and(|v| v.eq_ignore_ascii_case(&id)) || other.provided.iter().any(|p| p.id.eq_ignore_ascii_case(&id))) {
                    result.blockers.push(format!("模组 ID {id} 与 {} 冲突", other.file_name));
                }
            }
        }
        result.blockers.sort(); result.blockers.dedup();
    }
}
