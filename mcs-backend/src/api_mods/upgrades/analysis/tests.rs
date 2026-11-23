use super::*;
use crate::modmeta::{ModDependencyRef, ProvidedId};

fn dep(id: &str, range: &str) -> ModDependencyRef {
    ModDependencyRef {
        mod_id: id.into(),
        version_range: Some(range.into()),
    }
}
pub(super) fn item(file: &str, id: &str, version: &str, deps: &[(&str, &str)]) -> Edit {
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
            server_dependencies: Some(deps.iter().map(|(i, r)| dep(i, r)).collect()),
            server_language_requirements: Some(vec![]),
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
fn linked_choice_moves_risk_from_forward_to_reverse_and_preserves_baseline() {
    let rows = [
        item("a.jar", "a", "1", &[]),
        item("b.jar", "b", "2", &[]),
        item("c.jar", "c", "1", &[("b", "<3")]),
        item("unrelated.jar", "u", "1", &[("never", "*")]),
    ];
    let a = item("a.jar", "a", "2", &[("b", ">=3")]);
    let b = item("b.jar", "b", "3", &[]);
    let alone = plan(&rows, std::slice::from_ref(&a));
    assert_eq!(alone.issues.len(), 1);
    assert_eq!(alone.issues[0].direction, "forward");
    let linked = plan(&rows, &[a.clone(), b.clone()]);
    assert_eq!(linked.issues.len(), 1);
    assert_eq!(linked.issues[0].direction, "reverse");
    assert_eq!(linked.issues[0].file, "c.jar");
    assert_eq!(linked.issues[0].code, "version_mismatch");
    assert_eq!(linked.changes.len(), 2);
    assert!(linked.baseline.is_empty());
    assert!(linked.requires_review);
    assert_eq!(
        linked.required_acceptances,
        plan(&rows, &[b, a.clone()]).required_acceptances
    );
    assert_ne!(
        linked.required_acceptances,
        plan(&rows, &[a, item("b.jar", "b", "4", &[])]).required_acceptances
    );
}
#[test]
fn shared_transitive_cycle_records_all_reasons_once_and_optional_never_installs() {
    let rows = [
        item("a", "a", "1", &[]),
        item("b", "b", "1", &[("d", "*")]),
        item("c", "c", "1", &[("d", "*")]),
        item("d", "d", "1", &[("b", "*"), ("c", "*")]),
    ];
    let mut a = item("a", "a", "2", &[("b", "*"), ("c", "*")]);
    a.metadata.recommends.push(dep("optional", "*"));
    let p = plan(&rows, &[a]);
    assert!(p.requires_review);
    assert!(p.required_acceptances.is_empty());
    assert!(
        p.cycles.is_empty(),
        "unmodified B/C/D cycle is not part of this edit"
    );
    assert_eq!(p.relations.len(), 3);
    assert_eq!(p.changes.len(), 1);
}
#[test]
fn duplicate_active_files_are_ambiguous_and_disabled_copies_do_not_count() {
    let mut disabled = item("off", "b", "5", &[]);
    disabled.enabled = false;
    let rows = [
        item("a", "a", "1", &[]),
        item("b1", "b", "1", &[]),
        item("b2", "b", "2", &[]),
        disabled,
    ];
    let p = plan(&rows, &[item("a", "a", "2", &[("b", ">=2")])]);
    assert_eq!(p.issues.len(), 1);
    assert_eq!(p.issues[0].code, "ambiguous_provider");
    assert_eq!(p.issues[0].providers.len(), 2);
    assert_eq!(p.baseline[0].code, "duplicate_provider");
}
#[test]
fn identical_bytes_in_a_second_enabled_library_are_not_a_clean_upgrade() {
    let rows = [
        item("lib1.jar", "", "1", &[]),
        item("lib2.jar", "", "2", &[]),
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
fn reverse_breaks_and_nested_alias_versions_are_checked() {
    let rows = [item("a", "a", "1", &[]), {
        let mut c = item("c", "c", "1", &[]);
        c.metadata.breaks.push(dep("lib", ">=3"));
        c
    }];
    let mut a = item("a", "a", "2", &[]);
    a.metadata
        .server_provided
        .as_mut()
        .unwrap()
        .push(ProvidedId {
            id: "lib".into(),
            provider_mod_id: "hidden".into(),
            provider_version: Some("3".into()),
            depth: 2,
        });
    let p = plan(&rows, &[a]);
    assert_eq!(p.issues[0].code, "incompatible");
    assert_eq!(p.issues[0].direction, "reverse");
    assert_eq!(p.issues[0].providers[0].version.as_deref(), Some("3"));
}
#[test]
fn incomplete_facts_are_not_empty_dependencies_and_disabled_update_remains_inactive() {
    let mut d = item("off", "b", "1", &[]);
    d.enabled = false;
    let rows = [item("a", "a", "1", &[("missing", "*")]), d.clone()];
    let mut a = item("a", "a", "2", &[]);
    a.file = "a-renamed".into();
    a.metadata.server_facts_complete = false;
    let p = plan(&rows, &[a]);
    assert_eq!(p.issues[0].code, "metadata_unknown");
    assert!(
        p.resolved.is_empty(),
        "unreadable facts do not prove an issue fixed"
    );
    d.metadata.depends.push(dep("x", "*"));
    d.sha512 = "new".into();
    let off = plan(&rows, &[d]);
    assert!(!off.requires_review);
    assert!(!off.changes[0].enabled);
}
#[test]
fn simultaneous_branches_keep_both_constraints_and_unrelated_edits_preserve_consent() {
    let rows = [
        item("root", "root", "1", &[]),
        item("a", "a", "1", &[]),
        item("b", "b", "1", &[]),
        item("d", "d", "1", &[]),
        item("u", "u", "1", &[]),
    ];
    let mut edits = vec![
        item("root", "root", "2", &[("a", "*"), ("b", "*")]),
        item("a", "a", "2", &[("d", ">=3")]),
        item("b", "b", "2", &[("d", "<2")]),
        item("d", "d", "2", &[]),
    ];
    let p = plan(&rows, &edits);
    assert_eq!(p.issues.len(), 2);
    assert!(p
        .issues
        .iter()
        .all(|i| i.dependency == "d" && i.code == "version_mismatch"));
    edits.push(item("u", "u", "2", &[]));
    assert_eq!(
        plan(&rows, &edits).required_acceptances,
        p.required_acceptances
    );
}
#[test]
fn exceeding_the_work_budget_cannot_be_mistaken_for_a_clean_plan() {
    let rows = [item("a", "a", "1", &[])];
    let mut replacement = item("a", "a", "2", &[]);
    replacement.metadata.server_dependencies =
        Some((0..GRAPH_BUDGET).map(|_| dep("b", "*")).collect());
    assert!(simulate(inv(&rows), &[replacement], &Runtime::new())
        .unwrap_err()
        .contains("预算"));
}
#[test]
fn fulfilled_runtime_requirements_alone_do_not_force_dependency_review() {
    let rows = [item("a", "a", "1", &[])];
    let a = item(
        "a",
        "a",
        "2",
        &[("minecraft", ">=1.20"), ("fabricloader", ">=0.16")],
    );
    let runtime = BTreeMap::from([
        ("minecraft".into(), Some("1.21".into())),
        ("fabric".into(), Some("0.18".into())),
    ]);
    assert!(
        !simulate(inv(&rows), &[a], &runtime)
            .unwrap()
            .requires_review
    );
}
#[test]
fn removing_an_alias_binds_reverse_missing_consent_to_the_specific_replacement() {
    let rows = [
        item("provider", "alias", "1", &[]),
        item("consumer", "c", "1", &[("alias", "*")]),
    ];
    let a = plan(&rows, &[item("provider", "different", "2", &[])]);
    let b = plan(&rows, &[item("provider", "different", "3", &[])]);
    assert_eq!(a.issues[0].previous_providers[0].file, "provider");
    assert_eq!(a.issues[0].code, "missing_required");
    assert_eq!(a.issues[0].direction, "reverse");
    assert_ne!(a.required_acceptances, b.required_acceptances);
    let mut consumer = item("consumer", "c", "2", &[("alias", "*")]);
    consumer.file = "consumer-new".into();
    let renamed = plan(&rows, &[consumer, item("provider", "different", "2", &[])]);
    assert_eq!(renamed.issues[0].file, "consumer-new");
    assert_eq!(renamed.issues[0].previous_providers[0].file, "provider");
}
#[test]
fn unrelated_implicit_fixes_are_not_proposed_and_removing_constraint_is_resolved() {
    let rows = [
        item("a", "a", "1", &[("missing", "*")]),
        item("u", "u", "1", &[("other", "*")]),
    ];
    let result = plan(&rows, &[item("a", "a", "2", &[])]);
    assert_eq!(result.resolved.len(), 1);
    assert_eq!(result.resolved[0].dependency, "missing");
    assert_eq!(result.changes.len(), 1);
    assert!(result.issues.is_empty());
}
#[test]
fn duplicate_edits_or_collisions_are_hard_errors() {
    let rows = [item("a", "a", "1", &[]), item("b", "b", "1", &[])];
    let mut a = item("a", "a", "2", &[]);
    assert!(simulate(inv(&rows), &[a.clone(), a.clone()], &Runtime::new()).is_err());
    a.file = "b".into();
    assert!(simulate(inv(&rows), &[a], &Runtime::new()).is_err());
}

fn fabric_bundle(version: &str) -> Edit {
    let mut e = item("api.jar", "fabric-api", version, &[("nested-alias", ">=3")]);
    e.metadata
        .server_provided
        .as_mut()
        .unwrap()
        .push(ProvidedId {
            id: "nested-alias".into(),
            provider_mod_id: "nested-module".into(),
            provider_version: Some("3".into()),
            depth: 2,
        });
    e
}

#[test]
fn satisfied_bundle_needs_no_review_even_when_renamed() {
    let old = fabric_bundle("1");
    let mut edit = fabric_bundle("2");
    edit.file = "api-new.jar".into();
    edit.metadata.recommends.push(dep("nested-alias", ">=3"));
    edit.metadata.breaks.push(dep("nested-alias", "<3"));
    let p = plan(&[old], &[edit]);
    assert!(!p.requires_review);
    assert!(p.relations.is_empty() && p.cycles.is_empty() && p.issues.is_empty());
    assert_eq!(p.changes[0].source.as_deref(), Some("api.jar"));
    assert_eq!(p.changes[0].file, "api-new.jar");
}

#[test]
fn removed_bundled_alias_is_still_evidence_for_a_renamed_consumer() {
    let mut edit = fabric_bundle("2");
    edit.metadata.server_provided.as_mut().unwrap().truncate(1);
    edit.file = "renamed.jar".into();
    let p = plan(&[fabric_bundle("1")], &[edit]);
    assert_eq!(p.issues[0].code, "missing_required");
    assert_eq!(p.issues[0].previous_providers[0].file, "api.jar");
}

#[test]
fn portablestorage_review_does_not_follow_shared_fabric_provider_to_unrelated_consumers() {
    let rows = [
        item("portable", "portable", "1", &[("fabric-api", "*")]),
        fabric_bundle("1"),
        item(
            "other",
            "other",
            "1",
            &[("fabric-api", "*"), ("unrelated-missing", "*")],
        ),
    ];
    let p = plan(
        &rows,
        &[item("portable", "portable", "2", &[("fabric-api", "*")])],
    );
    assert!(p.requires_review);
    assert!(p.cycles.is_empty() && p.baseline.is_empty() && p.resolved.is_empty());
    assert_eq!(p.relations.len(), 1);
    assert_eq!(p.relations[0].file, "portable");
    assert_eq!(p.relations[0].providers[0].file, "api.jar");
    let p = plan(&rows, &[fabric_bundle("2")]);
    assert_eq!(
        p.relations.len(),
        2,
        "both real reverse consumers remain visible"
    );
    assert!(p.relations.iter().all(|r| r.dependency == "fabric-api"));
}

#[test]
fn bundled_facts_do_not_satisfy_mismatched_runtime() {
    let rows = [fabric_bundle("1")];
    let mut edit = fabric_bundle("2");
    edit.metadata
        .server_dependencies
        .as_mut()
        .unwrap()
        .push(dep("minecraft", ">=1.22"));
    let runtime = Runtime::from([("minecraft".into(), Some("1.21".into()))]);
    let p = simulate(inv(&rows), &[edit], &runtime).unwrap();
    assert!(p.requires_review && p.relations.is_empty());
    assert_eq!(p.issues[0].code, "version_mismatch");
    assert_eq!(p.issues[0].dependency, "minecraft");
}

#[test]
fn bundle_does_not_mask_mismatch_conflict_unknown_or_external_duplicate() {
    let rows = [fabric_bundle("1")];
    let mut e = fabric_bundle("2");
    e.metadata.breaks.push(dep("nested-alias", ">=3"));
    e.metadata
        .server_dependencies
        .as_mut()
        .unwrap()
        .push(dep("nested-alias", ">=4"));
    let p = plan(&rows, &[e.clone()]);
    assert!(p.cycles.is_empty());
    assert_eq!(
        p.issues
            .iter()
            .map(|i| i.code.as_str())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["incompatible", "version_mismatch"])
    );
    assert_eq!(p.relations.len(), 2);
    e.metadata.server_provided.as_mut().unwrap()[1].provider_version = None;
    let p = plan(&rows, &[e]);
    assert!(p.issues.iter().any(|i| i.code == "version_unknown"));
    let p = plan(
        &[
            fabric_bundle("1"),
            item("standalone", "nested-alias", "3", &[]),
        ],
        &[fabric_bundle("2")],
    );
    assert!(p.issues.iter().any(|i| i.code == "duplicate_provider"));
    assert!(p.issues.iter().any(|i| i.code == "ambiguous_provider"));
    assert_eq!(p.relations[0].providers.len(), 2);
    let mut e = fabric_bundle("2");
    let aliases = e.metadata.server_provided.as_mut().unwrap();
    let mut second = aliases[1].clone();
    second.provider_mod_id = "other-module".into();
    aliases.push(second);
    let p = plan(&rows, &[e]);
    assert!(p.issues.iter().any(|i| i.code == "ambiguous_provider"));
    assert!(p.cycles.is_empty());
}

#[test]
fn identical_bytes_rename_keeps_direct_and_reverse_issues_in_baseline() {
    let rows = [
        item("a", "a", "1", &[("absent", "*")]),
        item("b", "b", "1", &[("a", ">=2")]),
    ];
    let mut rename = rows[0].clone();
    rename.file = "a-renamed".into();
    let p = plan(&rows, &[rename]);
    assert!(p.issues.is_empty() && p.resolved.is_empty());
    assert_eq!(p.baseline.len(), 2);
    assert!(p.required_acceptances.is_empty());
}
