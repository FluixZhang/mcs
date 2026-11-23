//! Collapse display rows, never policy edges; preserve all distinct evidence.
use super::*;

// Publisher-declared loader, Modrinth and CurseForge project IDs (not titles or slugs).
// https://github.com/mezz/MezzConfig/blob/65e3d81fb3581d39fe895e50b467fe4e716bd34f/gradle.properties
// https://github.com/mezz/MezzConfigGui/blob/87b2978377f67f8ca686fccdade15920c6702da0/gradle.properties
const ALIASES: &[(&str, &str, &str, &str)] = &[
    ("mezz_config", "7tEfOcA7", "1689768", "MezzConfig"),
    ("mezz_config_gui", "BOHUKqOz", "1700987", "MezzConfig GUI"),
    // Tuinity/Moonrise @ dc27e877315df4b59e4dcb0d0680ddbd9094538c:
    // neoforge/src/main/resources/META-INF/neoforge.mods.toml and build.gradle.kts.
    ("moonrise", "KOHu7RCS", "1096335", "Moonrise"),
];

fn unresolved_key(edge: &Value) -> (Value, Option<&'static str>) {
    let source = edge["source"].as_str();
    let project = edge["_project_id"].as_str();
    for &(loader, mr, cf, title) in ALIASES {
        let matches = match source {
            Some("file") => edge["dependency_id"] == loader,
            Some("modrinth") => project == Some(mr),
            Some("curseforge") => project == Some(cf),
            _ => false,
        };
        if matches { return (json!(["publisher", loader]), Some(title)); }
    }
    if let Some(id) = project { return (json!(["project", source, id]), None); }
    (json!(["declaration", source, edge["dependency_id"]]), None)
}

// Both directions use exactly the same aggregation rules, including when the
// incoming projection has a smaller set of actual outer-file declarations.
fn merge(row: &mut Value, evidence: Value, publisher_title: Option<&str>) {
    if let Some(key) = ["provider_summary", "alias_summary"].into_iter().find(|key| evidence[*key].is_object()) {
        row[key] = evidence[key].clone();
        row["dependency_id"] = evidence["dependency_id"].clone();
        row["source"] = evidence["source"].clone();
        row["version_range"] = evidence["version_range"].clone();
        row["target_version"] = evidence["target_version"].clone();
    }
    if row["status"] != evidence["status"] {
        if matches!((row["status"].as_str(), evidence["status"].as_str()),
            (Some("shared_provider" | "root_matches_nested_mismatch" | "primary_with_aliases"), Some("satisfied")) |
            (Some("satisfied"), Some("shared_provider" | "root_matches_nested_mismatch" | "primary_with_aliases"))) {
            if evidence["status"] != "satisfied" {
                row["status_label"] = evidence["status_label"].clone();
                row["status"] = evidence["status"].clone();
            }
        } else {
            row["status"] = json!("mixed");
            row["status_label"] = json!("来源检查结果不同，请查看证据");
        }
    }
    for field in ["version_range","target_version"] {
        // The summary has a measured loader range and target version;
        // platform project pins neither confirm nor replace these.
        if row["provider_summary"].is_object() || row["alias_summary"].is_object() { continue; }
        if row[field] != evidence[field] { row[field] = Value::Null; }
    }
    // Grouped rows may combine local and multiple platform declarations.
    // Keep per-evidence labels; never choose an arbitrary conflicting name/link.
    if publisher_title.is_none() && row["dependency_name"] != evidence["dependency_name"] {
        row["dependency_name"] = Value::Null;
    }
    if row["dependency_url"] != evidence["dependency_url"] { row["dependency_url"] = Value::Null; }
    // Attribute the whole group only when every member has the same
    // measured declarers. Per-evidence attribution is always retained.
    if row.get("declared_by") != evidence.get("declared_by") { row.as_object_mut().unwrap().remove("declared_by"); }
    row["evidence"].as_array_mut().unwrap().push(evidence);
}

pub(super) fn regroup_target(group: &Value, first: &Value, rest: impl Iterator<Item = Value>) -> Value {
    let mut row = first.clone();
    row.as_object_mut().unwrap().remove("declared_sides");
    for field in ["source_file", "target_file", "kind", "embedded_only"] {
        if let Some(value) = group.get(field) { row[field] = value.clone(); }
    }
    row["evidence"] = json!([first]);
    for e in rest { merge(&mut row, e, None); }
    row
}

pub(super) fn group(rows: &[Value], truncated: &mut bool, max_bytes: usize) -> Vec<Value> {
    let mut indices = BTreeMap::new();
    let mut groups: Vec<Value> = Vec::new();
    // A platform project identifies a target file, not a particular loader ID.
    // If a summarized target is also used for another local declaration, keep
    // the separate identities (and the platform-only evidence) distinct.
    let target_key = |e: &Value| json!([e["source_file"],e["target_file"],e["kind"],e["embedded_only"]]).to_string();
    let mut summarized: BTreeMap<_, BTreeSet<&str>> = rows.iter()
        .filter(|e| (e["provider_summary"].is_object() || e["alias_summary"].is_object()) && e["target_file"].is_string())
        .map(|e| (target_key(e), BTreeSet::new())).collect();
    for e in rows.iter().filter(|e| e["source"] == "file" && e["target_file"].is_string()) {
        if let Some(ids) = summarized.get_mut(&target_key(e)) { ids.insert(e["dependency_id"].as_str().unwrap_or_default()); }
    }
    for edge in rows {
        // A local measured provider can be the declaring archive itself (e.g. nested
        // adventure and cloud in squaremap). The archive is not the dependency ID.
        let internal = edge["source"] == "file" && edge["target_file"].is_string()
            && edge["target_file"] == edge["source_file"];
        let (unmatched, publisher_title) = if internal {
            (json!(["within_archive",edge["dependency_id"]]), None)
        } else if matches!(edge["status"].as_str(), Some("embedded_providers" | "alias_only_unverified")) || (edge["source"] == "file"
            && summarized.get(&target_key(edge)).is_some_and(|ids| ids.len() > 1)) {
            (json!(["declaration",edge["source"],edge["dependency_id"]]), None)
        } else if edge["target_file"].is_null() {
            unresolved_key(edge)
        } else { (Value::Null, None) };
        let key = json!([edge["source_file"],edge["target_file"],edge["kind"],unmatched,edge["embedded_only"]]).to_string();
        let mut evidence = json!({"source":edge["source"],"dependency_id":edge["dependency_id"],
            "status":edge["status"],"status_label":edge["status_label"],
            "version_range":edge["version_range"],"target_version":edge["target_version"],
            "dependency_name":edge["dependency_name"],"dependency_url":edge["dependency_url"]});
        if let Some(summary) = edge.get("provider_summary") { evidence["provider_summary"] = summary.clone(); }
        if let Some(aliases) = edge.get("alias_summary") { evidence["alias_summary"] = aliases.clone(); }
        if let Some(shared) = edge.get("shared_provider") { evidence["shared_provider"] = shared.clone(); }
        if let Some(scope) = edge.get("verification_scope") { evidence["verification_scope"] = scope.clone(); }
        if let Some(ids) = edge.get("declared_by") { evidence["declared_by"] = ids.clone(); }
        if let Some(sides) = edge.get("declared_sides") { evidence["declared_sides"] = sides.clone(); }
        if let Some(&i) = indices.get(&key) {
            let row: &mut Value = &mut groups[i];
            merge(row, evidence, publisher_title);
        } else {
            let mut row = edge.clone();
            if internal { row["provided_in_source"] = json!(true); }
            row.as_object_mut().unwrap().remove("_project_id");
            if let Some(title) = publisher_title { row["dependency_name"] = json!(title); }
            row.as_object_mut().unwrap().remove("declared_sides");
            row["evidence"] = json!([evidence]);
            indices.insert(key,groups.len());
            groups.push(row);
        }
    }
    // The evidence envelope adds overhead: reapply the two-direction byte cap.
    // Preserve the visible prefix under both byte and per-direction pagination caps.
    groups.sort_by_key(|row| row["embedded_only"] == true);
    let mut bytes = 0usize;
    groups.retain(|row| {
        let size = row.to_string().len().saturating_mul(2);
        if bytes.saturating_add(size) > max_bytes { *truncated = true; false }
        else { bytes += size; true }
    });
    groups
}
