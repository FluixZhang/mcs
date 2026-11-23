//! An archive's identities are its bytes and its own root descriptor declarations.
//! Dependency providers (including aliases and jar-in-jar libraries) are broader.
use serde_json::{json, Value};
use std::collections::BTreeMap;

const SCHEMA: u64 = 2;

/// Upgrade only the duplicate projection of a matching report, in memory. The sync
/// cache need not contain server facts; no jar reads or new diagnosis are necessary.
pub(super) fn refresh(report: &mut Value) {
    if !report.is_object() || report["duplicate_groups_schema"].as_u64() == Some(SCHEMA) {
        return;
    }
    let mut states = BTreeMap::new();
    let mut groups = BTreeMap::<(&str, String), BTreeMap<&str, bool>>::new();
    let mut add = |kind, key: &str, file, enabled| {
        if !key.trim().is_empty() {
            groups.entry((kind, key.to_ascii_lowercase())).or_default().insert(file, enabled);
        }
    };
    for row in report["mods"].as_array().into_iter().flatten() {
        let (Some(file), Some(enabled)) = (row["file"].as_str(), row["enabled"].as_bool()) else { continue };
        states.insert(file, enabled);
        if let Some(id) = row["mod_id"].as_str() {
            add("mod_id", id, file, enabled);
        }
    }
    for row in report["files"].as_array().into_iter().flatten() {
        let Some((file, &enabled)) = row["file"].as_str().and_then(|f| states.get_key_value(f)) else { continue };
        if let Some(hash) = row["sha512"].as_str().filter(|s| s.len() == 128 && s.bytes().all(|b| b.is_ascii_hexdigit())) {
            add("sha512", hash, *file, enabled);
        }
    }
    for row in report["local_facts"].as_array().into_iter().flatten() {
        let Some((file, &enabled)) = row["file"].as_str().and_then(|f| states.get_key_value(f)) else { continue };
        for p in row["provided"].as_array().into_iter().flatten() {
            // Multi-mod Forge descriptors may declare more than one actual root mod.
            if p["depth"].as_u64() == Some(0) && p["id"] == p["provider_mod_id"] {
                if let Some(id) = p["id"].as_str() { add("mod_id", id, *file, enabled); }
            }
        }
    }
    let groups = groups.into_iter().filter(|(_, files)| files.len() > 1).map(|((kind, key), files)| {
        json!({"kind":kind, "key":key, "files":files.keys().collect::<Vec<_>>(),
            "enabled_count":files.values().filter(|enabled| **enabled).count()})
    }).collect();
    report["duplicate_groups"] = Value::Array(groups);
    report["duplicate_groups_schema"] = json!(SCHEMA);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_report_rebuilds_root_collisions_without_losing_dependency_evidence() {
        let hash = "1".repeat(128);
        let mut report = json!({"mods":[{"file":"a.jar","enabled":true,"mod_id":"A"},
            {"file":"b.jar.disabled","enabled":false,"mod_id":"farmersdelight"}],
            "files":[{"file":"a.jar","sha512":hash},{"file":"b.jar.disabled","sha512":hash}],
            "duplicate_groups":[{"kind":"mod_id","key":"shared-lib","files":["a.jar","b.jar.disabled"]}],
            "local_facts":[{"file":"a.jar","provided":[
                {"id":"FarmersDelight","provider_mod_id":"FarmersDelight","depth":0},
                {"id":"shared-lib","provider_mod_id":"shared-lib","depth":2},
                {"id":"other-alias","provider_mod_id":"A","depth":1}]},
                {"file":"b.jar.disabled","provided":[
                {"id":"shared-lib","provider_mod_id":"shared-lib","depth":2},
                {"id":"other-alias","provider_mod_id":"farmersdelight","depth":1}]}]});
        let providers = report["local_facts"].clone();
        refresh(&mut report);
        assert_eq!(report["duplicate_groups"],json!([
            {"kind":"mod_id","key":"farmersdelight","enabled_count":1,"files":["a.jar","b.jar.disabled"]},
            {"kind":"sha512","key":hash,"enabled_count":1,"files":["a.jar","b.jar.disabled"]}]));
        assert_eq!(report["local_facts"], providers);
    }
}
