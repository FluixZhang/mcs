use super::super::tests::{item, plan};
use super::*;
use crate::mod_platform::{DependencyKind, PlatformDependency};
fn rel(project: &str, version: Option<&str>, kind: DependencyKind) -> PlatformDependency {
    PlatformDependency {
        project_id: Some(project.into()),
        version_id: version.map(str::to_owned),
        kind,
    }
}
fn release(project: &str, v: &str, deps: Option<Vec<PlatformDependency>>) -> Release {
    Release::candidate("mr", project, v, deps).unwrap()
}
#[test]
fn release_only_requirement_is_never_silently_applied_or_satisfied_by_jar_id() {
    let rows = [
        item("root.jar", "root", "1", &[]),
        item("lib.jar", "LIB_PROJECT", "1", &[]),
    ];
    let mut edit = item("root.jar", "root", "2", &[]);
    edit.releases = vec![release(
        "ROOT",
        "v2",
        Some(vec![rel("LIB_PROJECT", None, DependencyKind::Required)]),
    )];
    let p = plan(&rows, &[edit.clone()]);
    assert!(p.requires_review);
    assert_eq!(p.issues[0].code, "platform_required_unknown");
    assert_eq!(p.issues[0].direction, "forward");
    let mut verified = rows.clone();
    verified[1]
        .releases
        .push(release("LIB_PROJECT", "lib1", Some(vec![])));
    let p = plan(&verified, &[edit]);
    assert!(p.required_acceptances.is_empty());
    assert!(p.requires_review);
    assert_eq!(p.relations[0].providers[0].file, "lib.jar");
}
#[test]
fn verified_installed_exact_reverse_constraint_tracks_candidate_release() {
    let mut root = item("root", "a", "1", &[]);
    root.releases.push(release("A", "a1", Some(vec![])));
    let mut consumer = item("app", "app", "1", &[]);
    consumer.releases.push(release(
        "APP",
        "app1",
        Some(vec![rel("A", Some("a1"), DependencyKind::Required)]),
    ));
    let rows = [root, consumer];
    let mut edit = item("root", "a", "2", &[]);
    edit.releases.push(release("A", "a2", Some(vec![])));
    let p = plan(&rows, &[edit.clone()]);
    assert!(p.requires_review);
    assert_eq!(p.issues[0].code, "platform_version_mismatch");
    assert_eq!(p.issues[0].direction, "reverse");
    edit.releases[0].version = "a3".into();
    assert_ne!(
        p.required_acceptances,
        plan(&rows, &[edit]).required_acceptances
    );
}
#[test]
fn unknown_direct_and_unverified_reverse_are_pinned_even_for_identical_release_bytes() {
    let mut unverified = item("cached", "cached", "1", &[]);
    let mut hint = release(
        "cached_project",
        "cached1",
        Some(vec![rel("ROOT", None, DependencyKind::Required)]),
    );
    hint.verified = false;
    unverified.releases.push(hint);
    let rows = [item("root", "a", "1", &[]), unverified];
    let mut edit = item("root", "a", "2", &[]);
    edit.releases = vec![release("ROOT", "r2", None)];
    let p = plan(&rows, &[edit.clone()]);
    assert!(p
        .issues
        .iter()
        .any(|i| i.direction == "forward" && i.code == "platform_declarations_unknown"));
    let reverse = p
        .issues
        .iter()
        .find(|i| i.direction == "reverse" && i.code == "platform_relation_unknown")
        .unwrap();
    assert_eq!(
        reverse.providers[0].version.as_deref(),
        Some("modrinth:ROOT@r2")
    );
    edit.releases[0].version = "r3".into();
    let next = plan(&rows, &[edit]);
    assert!(next
        .required_acceptances
        .iter()
        .all(|i| !p.required_acceptances.contains(i)));
}
#[test]
fn installed_matches_require_exact_size_and_hash_and_never_equate_provider_namespaces() {
    use crate::{
        mod_enrichment::{Provider as Platform, ProviderMatch},
        mod_platform::ExactFileMetadata,
        mod_scanner::ModHashes,
    };
    let mut r = item("dep.jar", "lib", "1", &[]);
    let digest = "c".repeat(128);
    let mut row = CachedFile {
        file: r.file.clone(),
        enabled_name: r.file.clone(),
        enabled: true,
        platform: false,
        size: 64,
        mtime_ns: 0,
        ctime_ns: None,
        inode: None,
        hashes: ModHashes {
            sha512: digest.clone(),
            ..Default::default()
        },
        metadata: r.metadata.clone(),
        provided: vec![],
        enrichment: Default::default(),
        is_bridge: false,
        missing_ms: None,
        first_seen_ms: 0,
        last_seen_ms: 0,
        parser_version: 0,
        last_generation: 0,
    };
    row.enrichment.file_metadata.push(ProviderMatch {
        provider: Platform::CurseForge,
        project_id: "123".into(),
        file_id: Some("456".into()),
        exact_file: Some(ExactFileMetadata {
            sha512: Some(digest),
            size: Some(63),
            dependencies: Some(vec![]),
            ..Default::default()
        }),
        ..Default::default()
    });
    assert!(!installed(&row)[0].verified);
    row.enrichment.file_metadata[0]
        .exact_file
        .as_mut()
        .unwrap()
        .size = Some(64);
    r.releases = installed(&row);
    assert!(r.releases[0].verified);
    let rows = [item("root.jar", "root", "1", &[]), r];
    let mut a = item("root.jar", "root", "2", &[]);
    a.releases.push(release(
        "ROOT",
        "r2",
        Some(vec![rel("123", Some("456"), DependencyKind::Required)]),
    ));
    let p = plan(&rows, &[a]);
    assert!(p
        .issues
        .iter()
        .any(|i| i.code == "platform_required_unknown"));
}

#[test]
fn verified_project_graph_cycle_and_explicit_empty_vs_absent() {
    let mut b = item("b", "b", "1", &[]);
    b.releases.push(release(
        "B",
        "bv",
        Some(vec![rel("A", None, DependencyKind::Required)]),
    ));
    let rows = [item("a", "a", "1", &[]), b];
    let mut a = item("a", "a", "2", &[]);
    a.releases = vec![release(
        "A",
        "av",
        Some(vec![rel("B", None, DependencyKind::Required)]),
    )];
    let p = plan(&rows, &[a.clone()]);
    assert_eq!(p.cycles, vec![vec!["a", "b"]]);
    assert!(p.issues.is_empty());
    assert!(p.requires_review);
    a.releases[0].dependencies = Some(vec![]);
    assert!(!plan(&rows[..1], &[a.clone()]).requires_review);
    a.releases[0].dependencies = None;
    assert!(plan(&rows[..1], &[a]).requires_review);
}

#[test]
fn exact_bundled_platform_declaration_is_not_an_external_install_or_self_cycle() {
    let rows = [item("root", "a", "1", &[])];
    let mut edit = item("root", "a", "2", &[]);
    edit.releases.push(release(
        "A",
        "a2",
        Some(vec![
            rel("A", Some("a2"), DependencyKind::Required),
            rel("embedded-project", None, DependencyKind::Embedded),
        ]),
    ));
    let p = plan(&rows, &[edit.clone()]);
    assert!(!p.requires_review);
    assert!(p.relations.is_empty() && p.cycles.is_empty());
    let mut separate = item("other", "other", "1", &[]);
    separate
        .releases
        .push(release("embedded-project", "v", Some(vec![])));
    let p = plan(&[rows[0].clone(), separate], &[edit]);
    assert!(p.requires_review);
    assert_eq!(p.relations.len(), 1);
    assert_eq!(p.relations[0].providers[0].file, "other");
}
