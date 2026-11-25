//! The report-wide completeness flag is for inventory/automatic filtering.
//! An explicit batch needs the outgoing requirements of the *remaining* files.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn survivor_risks(
    report: &Value,
    graph: &BTreeMap<&str, &Value>,
    roots: &BTreeSet<String>,
    removed: &BTreeSet<String>,
    work: &mut usize,
) -> Result<Vec<String>, ApiError> {
    let invalid = || conflict("依赖分析报告不完整，请重新运行“模组信息分析”");
    let mut inventory = BTreeMap::new();
    for row in report["files"].as_array().ok_or_else(invalid)? {
        let name = row["file"].as_str().ok_or_else(invalid)?;
        if inventory.insert(name, &row["sha512"]).is_some() {
            return Err(invalid());
        }
    }
    let mut unknown = BTreeSet::new();
    let mut enabled_count = 0;
    for row in report["mods"].as_array().ok_or_else(invalid)? {
        let file = row["file"].as_str().ok_or_else(invalid)?;
        let (base, state) = split_state(file).ok_or_else(invalid)?;
        if inventory.remove(file) != Some(&row["hashes"]["sha512"])
            || row["enabled"] != state.enabled()
            || row.get("environment").is_none()
            || row.get("environment") != row["metadata_assessment"].get("environment")
            || row["is_bridge"] != (base == BRIDGE_COMPANION)
            || graph.contains_key(file) != state.enabled()
        {
            return Err(invalid());
        }
        if !state.enabled() {
            continue;
        }
        enabled_count += 1;
        let graph_row = graph[file];
        if graph_row["is_bridge"] != row["is_bridge"] {
            return Err(invalid());
        }
        let survives = !removed.contains(file);
        let platform = &row["metadata_assessment"]["platform"];
        if !platform["dependencies_complete"]
            .as_bool()
            .ok_or_else(invalid)?
            && survives
        {
            unknown.insert(format!(
                "{file}：没有查到它的完整依赖列表。"
            ));
        }
        // Both arrays are generated in declaration order. A missing resolution
        // (including an ambiguous one) is a damaged snapshot, not a warning.
        let declarations = platform["dependencies"].as_array().ok_or_else(invalid)?;
        let resolutions = row["dependencies"].as_array().ok_or_else(invalid)?;
        if declarations.len() != resolutions.len() {
            return Err(invalid());
        }
        let mut declared = BTreeSet::new();
        for (dep, resolution) in declarations.iter().zip(resolutions) {
            budget(work, 1).map_err(|e| conflict(&e))?;
            if dep["provider"] != "modrinth" {
                return Err(invalid());
            }
            let (project, version) = (dep["project_id"].as_str(), dep["version_id"].as_str());
            if project.is_none() && version.is_none() {
                return Err(invalid());
            }
            let label = format!(
                "modrinth:{}{}",
                project.unwrap_or("version"),
                version.map(|id| format!("@{id}")).unwrap_or_default()
            );
            let kind = match dep["kind"].as_str() {
                Some("required") => {
                    declared.insert(label.clone());
                    "depends"
                }
                Some("unknown") => "depends",
                Some("optional" | "embedded" | "tool" | "include") => "recommends",
                Some("incompatible") => "breaks",
                _ => return Err(invalid()),
            };
            if resolution["mod_id"] != label || resolution["kind"] != kind {
                return Err(invalid());
            }
        }
        let mut affected = BTreeSet::new();
        let mut unmatched = BTreeSet::new();
        for edge in graph_row["dependencies"].as_array().ok_or_else(invalid)? {
            let label = edge["dependency"].as_str().ok_or_else(invalid)?;
            if !declared.remove(label) {
                return Err(invalid());
            }
            let providers = edge["providers"].as_array().ok_or_else(invalid)?;
            if providers.is_empty() {
                unmatched.insert(label);
            }
            budget(work, providers.len() + 1).map_err(|e| conflict(&e))?;
            for provider in providers {
                let name = provider
                    .as_str()
                    .filter(|p| graph.contains_key(*p))
                    .ok_or_else(invalid)?;
                if removed.contains(name) {
                    affected.insert(label);
                }
            }
        }
        if !declared.is_empty() {
            return Err(invalid());
        }
        for dep in resolutions {
            budget(work, 1).map_err(|e| conflict(&e))?;
            let kind = dep["kind"].as_str().ok_or_else(invalid)?;
            if matches!(kind, "recommends" | "breaks") {
                continue;
            }
            let label = dep["mod_id"].as_str().ok_or_else(invalid)?;
            match dep["status"].as_str().ok_or_else(invalid)? {
                // Do not offer acknowledgement in lieu of resolving a known
                // ambiguous impact, even if the graph would cascade this file.
                "ambiguous_provider" if !roots.contains(file) && affected.contains(label) => {
                    return Err(conflict(&format!(
                        "{file} 的必需依赖 {label} 存在多个可能提供者，无法安全确认级联计划"
                    )));
                }
                // Another release of the requested project is not a verified
                // provider. Don't cascade on it, but disclose its removal to
                // the surviving requester rather than claiming no impact.
                "release_id_mismatch"
                    if survives
                        && dep["provider_file"]
                            .as_str()
                            .is_some_and(|p| removed.contains(p)) =>
                {
                    unknown.insert(format!("{file}：仍将启用；必需依赖 {label} 指定的发布版本与本次停用的本地文件不一致，影响未核实"));
                }
                "unknown" | "ambiguous_provider"
                    if survives && (dep["status"] == "unknown" || unmatched.contains(label)) =>
                {
                    unknown.insert(format!(
                        "{file}：仍将启用，但无法确定必需依赖 {label} 的提供者"
                    ));
                }
                "unknown"
                | "ambiguous_provider"
                | "satisfied"
                | "missing"
                | "disabled"
                | "release_id_mismatch" => {}
                _ => return Err(invalid()),
            }
        }
    }
    if !inventory.is_empty() || graph.len() != enabled_count {
        return Err(invalid());
    }
    Ok(unknown.into_iter().collect())
}
