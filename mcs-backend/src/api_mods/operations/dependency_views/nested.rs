//! Read-only classification. A complete legacy report contains the union of server
//! requirements and the root descriptor. Their difference proves a nested declaration,
//! but cannot identify the declaring child. Only newer explicit facts supply those IDs.
use super::*;

type Range = Option<String>;
#[derive(Default)]
struct Declaration {
    direct: bool,
    ranges: BTreeMap<Range, BTreeSet<String>>,
    blocked: bool,
}

pub(super) fn key(dep: &Value) -> Option<(String, Range)> {
    let range = dep.get("version_range")?;
    let id = dep["mod_id"].as_str()?;
    if id.is_empty() || id.len() > 128 || range.as_str().is_some_and(|r| r.len() > 256) { return None; }
    Some((id.to_ascii_lowercase(), if range.is_null() { None } else { Some(range.as_str()?.into()) }))
}

fn declarations(row: &CachedFile, fact: &Value, graph: &mut Edges) -> Option<BTreeMap<String, Declaration>> {
    let meta = &fact["metadata"];
    if fact["complete"] != true || !fact.get("parse_error")?.is_null() || !fact["issues"].as_array()?.is_empty()
        || meta["nested_jars"].as_array()?.is_empty() { return None; }
    let mut ids: BTreeMap<String, Declaration> = BTreeMap::new();
    for dep in fact["dependencies"].as_array()? {
        if !graph.step() { return None; }
        let (id, range) = key(dep)?;
        ids.entry(id).or_default().ranges.entry(range).or_default();
    }
    // Direct ID is decisive, even if nested code asks for a different range.
    for field in ["depends", "recommends", "breaks"] {
        for dep in meta[field].as_array()? {
            if !graph.step() { return None; }
            if let Some(d) = ids.get_mut(&dep["mod_id"].as_str()?.to_ascii_lowercase()) { d.direct = true; }
        }
    }
    for dep in row.metadata.depends.iter().chain(&row.metadata.recommends).chain(&row.metadata.breaks) {
        if !graph.step() { return None; }
        if let Some(d) = ids.get_mut(&dep.mod_id.to_ascii_lowercase()) { d.direct = true; }
    }
    if let Some(deps) = meta.get("display_dependencies").filter(|d| !d.is_null()) {
        for dep in deps.as_array()? {
            if !graph.step() { return None; }
            if let Some(d) = ids.get_mut(&dep["mod_id"].as_str()?.to_ascii_lowercase()) { d.direct = true; }
        }
    }
    if let Some(raw) = meta.get("nested_dependency_declarers") {
        let owners = raw.as_array()?;
        if owners.len() > 256 { return None; } // Parser attribution budget, also enforce on saved input.
        for dep in owners {
            if !graph.step() { return None; }
            let (id, range) = key(dep)?;
            let name = dep["declarer_mod_id"].as_str()?;
            if name.is_empty() || name.len() > 128 { return None; }
            ids.get_mut(&id)?.ranges.get_mut(&range)?.insert(name.to_owned());
        }
    }
    Some(ids)
}

pub(super) fn project(mods: &mut [Value], graph: &mut Edges, providers: &mut shared::Index, rows: &[&CachedFile], facts: &BTreeMap<&str,&Value>) {
    if graph.partial { return; }
    let mut sources = BTreeMap::new();
    for row in rows {
        if !graph.step() { return; }
        if !row.enabled { continue; }
        if providers.ids.is_empty() && facts.get(row.file.as_str()).is_none_or(|f| !f["metadata"]["nested_dependency_declarers"].is_array()) { continue; }
        if let Some(decls) = facts.get(row.file.as_str()).and_then(|f| declarations(row, f, graph)) {
            sources.insert(row.file.as_str(), decls);
        }
    }
    if sources.is_empty() { return; }
    let mut edges = std::mem::take(&mut graph.rows);
    // Veto the entire ID on contradictory evidence; don't obscure unknown/disabled
    // alternatives just because another copy was positively identified.
    let mut conflicts = BTreeSet::new();
    for edge in &mut edges {
        if !graph.step() { break; }
        if edge["source"] != "file" { continue; }
        let file = edge["source_file"].as_str().unwrap_or_default();
        let id = edge["dependency_id"].as_str().unwrap_or_default().to_ascii_lowercase();
        if edge["kind"] == "incompatible" && edge["status"] != "no_problem" { conflicts.insert(id.clone()); }
        let Some(d) = sources.get_mut(file).and_then(|s| s.get_mut(&id)) else { continue; };
        let range = edge["version_range"].as_str();
        let p = providers.providers(graph, file, &id, "required", range);
        let known = p.is_some_and(|p| match edge["target_file"].as_str() {
            Some(t) => !graph.issues.contains_key(t) && p.by_file.get(t).is_some_and(|vs| edge["target_version"].as_str().is_some_and(|v| vs.contains(v))),
            None => edge["status"] == "ambiguous_provider" && p.by_file.len() > 1,
        });
        let owners = d.ranges.get(&range.map(str::to_owned));
        if edge["kind"] != "required" || !matches!(edge["status"].as_str(), Some("satisfied" | "ambiguous_provider"))
            || owners.is_none() || !known || graph.issues.contains_key(file) { d.blocked = true; }
        if !d.direct && edge["kind"] == "required" {
            if let Some(owners) = owners.filter(|s| !s.is_empty()) {
                let value = json!(owners);
                let bytes = (value.to_string().len() + 16) * 2;
                if graph.bytes.saturating_add(bytes) > graph.settings.max_bytes { graph.partial = true; break; }
                graph.bytes += bytes;
                edge["declared_by"] = value;
            }
        }
    }
    // Also check ranges whose only provider is the source: no independent-file
    // edge may have been emitted for them. Never draw conclusions from a prefix.
    for (file, decls) in &mut sources {
        for (id, d) in decls {
            if !graph.step() { break; }
            d.blocked |= conflicts.contains(id) || !d.ranges.keys().all(|r| graph.step() && providers.providers(graph, file, id, "required", r.as_deref()).is_some());
        }
    }
    // Commit transformations as one pass: never consume half a bundled-provider
    // group and leave its remaining carriers presented as independent targets.
    if edges.len() > graph.settings.max_work.saturating_sub(graph.work) { graph.partial = true; }
    if !graph.partial {
        graph.work += edges.len();
        let mut bundled = BTreeSet::new();
        edges.retain_mut(|edge| {
            if edge["source"] != "file" { return true; }
            let file = edge["source_file"].as_str().unwrap_or_default();
            let id = edge["dependency_id"].as_str().unwrap_or_default().to_ascii_lowercase();
            let Some(d) = sources.get(file).and_then(|s| s.get(&id)).filter(|d| !d.blocked) else { return true; };
            if !d.direct {
                edge["embedded_only"] = json!(true);
                edge["status"] = json!("embedded_requirement");
                edge["status_label"] = json!("内嵌组件声明此依赖，已核对提供方及版本");
            } else if let Some(p) = providers.ids.get(&id).filter(|p| p.root.is_empty() && p.by_file.len() > 1) {
                // State what this JAR contains, not which copy the loader chose.
                if let Some(v) = p.by_file.get(file).filter(|vs| vs.len() == 1).and_then(|vs| vs.first()) {
                    if !bundled.insert((file.to_owned(), id, edge["version_range"].as_str().map(str::to_owned))) { return false; }
                    edge["target_file"] = json!(file); edge["target_version"] = json!(v);
                    edge["status"] = json!("bundled_provider"); edge["status_label"] = json!("当前文件内含符合要求的版本，未判定加载器实际采用的副本");
                }
            }
            true
        });
        if !bundled.is_empty() {
            for m in mods {
                if !graph.step() { break; }
                let Some(file) = m["file"].as_str().map(str::to_owned) else { continue; };
                let Some(deps) = m.pointer_mut("/diagnosis/dependencies").and_then(Value::as_array_mut) else { continue; };
                for dep in deps {
                    if !graph.step() { break; }
                    if dep["status"] == "ambiguous_provider" && dep["kind"] == "depends"
                        && key(dep).is_some_and(|(id, r)| bundled.contains(&(file.clone(), id, r))) {
                        dep["display_status"] = json!("bundled_provider");
                    }
                }
            }
        }
    }
    graph.rows = edges;
}
