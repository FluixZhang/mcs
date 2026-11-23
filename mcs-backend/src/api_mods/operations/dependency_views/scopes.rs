//! Root descriptor side evidence. Applied after the server diagnostic graph has been read;
//! never used to resolve platform IDs or change a server diagnosis.
use super::*;
use modmeta::{DisplayDependency, ModEnvironment};

pub(super) fn attach(graph: &mut Edges, rows: &[&CachedFile], facts: &BTreeMap<&str, &Value>, local: &BTreeMap<String, Vec<Target>>) {
    // Index only emitted local edges (bounded by the request’s edge limit). Preserve measured verdicts and
    // all alternative providers rather than synthesizing a second unmeasured relationship.
    let mut index: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    for (i, edge) in graph.rows.iter().enumerate().filter(|(_, e)| e["source"] == "file") {
        index.entry((edge["source_file"].as_str().unwrap_or_default().to_owned(),
            edge["dependency_id"].as_str().unwrap_or_default().to_owned(), edge["kind"].as_str().unwrap_or_default().to_owned(),
            edge["version_range"].as_str().map(str::to_owned))).or_default().push(i);
    }
    for row in rows {
        if !graph.step() { break; }
        let mut observe = |dep: &DisplayDependency, graph: &mut Edges| {
            if !matches!(dep.kind.as_str(), "required" | "optional" | "incompatible") { return; }
            let key = (row.file.clone(), dep.mod_id.clone(), dep.kind.clone(), dep.version_range.clone());
            if !index.contains_key(&key) {
                if runtime(&dep.mod_id) { return; } // Runtime verdicts come exclusively from diagnostics.
                let first = graph.rows.len();
                let range = dep.version_range.as_deref();
                let targets = local.get(&dep.mod_id.to_ascii_lowercase()).map(Vec::as_slice).unwrap_or_default();
                if targets.is_empty() {
                    graph.add(relation(&row.file, None, &dep.mod_id, "file", &dep.kind, range, modmeta::RangeMatch::Unknown));
                }
                for t in targets {
                    if !graph.step() { break; }
                    if t.file != row.file { graph.add(relation(&row.file, Some(t), &dep.mod_id, "file", &dep.kind, range, verdict(range, t.version.as_deref()))); }
                }
                if graph.rows.len() == first { return; }
                index.insert(key.clone(), (first..graph.rows.len()).collect());
            }
            if let Some(side) = dep.side {
                let side = match side { ModEnvironment::Both => "both", ModEnvironment::Client => "client", ModEnvironment::Server => "server" };
                for &i in &index[&key] {
                    if !graph.step() { break; }
                    let sides = graph.rows[i].as_object_mut().unwrap().entry("declared_sides").or_insert_with(||json!([])).as_array_mut().unwrap();
                    if !sides.iter().any(|s| s == side) { sides.push(json!(side)); }
                }
            }
        };
        if let Some(deps) = facts.get(row.file.as_str()).and_then(|fact| fact["metadata"]["display_dependencies"].as_array()) {
            for raw in deps {
                if !graph.step() { break; }
                match serde_json::from_value::<DisplayDependency>(raw.clone()) {
                    Ok(dep) => observe(&dep, graph),
                    Err(_) => graph.note(&row.file, "本地依赖声明无法读取"),
                }
            }
        } else if let Some(deps) = &row.metadata.display_dependencies {
            for dep in deps {
                if !graph.step() { break; }
                observe(dep, graph);
            }
        }
    }
}
