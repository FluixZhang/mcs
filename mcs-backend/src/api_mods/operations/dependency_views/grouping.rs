//! Collapse display rows, never policy edges; preserve all distinct evidence.
use super::*;

pub(super) fn group(rows: &[Value], truncated: &mut bool) -> Vec<Value> {
    let mut indices = BTreeMap::new();
    let mut groups: Vec<Value> = Vec::new();
    for edge in rows {
        // Never guess that two unmatched opaque IDs belong to one project.
        let unmatched = if edge["target_file"].is_null() {
            json!([edge["source"],edge["dependency_id"]])
        } else { Value::Null };
        let key = json!([edge["source_file"],edge["target_file"],edge["kind"],unmatched]).to_string();
        let evidence = json!({"source":edge["source"],"dependency_id":edge["dependency_id"],
            "status":edge["status"],"status_label":edge["status_label"],
            "version_range":edge["version_range"],"target_version":edge["target_version"],
            "dependency_name":edge["dependency_name"],"dependency_url":edge["dependency_url"]});
        if let Some(&i) = indices.get(&key) {
            let row: &mut Value = &mut groups[i];
            if row["status"] != evidence["status"] {
                row["status"] = json!("mixed");
                row["status_label"] = json!("来源检查结果不同，请查看证据");
            }
            for field in ["version_range","target_version"] {
                if row[field] != evidence[field] { row[field] = Value::Null; }
            }
            // Grouped rows may combine local and multiple platform declarations.
            // Keep per-evidence labels; never choose an arbitrary conflicting name/link.
            for field in ["dependency_name","dependency_url"] {
                if row[field] != evidence[field] { row[field] = Value::Null; }
            }
            row["evidence"].as_array_mut().unwrap().push(evidence);
        } else {
            let mut row = edge.clone();
            row["evidence"] = json!([evidence]);
            indices.insert(key,groups.len());
            groups.push(row);
        }
    }
    // The evidence envelope adds overhead: reapply the two-direction byte cap.
    let mut bytes = 0usize;
    groups.retain(|row| {
        let size = row.to_string().len().saturating_mul(2);
        if bytes.saturating_add(size) > MAX_BYTES { *truncated = true; false }
        else { bytes += size; true }
    });
    groups
}
