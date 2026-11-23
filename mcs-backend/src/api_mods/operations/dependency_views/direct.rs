//! Describe (not resolve) a direct Fabric requirement with multiple measured providers.
use super::*;

struct Plan {
    range: Option<String>,
    status: &'static str,
    label: &'static str,
    summary: Value,
    summary_key: &'static str,
    emitted: bool,
}

fn classify(id: &str, p: &shared::Shared, range: Option<&str>, graph: &mut Edges) -> Option<Plan> {
    use modmeta::RangeMatch::*;
    if !p.root.is_empty() && (!p.standalone_shared || verdict(range, Some(&p.version)) != Match) { return None; }
    if p.aliases {
        // Preserve every mismatch or unknown. Even a matching alias version is
        // evidence about its declaring owner only, not an equivalent runtime.
        for versions in p.by_file.values() {
            for v in versions { if !graph.step() || verdict(range, Some(v)) != Match { return None; } }
        }
        let mut summary = json!({"primary_id":id,"alias_file_count":p.alias_files.len(),
            "examples":p.alias_examples.iter().map(|(file,owner,version)|json!({"file":file,"owner":owner,"version":version})).collect::<Vec<_>>()});
        let (status, label) = if !p.root_primary {
            ("alias_only_unverified", "仅发现其他组件声明此别名，未确认存在对应主模组")
        } else {
            summary["primary_file"] = json!(p.root);
            summary["primary_version"] = json!(p.version);
            ("primary_with_aliases", "独立主模组版本符合声明，其他内嵌组件仅声明此别名")
        };
        return Some(Plan { range: range.map(str::to_owned), status, label, summary,
            summary_key: "alias_summary", emitted: false });
    }
    let mut examples = BTreeSet::new();
    let (mut matching_files, mut mismatching_files) = (0, 0);
    for (file, versions) in &p.by_file {
        let (mut good, mut bad) = (false, false);
        for v in versions {
            if !graph.step() || file.len() > 255 { return None; }
            let matches = match verdict(range, Some(v)) {
                Match => { good = true; true }, NoMatch => { bad = true; false }, Unknown => return None,
            };
            let nested = file != &p.root || v != &p.version;
            // Sort mismatches first, then the explicitly identified root. Retain only
            // a bounded sample while still counting every enabled physical file.
            examples.insert((matches, nested, file, v));
            if examples.len() > 8 { examples.pop_last(); }
        }
        matching_files += usize::from(good);
        mismatching_files += usize::from(bad);
    }
    let (status, label) = match (p.root.is_empty(), mismatching_files) {
        (true, 0) => ("embedded_providers", "多个文件内含符合要求的版本，未判定加载器实际采用的副本"),
        (false, 1..) => ("root_matches_nested_mismatch", "独立文件版本符合要求，部分内嵌副本版本不符合声明"),
        _ => return None,
    };
    let summary = json!({"owner":p.owner,"file_count":p.by_file.len(),"matching_files":matching_files,
        "mismatching_files":mismatching_files,"examples":examples.into_iter().map(|(matches,nested,file,version)|
            json!({"file":file,"version":version,"matches":matches,"nested":nested})).collect::<Vec<_>>()});
    Some(Plan { range: range.map(str::to_owned), status, label, summary, summary_key: "provider_summary", emitted: false })
}

pub(super) fn project(mods: &mut [Value], graph: &mut Edges, index: &shared::Index, rows: &[&CachedFile], facts: &BTreeMap<&str,&Value>) {
    if graph.partial || index.ids.is_empty() { return; }
    let mut plans = BTreeMap::new();
    let mut plan_bytes = 0usize;
    for row in rows {
        if !graph.step() { return; }
        if !index.fabric.contains(&row.file) { continue; }
        let Some(fact) = facts.get(row.file.as_str()) else { continue; };
        let (Some(deps), Some(required)) = (fact["metadata"]["depends"].as_array(), fact["dependencies"].as_array()) else { continue; };
        // Require the exact direct declaration among measured server requirements;
        // do not promote a client-only declaration or a different nested range.
        let mut measured = BTreeSet::new();
        for dep in required {
            if !graph.step() { return; }
            if let Some(key) = nested::key(dep) { measured.insert(key); }
        }
        for dep in deps {
            if !graph.step() { return; }
            let Some(key) = nested::key(dep) else { continue; };
            if !measured.contains(&key) { continue; }
            let (id, range) = key;
            let Some(p) = index.ids.get(&id) else { continue; };
            if runtime(&id) || (!p.aliases && (p.by_file.len() < 2 || p.by_file.contains_key(&row.file)))
                || (p.aliases && (!row.enabled || p.root == row.file)) { continue; }
            if let Some(plan) = classify(&id, p, range.as_deref(), graph) {
                plan_bytes = plan_bytes.saturating_add(plan.summary.to_string().len().saturating_mul(2));
                if plan_bytes > graph.settings.max_bytes { graph.partial = true; return; }
                plans.insert((row.file.clone(), id), plan);
            }
        }
    }
    if plans.is_empty() || graph.partial { return; }
    // Veto other ranges, disabled/unknown alternatives, or contradictory local
    // findings for the same ID. Never normalize a prefix of the available rows.
    let cost = graph.rows.len().saturating_mul(2);
    if cost > graph.settings.max_work.saturating_sub(graph.work) { graph.partial = true; return; }
    graph.work += cost;
    let mut conflicts = BTreeSet::new();
    for edge in &graph.rows {
        if edge["source"] != "file" { continue; }
        let id = edge["dependency_id"].as_str().unwrap_or_default().to_ascii_lowercase();
        if edge["kind"] == "incompatible" && edge["status"] != "no_problem" { conflicts.insert(id.clone()); }
        let key = (edge["source_file"].as_str().unwrap_or_default().to_owned(), id);
        let Some(plan) = plans.get(&key) else { continue; };
        let p = &index.ids[&key.1];
        let valid = edge["kind"] == "required" && edge["version_range"].as_str() == plan.range.as_deref() &&
            match (edge["target_file"].as_str(), edge["target_version"].as_str()) {
                (None, None) => edge["status"] == "ambiguous_provider",
                (Some(f), Some(v)) if p.by_file.get(f).is_some_and(|vs| vs.contains(v)) => match verdict(plan.range.as_deref(), Some(v)) {
                    modmeta::RangeMatch::Match => matches!(edge["status"].as_str(), Some("satisfied" | "ambiguous_provider")),
                    modmeta::RangeMatch::NoMatch => edge["status"] == "version_mismatch",
                    _ => false,
                },
                _ => false,
            };
        if !valid { plans.remove(&key); }
    }
    plans.retain(|(_, id), _| !conflicts.contains(id));
    if plans.is_empty() { return; }
    // Commit the row and its two raw display overrides together; exhaustion
    // halfway through annotations must not leave the list reporting ambiguity.
    const DEP_PATHS: [&str; 2] = ["/diagnosis/dependencies", "/dependencies"];
    let mut annotation_work = 0usize;
    for m in mods.iter() {
        if !graph.step() { return; }
        for path in DEP_PATHS {
            annotation_work = annotation_work.saturating_add(m.pointer(path).and_then(Value::as_array).map_or(0, Vec::len));
        }
    }
    if annotation_work > graph.settings.max_work.saturating_sub(graph.work) { graph.partial = true; return; }
    graph.work += annotation_work;
    graph.rows.retain_mut(|edge| {
        if edge["source"] != "file" { return true; }
        let id = edge["dependency_id"].as_str().unwrap_or_default().to_ascii_lowercase();
        let key = (edge["source_file"].as_str().unwrap_or_default().to_owned(), id);
        let Some(plan) = plans.get_mut(&key) else { return true; };
        if plan.emitted { return false; }
        plan.emitted = true;
        let p = &index.ids[&key.1];
        edge["status"] = json!(plan.status);
        edge["status_label"] = json!(plan.label);
        let has_target = !p.root.is_empty() && (!p.aliases || p.root_primary);
        edge["target_file"] = json!(has_target.then_some(&p.root));
        edge["target_version"] = json!(has_target.then_some(&p.version));
        edge[plan.summary_key] = plan.summary.take();
        true
    });
    for m in mods {
        let file = m["file"].as_str().unwrap_or_default().to_owned();
        for path in DEP_PATHS {
            let Some(deps) = m.pointer_mut(path).and_then(Value::as_array_mut) else { continue; };
            for dep in deps {
                if !matches!(dep["status"].as_str(), Some("ambiguous_provider" | "satisfied")) || dep["kind"] != "depends" { continue; }
                let Some((id, range)) = nested::key(dep) else { continue; };
                if let Some(plan) = plans.get(&(file.clone(), id)).filter(|p| p.emitted && p.range == range && (dep["status"] == "ambiguous_provider" || p.summary_key == "alias_summary")) {
                    dep["display_status"] = json!(plan.status);
                }
            }
        }
    }
}
