use super::*;
use crate::modmeta::{ProvidedId};

pub(super) fn item(file: &str, id: &str, version: &str) -> Edit {
    Edit {
        source: Some(file.into()),
        file: file.into(),
        sha512: format!("{file}-{version}"),
        enabled: true,
        releases: vec![],
        metadata: ModMetadata {
            version: Some(version.into()),
            mod_id: Some(id.into()),
            descriptor: Some("fabric.mod.json".into()),
            server_facts_complete: true,
            server_provided: Some(vec![ProvidedId {
                id: id.into(),
                provider_mod_id: id.into(),
                provider_version: Some(version.into()),
                depth: 0,
            }]),
            ..Default::default()
        },
    }
}
fn inv(rows: &[Edit]) -> Inventory<'_> {
    rows.iter()
        .map(|e| {
            (
                e.file.as_str(),
                Jar {
                    sha: &e.sha512,
                    releases: &e.releases,
                    meta: &e.metadata,
                    enabled: e.enabled,
                },
            )
        })
        .collect()
}
pub(super) fn plan(rows: &[Edit], edits: &[Edit]) -> Analysis {
    simulate(inv(rows), edits, &Runtime::new()).unwrap()
}

#[test]
fn identical_bytes_in_a_second_enabled_library_are_not_a_clean_upgrade() {
    let rows = [
        item("lib1.jar", "", "1"),
        item("lib2.jar", "", "2"),
    ];
    let mut replacement = rows[0].clone();
    replacement.source = Some("lib2.jar".into());
    replacement.file = "lib2.jar".into();
    replacement.metadata.server_provided = Some(vec![]);
    let report = plan(&rows, &[replacement]);
    assert!(report.requires_review);
    assert!(report
        .issues
        .iter()
        .any(|i| i.code == "duplicate_content" && i.providers.len() == 2));
}
#[test]
fn duplicate_edits_or_collisions_are_hard_errors() {
    let rows = [item("a", "a", "1"), item("b", "b", "1")];
    let mut a = item("a", "a", "2");
    assert!(simulate(inv(&rows), &[a.clone(), a.clone()], &Runtime::new()).is_err());
    a.file = "b".into();
    assert!(simulate(inv(&rows), &[a], &Runtime::new()).is_err());
}

#[test]
fn absent_platform_data_requires_review_without_inventing_local_edges() {
    let rows = [item("a", "a", "1"), item("b", "b", "1")];
    let edit = item("a", "a", "2");
    let report = plan(&rows, &[edit]);
    assert!(report.relations.is_empty() && report.cycles.is_empty());
    assert!(report.issues.iter().any(|i| i.direction == "forward" && i.code == "platform_declarations_unknown"));
    assert!(report.issues.iter().any(|i| i.direction == "reverse" && i.code == "platform_declarations_unknown"));
}

#[test]
fn legacy_in_memory_dependency_fields_cannot_reintroduce_local_upgrade_edges() {
    use crate::modmeta::ModDependencyRef;
    let mut rows = [item("a.jar", "a", "1"), item("b.jar", "b", "1")];
    for row in &mut rows {
        row.releases = vec![Release::candidate("mr", &row.file, "v1", Some(vec![])).unwrap()];
        row.metadata.depends = vec![ModDependencyRef { mod_id: "absent".into(), version_range: Some(">=99".into()) }];
        row.metadata.server_dependencies = Some(row.metadata.depends.clone());
        row.metadata.breaks = vec![ModDependencyRef { mod_id: "b".into(), version_range: Some("*".into()) }];
    }
    let mut edit = rows[0].clone();
    edit.sha512 = "changed-bytes".into();
    let report = plan(&rows, &[edit]);
    assert!(report.issues.is_empty(), "{:?}", report.issues);
    assert!(report.relations.is_empty() && report.cycles.is_empty());
    assert!(report.required_acceptances.is_empty() && !report.requires_review);
}

#[test]
fn legacy_language_facts_do_not_require_review_but_environment_and_metadata_still_do() {
    let mut row = item("a.jar", "a", "1");
    row.releases = vec![Release::candidate("mr", "A", "a1", Some(vec![])).unwrap()];
    let rows = [row];
    let mut edit = rows[0].clone();
    edit.sha512 = "changed-bytes".into();
    let mut cached = serde_json::to_value(&edit.metadata).unwrap();
    cached["server_language_requirements"] = serde_json::json!([["javafml", "[99,)"]]);
    cached["server_has_language_providers"] = serde_json::json!(true);
    edit.metadata = serde_json::from_value(cached).unwrap();
    let report = plan(&rows, &[edit.clone()]);
    assert!(report.issues.is_empty(), "{:?}", report.issues);
    assert!(report.required_acceptances.is_empty() && !report.requires_review);

    let runtime = Runtime::from([("fabricloader".into(), Some("0.15.11".into()))]);
    let mut wrong_loader = edit.clone();
    wrong_loader.metadata.descriptor = Some("META-INF/mods.toml".into());
    let report = simulate(inv(&rows), &[wrong_loader], &runtime).unwrap();
    assert!(report.issues.iter().any(|i| i.code == "loader_mismatch"));

    edit.metadata.mc_range = Some("1.7.10".into());
    let report = plan(&rows, &[edit.clone()]);
    assert!(report.issues.iter().any(|i| i.code == "minecraft_version_unverified"));
    edit.metadata.environment = Some(ModEnvironment::Client);
    let report = plan(&rows, &[edit.clone()]);
    assert!(report.issues.iter().any(|i| i.code == "client_only"));
    edit.metadata.environment = None;
    edit.metadata.parse_error = Some("invalid descriptor".into());
    let report = plan(&rows, &[edit]);
    assert!(report.issues.iter().any(|i| i.code == "metadata_unknown"));
}
