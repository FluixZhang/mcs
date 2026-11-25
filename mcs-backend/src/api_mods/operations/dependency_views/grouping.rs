//! Collapse display rows, never policy edges; preserve all distinct evidence.
use super::*;

fn unresolved_key(edge: &Value) -> (Value, Option<&'static str>) {
    let source = edge["source"].as_str();
    let project = edge["_project_id"].as_str();
    if let Some((mr, title)) = source.zip(project).and_then(|(s, p)| crate::mod_enrichment::publisher_project(s, p)) {
        return (json!(["publisher", mr]), Some(title));
    }
    if let Some(id) = project {
        return (json!(["project", source, id]), None);
    }
    (json!(["declaration", source, edge["dependency_id"]]), None)
}

fn merge(row: &mut Value, evidence: Value, publisher_title: Option<&str>) {
    // An unpinned project match makes no statement about a pin. Retain
    // the more specific result rather than reporting a platform disagreement.
    if row["status"] == "project_match" {
        row["status"] = evidence["status"].clone();
        row["status_label"] = evidence["status_label"].clone();
    } else if evidence["status"] != "project_match" && row["status"] != evidence["status"] {
        row["status"] = json!("mixed");
        row["status_label"] = json!("平台检查结果不同，请查看证据");
    }
    for field in ["version_range", "target_version", "target_release_id", "requested_version", "local_release_version"] {
        if row[field] != evidence[field] {
            row[field] = Value::Null;
        }
    }
    // Keep per-evidence labels; never choose an arbitrary conflicting name/link.
    if publisher_title.is_none() && row["dependency_name"] != evidence["dependency_name"] {
        row["dependency_name"] = Value::Null;
    }
    if row["dependency_url"] != evidence["dependency_url"] {
        row["dependency_url"] = Value::Null;
    }
    row["evidence"].as_array_mut().unwrap().push(evidence);
}

pub(super) fn group(rows: &[Value], truncated: &mut bool, max_bytes: usize) -> Vec<Value> {
    let mut indices = BTreeMap::new();
    let mut groups: Vec<Value> = Vec::new();
    for edge in rows {
        let (unmatched, publisher_title) = if edge["target_file"].is_null() {
            unresolved_key(edge)
        } else {
            (Value::Null, None)
        };
        let key = json!([
            edge["source_file"],
            edge["target_file"],
            edge["kind"],
            unmatched
        ])
        .to_string();
        let evidence = json!({"source":edge["source"],"dependency_id":edge["dependency_id"],
            "status":edge["status"],"status_label":edge["status_label"],
            "requested_version":edge["requested_version"], "local_release_version":edge["local_release_version"],
            "target_release_id":edge["target_release_id"], "version_range":edge["version_range"],"target_version":edge["target_version"],
            "dependency_name":edge["dependency_name"],"dependency_url":edge["dependency_url"]});
        if let Some(&i) = indices.get(&key) {
            let row: &mut Value = &mut groups[i];
            merge(row, evidence, publisher_title);
        } else {
            let mut row = edge.clone();
            row.as_object_mut().unwrap().remove("_project_id");
            if let Some(title) = publisher_title {
                row["dependency_name"] = json!(title);
            }
            row["evidence"] = json!([evidence]);
            indices.insert(key, groups.len());
            groups.push(row);
        }
    }
    // The evidence envelope adds overhead: reapply the two-direction byte cap.
    let mut bytes = 0usize;
    groups.retain(|row| {
        let size = row.to_string().len().saturating_mul(2);
        if bytes.saturating_add(size) > max_bytes {
            *truncated = true;
            false
        } else {
            bytes += size;
            true
        }
    });
    groups
}
