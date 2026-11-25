use super::*;
use crate::{
    mod_enrichment::{Provider, ProviderMatch},
    mod_platform::{ExactFileMetadata, PlatformDependency},
    mod_scanner::{Enrichment, ModHashes},
    modmeta,
};
fn row(id: &str) -> CachedFile {
    CachedFile {
        file: format!("{id}.jar"),
        enabled_name: format!("{id}.jar"),
        enabled: true,
        platform: false,
        size: 100,
        mtime_ns: 0,
        ctime_ns: None,
        inode: None,
        hashes: ModHashes {
            sha1: "a".repeat(40),
            ..Default::default()
        },
        metadata: modmeta::ModMetadata {
            mod_id: Some(id.into()),
            version: Some("1.0".into()),
            ..Default::default()
        },
        provided: vec![modmeta::ProvidedId {
            id: id.into(),
            provider_mod_id: id.into(),
            provider_version: Some("1.0".into()),
            depth: 0,
        }],
        enrichment: Enrichment::default(),
        is_bridge: false,
        missing_ms: None,
        first_seen_ms: 0,
        last_seen_ms: 0,
        parser_version: 0,
        last_generation: 0,
    }
}
fn matched(provider: Provider, project: &str, version: &str, dep: Option<&str>) -> ProviderMatch {
    ProviderMatch {
        provider,
        project_id: project.into(),
        version_id: Some(version.into()),
        file_id: (provider == Provider::CurseForge).then(|| version.into()),
        exact_file: Some(ExactFileMetadata {
            sha1: Some("a".repeat(40)),
            size: Some(100),
            dependencies: Some(
                dep.map(|id| {
                    vec![PlatformDependency {
                        project_id: Some(id.into()),
                        version_id: None,
                        kind: DependencyKind::Required,
                    }]
                })
                .unwrap_or_default(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    }
}
fn attach(mods: &mut [Value], records: &[CachedFile], report: Option<&Value>) {
    super::attach(mods, records, report, RelationSettings::default());
}
fn views(rows: &[CachedFile]) -> Vec<Value> {
    views_with(rows, RelationSettings::default())
}
fn views_with(rows: &[CachedFile], settings: RelationSettings) -> Vec<Value> {
    let mut mods:Vec<_>=rows.iter().map(|r|json!({"file":r.file,"diagnosis":{"dependencies":[],"metadata_assessment":{"dependency_source":"jar_fallback"}}})).collect();
    super::attach(
        &mut mods,
        rows,
        Some(&json!({"disable_graph":[]})),
        settings,
    );
    mods
}
#[test]
fn atm10_chipped_athena_direct_platform_facts_survive_jar_fallback_both_directions() {
    let mut chipped = row("chipped-neoforge-1.21.1-4.0.2");
    let mut athena = row("athena-neoforge-1.21.1-4.0.6");
    chipped.metadata.depends.push(modmeta::ModDependencyRef {
        mod_id: "resourcefullib".into(),
        version_range: Some("[3.0.0,)".into()),
    });
    chipped.enrichment.file_metadata = vec![
        matched(Provider::Modrinth, "BAscRYKm", "eqVowbGc", Some("b1ZV3DIJ")),
        matched(Provider::CurseForge, "456956", "5813117", Some("841890")),
    ];
    athena.enrichment.file_metadata = vec![
        matched(Provider::Modrinth, "b1ZV3DIJ", "dJgL278E", None),
        matched(Provider::CurseForge, "841890", "8061947", None),
    ];
    let mods = views(&[chipped.clone(), athena.clone()]);
    let outgoing = mods[0]["dependency_relations"]["outgoing"]
        .as_array()
        .unwrap();
    let incoming = mods[1]["dependency_relations"]["incoming"]
        .as_array()
        .unwrap();
    assert_eq!(
        incoming.len(),
        1,
        "one target row, not one row per platform"
    );
    let edge = outgoing
        .iter()
        .find(|e| e["target_file"] == athena.file)
        .unwrap();
    assert_eq!(edge["source_file"], chipped.file);
    assert_eq!(edge["kind"], "required");
    assert!(incoming.contains(edge));
    assert_eq!(edge["evidence"].as_array().unwrap().len(), 1);
    assert_eq!(edge["evidence"][0]["source"], "modrinth");
    assert_eq!(
        outgoing.len(),
        1,
        "a cached local declaration is not platform evidence"
    );
}
#[test]
fn unverified_hash_and_provider_namespaces_never_make_reverse_edges() {
    let mut a = row("a");
    let mut b = row("b");
    a.enrichment.file_metadata = vec![matched(Provider::Modrinth, "root", "root-v", Some("123"))];
    b.enrichment.file_metadata = vec![matched(Provider::CurseForge, "123", "target-v", None)];
    assert_eq!(
        views(&[a.clone(), b.clone()])[1]["dependency_relations"]["incoming_total"],
        0
    );
    b.enrichment.file_metadata[0] = matched(Provider::Modrinth, "123", "target-v", None);
    b.enrichment.file_metadata[0]
        .exact_file
        .as_mut()
        .unwrap()
        .sha1 = Some("b".repeat(40));
    assert_eq!(
        views(&[a.clone(), b.clone()])[1]["dependency_relations"]["incoming_total"],
        0
    );
    a.enrichment.file_metadata[0]
        .exact_file
        .as_mut()
        .unwrap()
        .sha1 = Some("c".repeat(40));
    assert_eq!(
        views(&[a, b])[0]["dependency_relations"]["outgoing_total"],
        0
    );
}
#[test]
fn exact_platform_version_mismatch_is_not_satisfied() {
    let mut a = row("a");
    let mut b = row("b");
    b.enabled = false;
    let mut m = matched(Provider::Modrinth, "root", "r1", Some("lib"));
    m.exact_file
        .as_mut()
        .unwrap()
        .dependencies
        .as_mut()
        .unwrap()[0]
        .version_id = Some("v1".into());
    a.enrichment.file_metadata = vec![m];
    b.enrichment.file_metadata = vec![matched(Provider::Modrinth, "lib", "v2", None)];
    let mods = views(&[a.clone(), b.clone()]);
    assert_eq!(
        mods[0]["dependency_relations"]["outgoing"][0]["status"],
        "release_id_mismatch"
    );
    b.enrichment.file_metadata[0].version_id = Some("v1".into());
    assert_eq!(
        views(&[a, b])[0]["dependency_relations"]["outgoing"][0]["status"],
        "disabled"
    );
}
#[test]
fn no_report_is_unknown_and_display_caps_are_explicit() {
    let rows = vec![row("a")];
    let mut mods = vec![json!({"file":"a.jar"})];
    attach(&mut mods, &rows, None);
    assert_eq!(mods[0]["dependency_relations"]["available"], false);
    let mut lib = row("library");
    lib.enrichment
        .file_metadata
        .push(matched(Provider::Modrinth, "lib", "v", None));
    let mut rows = vec![lib];
    for n in 0..5 {
        let mut r = row(&format!("r{n}"));
        r.enrichment
            .file_metadata
            .push(matched(Provider::Modrinth, &r.file, "v1", Some("lib")));
        rows.push(r);
    }
    let mods = views_with(
        &rows,
        RelationSettings {
            per_direction: 3,
            ..Default::default()
        },
    );
    let rel = &mods[0]["dependency_relations"];
    assert_eq!(rel["incoming_total"], 5);
    assert_eq!(rel["incoming"].as_array().unwrap().len(), 3);
    assert_eq!(rel["partial"], true);
    let mut graph = Edges::default();
    graph.settings.max_edges = 3;
    for n in 0..4 {
        graph.add(relation(
            "a",
            true,
            None,
            &format!("d{n}"),
            "modrinth",
            "required",
            Pin::Unknown,
        ));
    }
    assert!(graph.partial);
    assert_eq!(graph.rows.len(), 3);
}
#[test]
fn stale_diagnostic_and_disable_graph_cannot_supply_relations_even_for_client_roots() {
    let mut a = row("a");
    let b = row("b");
    a.metadata.environment = Some(modmeta::ModEnvironment::Client);
    a.metadata.depends.push(modmeta::ModDependencyRef {
        mod_id: "b".into(),
        version_range: None,
    });
    let mut mods = vec![
        json!({"file":a.file,"diagnosis":{"dependencies":[{"mod_id":"b","provider_file":"b.jar","status":"client_unverified"}]}}),
        json!({"file":b.file}),
    ];
    let report = json!({"disable_graph":[{"file":"a.jar","dependencies":[{"dependency":"b","providers":["b.jar"]}]}],
        "local_facts":[{"file":"a.jar","complete":true,"dependencies":[{"mod_id":"b"}],"metadata":{"display_dependencies":[{"mod_id":"b","kind":"required","side":"client"}]}}]});
    attach(&mut mods, &[a, b], Some(&report));
    for m in mods {
        let rel = &m["dependency_relations"];
        assert_eq!(rel["outgoing_total"], 0);
        assert_eq!(rel["incoming_total"], 0);
        assert!(rel.get("verification_scope").is_none());
        assert_eq!(
            rel["outgoing_partial"], true,
            "no platform declaration is unknown, not known-empty"
        );
    }
}
#[test]
fn version_only_relations_are_indexed_and_nonoverlapping_conflicts_are_not_failures() {
    let mut a = row("a");
    let mut b = row("b");
    let mut m = matched(Provider::Modrinth, "root", "r", None);
    m.exact_file.as_mut().unwrap().dependencies = Some(vec![PlatformDependency {
        project_id: None,
        version_id: Some("v1".into()),
        kind: DependencyKind::Optional,
    }]);
    a.enrichment.file_metadata = vec![m];
    b.enrichment.file_metadata = vec![matched(Provider::Modrinth, "lib", "v1", None)];
    let mods = views(&[a, b]);
    assert_eq!(
        mods[0]["dependency_relations"]["outgoing"][0]["target_file"],
        "b.jar"
    );
    assert_eq!(
        mods[1]["dependency_relations"]["incoming"][0]["kind"],
        "optional"
    );
    let target = Target {
        file: "b.jar".into(),
        version: Some("2".into()),
        enabled: true,
    };
    let edge = relation(
        "a.jar",
        true,
        Some(&target),
        "b",
        "modrinth",
        "incompatible",
        Pin::DifferentFile,
    );
    assert_eq!(edge["status"], "no_problem");
    let mut graph = Edges::default();
    graph.settings.max_work = 7;
    for _ in 0..7 {
        assert!(graph.step());
    }
    assert!(!graph.step());
    assert!(graph.partial);
}
#[test]
fn known_empty_and_absent_platform_declarations_are_distinct() {
    let mut root = row("root");
    root.enrichment
        .file_metadata
        .push(matched(Provider::Modrinth, "Root", "V", None));
    assert_eq!(
        views(&[root.clone()])[0]["dependency_relations"]["partial"],
        false
    );
    root.enrichment.file_metadata[0]
        .exact_file
        .as_mut()
        .unwrap()
        .dependencies = None;
    assert_eq!(
        views(&[root])[0]["dependency_relations"]["outgoing_partial"],
        true
    );
}

fn named_graph_consumer() -> CachedFile {
    use crate::platform_dependencies::{Graph, Key, Node};
    let mut consumer = row("consumer");
    let mut source = matched(Provider::Modrinth, "100", "200", Some("300"));
    source.title = Some("Consumer title".into());
    source
        .exact_file
        .as_mut()
        .unwrap()
        .dependencies
        .as_mut()
        .unwrap()[0]
        .kind = DependencyKind::Optional;
    source.dependency_graph = Some(Graph {
        nodes: vec![
            Node::from_match(&source).unwrap(),
            Node {
                key: Key {
                    provider: "modrinth".into(),
                    kind: "project".into(),
                    id: "300".into(),
                },
                project_id: Some("300".into()),
                version_id: None,
                file_id: None,
                title: Some("Optional Library".into()),
                dependencies: None,
                status: "project_only".into(),
                error: None,
            },
        ],
        complete: false,
        ..Default::default()
    });
    consumer.enrichment.file_metadata = vec![source];
    consumer
}

#[test]
fn canonical_cached_names_do_not_turn_named_projects_into_installed_targets() {
    let consumer = named_graph_consumer();
    let mut unrelated = row("same_display_name");
    let mut other = matched(Provider::Modrinth, "301", "401", None);
    other.title = Some("Optional Library".into());
    unrelated.enrichment.file_metadata = vec![other];
    let result = views(&[consumer, unrelated]);
    let edge = &result[0]["dependency_relations"]["outgoing"][0];
    assert_eq!(edge["dependency_name"], "Optional Library");
    assert_eq!(
        edge["dependency_url"],
        "https://modrinth.com/mod/300"
    );
    assert!(edge["target_file"].is_null());
    assert_eq!(edge["kind"], "optional");
    assert_eq!(edge["status"], "no_problem");
    assert_eq!(edge["status_label"], "暂未找到对应模组，此项为可选依赖");
    assert_eq!(edge["evidence"][0]["dependency_name"], "Optional Library");
    assert_eq!(
        result[1]["dependency_relations"]["incoming_total"], 0,
        "same display name is not identity evidence"
    );
}

#[test]
fn failed_foreign_misbound_and_conflicting_graph_names_remain_unknown() {
    for case in [
        "missing_root",
        "wrong_root",
        "wrong_project",
        "wrong_provider",
        "failed",
        "unknown_status",
        "conflict",
    ] {
        let mut consumer = named_graph_consumer();
        let graph = consumer.enrichment.file_metadata[0]
            .dependency_graph
            .as_mut()
            .unwrap();
        match case {
            "missing_root" => {
                graph.nodes.remove(0);
            }
            "wrong_root" => {
                graph.nodes[0].key.id = "201".into();
                graph.nodes[0].file_id = Some("201".into());
                graph.nodes[0].version_id = Some("201".into());
            }
            "wrong_project" => graph.nodes[1].project_id = Some("301".into()),
            "wrong_provider" => graph.nodes[1].key.provider = "curseforge".into(),
            "failed" => graph.nodes[1].error = Some("failed lookup".into()),
            "unknown_status" => graph.nodes[1].status = "unavailable".into(),
            _ => {
                let mut conflicting = graph.nodes[1].clone();
                conflicting.title = Some("Another title".into());
                graph.nodes.push(conflicting);
            }
        }
        let result = views(&[consumer]);
        let edge = &result[0]["dependency_relations"]["outgoing"][0];
        assert!(edge["dependency_name"].is_null(), "{case}: {edge}");
        assert!(edge["target_file"].is_null());
        assert_eq!(edge["status"], "no_problem");
    }
}

#[test]
fn verified_file_titles_survive_grouping_without_swapping_reverse_direction() {
    let mut consumer = row("consumer");
    let mut library = row("library");
    consumer.enrichment.file_metadata = vec![
        matched(Provider::CurseForge, "100", "200", Some("300")),
        matched(Provider::Modrinth, "Root", "RootV", Some("Lib")),
    ];
    library.enrichment.file_metadata = vec![
        matched(Provider::CurseForge, "300", "400", None),
        matched(Provider::Modrinth, "Lib", "LibV", None),
    ];
    for m in &mut consumer.enrichment.file_metadata {
        m.title = Some("Consumer title".into());
    }
    for m in &mut library.enrichment.file_metadata {
        m.title = Some("Library title".into());
    }
    let result = views(&[consumer.clone(), library.clone()]);
    let outgoing = &result[0]["dependency_relations"]["outgoing"][0];
    let incoming = &result[1]["dependency_relations"]["incoming"][0];
    assert_eq!(outgoing, incoming, "both views keep the same directed edge");
    assert_eq!(incoming["source_file"], "consumer.jar");
    assert_eq!(incoming["target_file"], "library.jar");
    assert_eq!(
        incoming["dependency_name"], "Library title",
        "this is the target name, never a reverse source heading"
    );
    assert_eq!(incoming["dependency_url"], "https://modrinth.com/mod/Lib");
    assert_eq!(incoming["evidence"].as_array().unwrap().len(), 1);
    assert_eq!(incoming["evidence"][0]["dependency_name"], "Library title");
    library.enrichment.file_metadata[0]
        .exact_file
        .as_mut()
        .unwrap()
        .sha1 = Some("b".repeat(40));
    library.enrichment.file_metadata[1].provider = Provider::CurseForge;
    let result = views(&[consumer, library]);
    assert!(result[0]["dependency_relations"]["outgoing"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["dependency_name"].is_null() && e["target_file"].is_null()));
}

#[test]
fn version_only_display_requires_unique_canonical_parent_without_installing_it() {
    let mut consumer = named_graph_consumer();
    let source = &mut consumer.enrichment.file_metadata[0];
    source.exact_file.as_mut().unwrap().dependencies = Some(vec![PlatformDependency {
        project_id: None,
        version_id: Some("400".into()),
        kind: DependencyKind::Required,
    }]);
    let node = &mut source.dependency_graph.as_mut().unwrap().nodes[1];
    node.key.kind = "version".into();
    node.key.id = "400".into();
    node.version_id = Some("400".into());
    node.status = "resolved".into();
    let result = views(&[consumer.clone()]);
    let edge = &result[0]["dependency_relations"]["outgoing"][0];
    assert_eq!(edge["dependency_name"], "Optional Library");
    assert!(edge["target_file"].is_null());
    assert_eq!(edge["status"], "unknown");
    let graph = consumer.enrichment.file_metadata[0]
        .dependency_graph
        .as_mut()
        .unwrap();
    let mut conflicting = graph.nodes[1].clone();
    conflicting.project_id = Some("301".into());
    graph.nodes.push(conflicting);
    let result = views(&[consumer]);
    let edge = &result[0]["dependency_relations"]["outgoing"][0];
    assert!(edge["dependency_name"].is_null() && edge["dependency_url"].is_null());
    assert!(edge["target_file"].is_null());
    assert_eq!(edge["status"], "unknown");
}

#[test]
fn modrinth_optional_ids_without_cached_titles_stay_unknown_names_not_missing_requirements() {
    let mut consumer = row("angelring");
    let mut source = matched(Provider::Modrinth, "333396", "6891800", None);
    source.exact_file.as_mut().unwrap().dependencies = Some(
        ["1315611", "938917"]
            .into_iter()
            .map(|id| PlatformDependency {
                project_id: Some(id.into()),
                version_id: None,
                kind: DependencyKind::Optional,
            })
            .collect(),
    );
    consumer.enrichment.file_metadata = vec![source];
    let result = views(&[consumer]);
    let outgoing = result[0]["dependency_relations"]["outgoing"]
        .as_array()
        .unwrap();
    assert_eq!(outgoing.len(), 2);
    for edge in outgoing {
        assert!(edge["dependency_name"].is_null() && edge["target_file"].is_null());
        assert_eq!(edge["status"], "no_problem");
        assert_eq!(edge["kind"], "optional");
        assert_eq!(edge["status_label"], "暂未找到对应模组，此项为可选依赖");
        assert!(edge["dependency_url"]
            .as_str()
            .unwrap()
            .starts_with("https://modrinth.com/mod/"));
    }
    for (kind, label) in [
        ("incompatible", "暂未匹配到声明的冲突对象"),
        ("embedded", "未匹配到独立文件，是否随包提供尚未确认"),
        ("include", "未匹配到独立文件，是否随包提供尚未确认"),
        ("tool", "暂未匹配到对应工具文件"),
    ] {
        let edge = relation("a.jar", true, None, "anything", "modrinth", kind, Pin::Unknown);
        assert_eq!(edge["status"], "no_problem");
        assert_eq!(edge["status_label"], label);
    }
    for kind in ["required", "unknown"] {
        assert_eq!(
            relation("a", true, None, "x", "modrinth", kind, Pin::Unknown)["status"],
            "unknown"
        );
    }
}

#[test]
fn display_name_and_url_budgets_do_not_admit_unsafe_or_unbounded_metadata() {
    let mut labels = names::Names::default();
    let mut graph = Edges::default();
    graph.settings.max_label_keys = 2;
    for n in 1..=3 {
        let mut m = matched(
            Provider::CurseForge,
            &n.to_string(),
            &(n + 3000).to_string(),
            None,
        );
        m.title = Some(format!("Title {n}"));
        labels.verified_match(&m, &mut graph);
    }
    assert!(
        graph.partial,
        "bounded display index must mark partial scope"
    );
    let dep = |id: &str| PlatformDependency {
        project_id: Some(id.into()),
        version_id: None,
        kind: DependencyKind::Optional,
    };
    assert_eq!(
        labels.annotate(json!({}), "curseforge", &dep("2"))["dependency_name"],
        "Title 2"
    );
    assert!(labels.annotate(json!({}), "curseforge", &dep("3"))["dependency_name"].is_null());
    for id in [
        "../evil",
        "1?query=secret",
        "https://evil.invalid",
        "001",
        "0",
    ] {
        let edge = labels.annotate(json!({}), "curseforge", &dep(id));
        assert!(edge["dependency_name"].is_null() && edge["dependency_url"].is_null());
    }
    for title in ["x".repeat(513), "unsafe\nlabel".into(), "   ".into()] {
        let mut m = matched(Provider::CurseForge, "3000", "7000", None);
        m.title = Some(title);
        let mut labels = names::Names::default();
        labels.verified_match(&m, &mut Edges::default());
        assert!(
            labels.annotate(json!({}), "curseforge", &dep("3000"))["dependency_name"].is_null()
        );
    }
    let mut consumer = named_graph_consumer();
    let node = consumer.enrichment.file_metadata[0]
        .dependency_graph
        .as_ref()
        .unwrap()
        .nodes[1]
        .clone();
    consumer.enrichment.file_metadata[0]
        .dependency_graph
        .as_mut()
        .unwrap()
        .nodes
        .push(node);
    let rows = [consumer];
    let result = views_with(
        &rows,
        RelationSettings {
            max_graph_nodes: 2,
            ..Default::default()
        },
    );
    assert_eq!(result[0]["dependency_relations"]["partial"], true);
    assert!(result[0]["dependency_relations"]["outgoing"][0]["dependency_name"].is_null());
    let accepted = views_with(
        &rows,
        RelationSettings {
            max_graph_nodes: 3,
            ..Default::default()
        },
    );
    assert_eq!(
        accepted[0]["dependency_relations"]["outgoing"][0]["dependency_name"],
        "Optional Library"
    );
    assert!(serde_json::to_vec(&result).unwrap().len() < RelationSettings::default().max_bytes);
}

#[test]
fn sync_project_labels_remain_display_only_for_optional_unmatched_dependencies() {
    use crate::mod_enrichment::ProjectName;
    let mut root = row("angelring");
    let mut m = matched(Provider::Modrinth, "333396", "6891800", Some("1315611"));
    m.exact_file
        .as_mut()
        .unwrap()
        .dependencies
        .as_mut()
        .unwrap()[0]
        .kind = DependencyKind::Optional;
    m.dependency_names = vec![ProjectName {
        provider: Provider::Modrinth,
        project_id: "1315611".into(),
        name: Some("display_only_id".into()),
        checked_ms: 1,
        retry_after_ms: 2,
    }];
    root.enrichment.file_metadata = vec![m];
    // A coincidentally equal local loader ID/name is not platform identity.
    let unrelated = row("display_only_id");
    let result = views(&[root.clone(), unrelated.clone()]);
    let edge = &result[0]["dependency_relations"]["outgoing"][0];
    assert_eq!(edge["dependency_name"], "display_only_id");
    assert_eq!(
        edge["dependency_url"],
        "https://modrinth.com/mod/1315611"
    );
    assert_eq!(edge["status"], "no_problem");
    assert!(edge["target_file"].is_null());
    assert_eq!(result[1]["dependency_relations"]["incoming_total"], 0);
    let mut no_names = root.clone();
    no_names.enrichment.file_metadata[0]
        .dependency_names
        .clear();
    let old = views(&[no_names, unrelated]);
    for field in [
        "status",
        "status_label",
        "kind",
        "dependency_id",
        "target_file",
        "source_file",
    ] {
        assert_eq!(
            edge[field],
            old[0]["dependency_relations"]["outgoing"][0][field]
        );
    }
    assert!(root.enrichment.file_metadata[0].dependency_graph.is_none());
    for variant in 0..5 {
        let mut changed = root.clone();
        let m = &mut changed.enrichment.file_metadata[0];
        match variant {
            0 => m.dependency_names[0].provider = Provider::CurseForge,
            1 => m.dependency_names[0].project_id = "938917".into(),
            2 => m.file_id = Some("misbound".into()),
            3 => {
                let dep = &mut m
                    .exact_file
                    .as_mut()
                    .unwrap()
                    .dependencies
                    .as_mut()
                    .unwrap()[0];
                dep.project_id = None;
                dep.version_id = Some("1315611".into());
            }
            _ => m.dependency_names.push(ProjectName {
                name: Some("conflicting".into()),
                ..m.dependency_names[0].clone()
            }),
        }
        let result = views(&[changed]);
        assert!(
            result[0]["dependency_relations"]["outgoing"][0]["dependency_name"].is_null(),
            "variant {variant}"
        );
    }
    let mut changed = root;
    changed.enrichment.file_metadata[0]
        .exact_file
        .as_mut()
        .unwrap()
        .sha1 = Some("b".repeat(40));
    assert_eq!(
        views(&[changed])[0]["dependency_relations"]["outgoing_total"],
        0
    );
}

#[test]
fn jei_without_mezz_jars_groups_only_declared_evidence_by_publisher_identity() {
    let mut jei = row("jei-26.3-neoforge-31.18.0.126");
    // The server scanner omits CLIENT-only mezz_config_gui; do not fabricate a local vote.
    jei.metadata.depends.push(modmeta::ModDependencyRef {
        mod_id: "mezz_config".into(),
        version_range: Some("[0.6.10,1.0.0)".into()),
    });
    for (provider, project, version, config, gui) in [
        (Provider::Modrinth, "Root", "RootV", "7tEfOcA7", "BOHUKqOz"),
        (Provider::CurseForge, "100", "200", "1689768", "1700987"),
    ] {
        let mut m = matched(provider, project, version, Some(config));
        m.exact_file
            .as_mut()
            .unwrap()
            .dependencies
            .as_mut()
            .unwrap()
            .push(PlatformDependency {
                project_id: Some(gui.into()),
                version_id: None,
                kind: DependencyKind::Optional,
            });
        jei.enrichment.file_metadata.push(m);
    }
    let mods = views(&[jei.clone()]);
    let view = &mods[0]["dependency_relations"];
    assert_eq!(view["outgoing_total"], 2);
    assert_eq!(view["incoming_total"], 0);
    for (kind, title, expected_ids) in [
        (
            "required",
            "MezzConfig",
            vec!["modrinth:7tEfOcA7"],
        ),
        (
            "optional",
            "MezzConfig GUI",
            vec!["modrinth:BOHUKqOz"],
        ),
    ] {
        let edge = view["outgoing"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["kind"] == kind)
            .unwrap();
        assert!(edge["target_file"].is_null());
        assert!(edge["dependency_url"].as_str().unwrap().starts_with("https://modrinth.com/mod/"));
        assert_eq!(edge["dependency_name"], title);
        let evidence = edge["evidence"].as_array().unwrap();
        assert_eq!(
            evidence
                .iter()
                .map(|e| e["dependency_id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected_ids
        );
        assert!(evidence.iter().all(|e| e.get("declared_sides").is_none()));
    }
}

#[test]
fn unresolved_grouping_never_uses_equal_titles_or_crosses_provider_namespaces() {
    let mut edges = Vec::new();
    for (provider, id, project) in [
        ("modrinth", "modrinth:1689768", "1689768"),
        ("curseforge", "curseforge:1689768@7", "1689768"),
        ("curseforge", "curseforge:1689768", "1689768"),
        ("modrinth", "modrinth:version@7tEfOcA7", ""),
        ("file", "MezzConfig", ""),
    ] {
        let mut e = relation("jei.jar", true, None, id, provider, "required", Pin::Unknown);
        if !project.is_empty() {
            e["_project_id"] = json!(project);
        }
        e["dependency_name"] = json!("MezzConfig");
        edges.push(e);
    }
    let groups = grouping::group(&edges, &mut false, RelationSettings::default().max_bytes);
    assert_eq!(groups.len(), 4);
    assert_eq!(
        groups
            .iter()
            .map(|g| g["evidence"].as_array().unwrap().len())
            .collect::<Vec<_>>(),
        [1, 2, 1, 1]
    );
}

#[test]
fn byte_limit_is_inclusive_and_rechecked_after_adding_group_evidence() {
    let edge = relation("a", true, None, "b", "modrinth", "required", Pin::Unknown);
    let raw_bytes = edge.to_string().len() * 2;
    let mut graph = Edges::default();
    graph.settings.max_bytes = raw_bytes - 1;
    graph.add(edge.clone());
    assert!(graph.partial && graph.rows.is_empty());
    graph.partial = false;
    graph.settings.max_bytes = raw_bytes;
    graph.add(edge);
    assert!(!graph.partial && graph.rows.len() == 1);
    assert!(grouping::group(&graph.rows, &mut graph.partial, raw_bytes).is_empty());
    assert!(graph.partial);
}

#[test]
fn curseforge_only_is_unassessed_not_a_known_empty_or_reverse_relation() {
    let mut root = row("root");
    let mut library = row("library");
    root.enrichment.file_metadata = vec![matched(Provider::CurseForge, "100", "200", Some("300"))];
    library.enrichment.file_metadata = vec![matched(Provider::CurseForge, "300", "400", None)];
    let mods = views(&[root, library]);
    for m in mods {
        let view = &m["dependency_relations"];
        assert_eq!(view["outgoing_total"], 0);
        assert_eq!(view["incoming_total"], 0);
        assert_eq!(view["outgoing_partial"], true);
        assert_eq!(view["incoming_partial"], true);
    }
}

#[test]
fn unmatched_incompatible_is_neutral_even_when_other_files_are_unassessed() {
    let mut root = row("root");
    let mut m = matched(Provider::Modrinth, "Root", "RootV", Some("Lib"));
    m.exact_file.as_mut().unwrap().dependencies.as_mut().unwrap()[0].kind = DependencyKind::Incompatible;
    root.enrichment.file_metadata.push(m);
    let mods = views(&[root, row("unassessed")]);
    let rel = &mods[0]["dependency_relations"];
    assert_eq!(rel["partial"], true);
    assert_eq!(rel["outgoing"][0]["status"], "no_problem");
    assert!(rel["outgoing"][0]["target_file"].is_null());
    assert_eq!(rel["outgoing"][0]["evidence"][0]["status"], "no_problem");
}

#[test]
fn incompatible_pin_with_disabled_match_and_enabled_alternate_does_not_conflict() {
    let mut root = row("root");
    let mut m = matched(Provider::Modrinth, "Root", "RootV", Some("Lib"));
    let dep = &mut m.exact_file.as_mut().unwrap().dependencies.as_mut().unwrap()[0];
    dep.kind = DependencyKind::Incompatible;
    dep.version_id = Some("Pin".into());
    root.enrichment.file_metadata.push(m);
    let mut target = row("target");
    target.enabled = false;
    target.enrichment.file_metadata.push(matched(Provider::Modrinth, "Lib", "Pin", None));
    let mut alternate = row("alternate");
    alternate.enrichment.file_metadata.push(matched(Provider::Modrinth, "Lib", "Other", None));
    let check = |target: &CachedFile, expected| {
        let mods = views(&[root.clone(), target.clone(), alternate.clone()]);
        let out = mods[0]["dependency_relations"]["outgoing"].as_array().unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out.iter().filter(|e| e["status"] == "conflict").count(), expected);
        assert_eq!(mods[2]["dependency_relations"]["incoming"][0]["status"], "no_problem");
    };
    check(&target, 0);
    target.enabled = true;
    check(&target, 1);
}

#[test]
fn disabled_source_conflict_declaration_is_neutral_in_both_directions() {
    let mut source = row("source");
    source.enabled = false;
    source.file = "source.jar.disabled".into();
    let mut release = matched(Provider::Modrinth, "Root", "RootV", Some("Lib"));
    release.exact_file.as_mut().unwrap().dependencies.as_mut().unwrap()[0].kind = DependencyKind::Incompatible;
    source.enrichment.file_metadata.push(release);
    let mut target = row("target");
    target.enrichment.file_metadata.push(matched(Provider::Modrinth, "Lib", "LibV", None));
    let mods = views(&[source, target]);
    let outgoing = &mods[0]["dependency_relations"]["outgoing"][0];
    assert_eq!(outgoing, &mods[1]["dependency_relations"]["incoming"][0]);
    for declaration in [outgoing, &outgoing["evidence"][0]] {
        assert_eq!(declaration["status"], "no_problem");
        assert_eq!(declaration["status_label"], "声明冲突的模组已停用");
    }
}

#[test]
fn every_platform_kind_is_projected_for_client_roots_without_local_scope_inference() {
    for (kind, wire_kind, status) in [
        (DependencyKind::Required, "required", "project_match"),
        (DependencyKind::Optional, "optional", "project_match"),
        (DependencyKind::Incompatible, "incompatible", "conflict"),
        (DependencyKind::Embedded, "embedded", "project_match"),
        (DependencyKind::Tool, "tool", "project_match"),
        (DependencyKind::Include, "include", "project_match"),
        (DependencyKind::Unknown, "unknown", "unknown"),
    ] {
        let mut root = row("client");
        root.metadata.environment = Some(modmeta::ModEnvironment::Client);
        let mut source = matched(Provider::Modrinth, "Root", "RootV", Some("Lib"));
        source
            .exact_file
            .as_mut()
            .unwrap()
            .dependencies
            .as_mut()
            .unwrap()[0]
            .kind = kind;
        root.enrichment.file_metadata = vec![source];
        let mut library = row("library");
        library.enrichment.file_metadata = vec![matched(Provider::Modrinth, "Lib", "LibV", None)];
        let mods = views(&[root, library]);
        let rel = &mods[0]["dependency_relations"];
        let edge = &rel["outgoing"][0];
        assert_eq!(edge["source"], "modrinth");
        assert_eq!(edge["kind"], wire_kind);
        assert_eq!(edge["status"], status);
        assert!(
            edge["version_range"].is_null(),
            "local version ranges are not platform declarations"
        );
        assert_eq!(*edge, mods[1]["dependency_relations"]["incoming"][0]);
        assert_eq!(rel["outgoing_partial"], wire_kind == "unknown");
        for removed in [
            "verification_scope",
            "declared_sides",
            "scope_notes",
            "client_only",
        ] {
            assert!(rel.get(removed).is_none());
            assert!(edge.get(removed).is_none());
            assert!(edge["evidence"][0].get(removed).is_none());
        }
    }
}

#[test]
fn absent_or_misbound_exact_source_facts_cannot_supply_relations() {
    for case in [
        "no_facts",
        "no_project",
        "no_version",
        "no_size",
        "wrong_size",
        "wrong_sha1",
        "conflicting_sha512",
        "no_local_hash",
    ] {
        let mut root = row("root");
        let mut source = matched(Provider::Modrinth, "Root", "RootV", Some("Lib"));
        source.title = Some("Unverified title".into());
        match case {
            "no_facts" => source.exact_file = None,
            "no_project" => source.project_id.clear(),
            "no_version" => source.version_id = None,
            "no_size" => source.exact_file.as_mut().unwrap().size = None,
            "wrong_size" => source.exact_file.as_mut().unwrap().size = Some(101),
            "wrong_sha1" => source.exact_file.as_mut().unwrap().sha1 = Some("b".repeat(40)),
            "conflicting_sha512" => {
                root.hashes.sha512 = "b".repeat(128);
                source.exact_file.as_mut().unwrap().sha512 = Some("c".repeat(128));
            }
            _ => root.hashes.sha1.clear(),
        }
        root.enrichment.file_metadata = vec![source];
        let mut library = row("library");
        library.enrichment.file_metadata = vec![matched(Provider::Modrinth, "Lib", "LibV", None)];
        let mods = views(&[root, library]);
        assert_eq!(
            mods[0]["dependency_relations"]["outgoing_total"], 0,
            "{case}"
        );
        assert_eq!(
            mods[1]["dependency_relations"]["incoming_total"], 0,
            "{case}"
        );
        assert_eq!(
            mods[0]["dependency_relations"]["outgoing_partial"], true,
            "{case}"
        );
        assert_eq!(
            mods[1]["dependency_relations"]["incoming_partial"], true,
            "{case}"
        );
    }
}

#[test]
fn cached_remote_graph_and_local_aliases_never_add_direct_platform_relations() {
    let mut root = named_graph_consumer();
    root.enrichment.file_metadata[0]
        .exact_file
        .as_mut()
        .unwrap()
        .dependencies = Some(vec![]);
    root.metadata.depends.push(modmeta::ModDependencyRef {
        mod_id: "library".into(),
        version_range: Some(">=2".into()),
    });
    let mut library = row("library");
    library.enrichment.file_metadata = vec![matched(Provider::Modrinth, "300", "400", None)];
    root.provided.push(modmeta::ProvidedId {
        id: "300".into(),
        provider_mod_id: "consumer".into(),
        provider_version: None,
        depth: 1,
    });
    let mods = views(&[root, library]);
    for m in mods {
        let rel = &m["dependency_relations"];
        assert_eq!(rel["outgoing_total"], 0);
        assert_eq!(rel["incoming_total"], 0);
        assert_eq!(
            rel["partial"], false,
            "verified direct empty is known-empty regardless of cached local/remote trees"
        );
    }
}

#[test]
fn projection_is_read_only_and_never_matches_files_outside_visible_inventory() {
    let mut root = row("root");
    root.enrichment.file_metadata = vec![matched(Provider::Modrinth, "Root", "RootV", Some("Lib"))];
    let mut library = row("library");
    library.enrichment.file_metadata = vec![matched(Provider::Modrinth, "Lib", "LibV", None)];
    let records = [root, library];
    let before = serde_json::to_value(&records).unwrap();
    let mut mods = vec![
        json!({"file":"root.jar", "diagnosis":{"dependencies":[{"provider_file":"library.jar"}]}}),
    ];
    let diagnosis = mods[0]["diagnosis"].clone();
    let report = json!({"disable_graph":[], "local_facts":[{"file":"root.jar", "parse_error":null, "archive_kind":"mod"}]});
    let report_before = report.clone();
    attach(&mut mods, &records, Some(&report));
    let edge = &mods[0]["dependency_relations"]["outgoing"][0];
    assert!(edge["target_file"].is_null());
    assert_eq!(edge["status"], "unknown");
    assert_eq!(mods[0]["diagnosis"], diagnosis);
    assert_eq!(report, report_before);
    assert_eq!(serde_json::to_value(&records).unwrap(), before);
    assert_eq!(
        views(&records)[1]["dependency_relations"]["incoming_total"],
        1
    );
}

#[test]
fn no_current_report_hides_cached_platform_relations_and_unknown_is_not_empty() {
    let mut root = row("root");
    root.enrichment.file_metadata = vec![matched(Provider::Modrinth, "Root", "RootV", Some("Lib"))];
    let mut mods =
        vec![json!({"file":"root.jar", "diagnosis":{"dependencies":[{"mod_id":"Lib"}]}})];
    attach(&mut mods, &[root], None);
    let rel = &mods[0]["dependency_relations"];
    assert_eq!(rel["available"], false);
    assert_eq!(rel["outgoing_total"], 0);
    assert_eq!(rel["incoming_total"], 0);
    assert!(rel["outgoing"].as_array().unwrap().is_empty());
}

#[test]
fn hash_witnesses_distinguish_duplicate_bytes_from_a_different_release_file() {
    let mut consumer = row("consumer");
    let mut declaration = matched(Provider::Modrinth, "Root", "RootV", Some("Lib"));
    declaration
        .exact_file
        .as_mut()
        .unwrap()
        .dependencies
        .as_mut()
        .unwrap()[0]
        .version_id = Some("Pinned".into());
    consumer.enrichment.file_metadata = vec![declaration];
    let mut other = row("other");
    other.enrichment.file_metadata = vec![matched(Provider::Modrinth, "Lib", "Other", None)];
    let mut pinned = row("pinned");
    pinned.enrichment.file_metadata = vec![matched(Provider::Modrinth, "Lib", "Pinned", None)];
    let status = |other: &CachedFile, pinned: &CachedFile| {
        let mods = views(&[consumer.clone(), other.clone(), pinned.clone()]);
        let edge = &mods[1]["dependency_relations"]["incoming"][0];
        assert_eq!(edge["evidence"][0]["target_release_id"], "Other");
        edge["status"].as_str().unwrap().to_owned()
    };
    assert_eq!(status(&other, &pinned), "exact_match");
    other.hashes.sha512 = "a".repeat(128);
    pinned.hashes.sha512 = "b".repeat(128);
    for count in [None, Some(2)] {
        pinned.enrichment.file_metadata[0]
            .exact_file
            .as_mut()
            .unwrap()
            .release_file_count = count;
        assert_eq!(
            status(&other, &pinned),
            "release_id_mismatch",
            "a partial file list cannot exclude the candidate"
        );
    }
    pinned.enrichment.file_metadata[0]
        .exact_file
        .as_mut()
        .unwrap()
        .release_file_count = Some(1);
    assert_eq!(status(&other, &pinned), "version_mismatch");
}

#[test]
fn unpinned_evidence_neither_contradicts_nor_overrides_pinned_evidence() {
    let t = Target {
        file: "lib".into(),
        version: None,
        enabled: true,
    };
    for pin in [Pin::Exact, Pin::DifferentId, Pin::DifferentFile] {
        let broad = relation(
            "root",
            true,
            Some(&t),
            "curseforge:300",
            "curseforge",
            "required",
            Pin::Project,
        );
        let specific = relation(
            "root",
            true,
            Some(&t),
            "modrinth:Lib@V",
            "modrinth",
            "required",
            pin,
        );
        for rows in [
            [broad.clone(), specific.clone()],
            [specific.clone(), broad.clone()],
        ] {
            let groups = grouping::group(&rows, &mut false, usize::MAX);
            assert_eq!(groups.len(), 1);
            assert_eq!(groups[0]["status"], specific["status"]);
            assert_eq!(groups[0]["evidence"].as_array().unwrap().len(), 2);
        }
    }
}

#[test]
fn release_labels_are_grounded_and_separate_from_loader_version_and_pin_verdict() {
    use crate::mod_enrichment::ReleaseLabel;
    let mut a=row("a"); let mut b=row("b");
    let mut root=matched(Provider::Modrinth,"A","root",Some("B"));root.file_id=None;
    let dep=&mut root.exact_file.as_mut().unwrap().dependencies.as_mut().unwrap()[0]; dep.version_id=Some("pin".into());
    root.release_labels.insert("pin".into(), ReleaseLabel{project_id:Some("B".into()),version_number:Some("req-1.0".into()),..Default::default()});
    let mut local=matched(Provider::Modrinth,"B","installed",None);local.file_id=None;
    local.release_labels.insert("installed".into(), ReleaseLabel{project_id:Some("B".into()),version_number:Some("local-2.0".into()),..Default::default()});
    a.enrichment.file_metadata.push(root); b.enrichment.file_metadata.push(local);
    let check=|a:&CachedFile,b:&CachedFile,requested:Value,local:Value|{
        let mods=views(&[a.clone(),b.clone()]);let edge=&mods[0]["dependency_relations"]["outgoing"][0];
        assert_eq!(edge,&mods[1]["dependency_relations"]["incoming"][0]);
        for v in [edge,&edge["evidence"][0]] {assert_eq!(v["requested_version"],requested);assert_eq!(v["local_release_version"],local);assert_eq!(v["target_version"],"1.0");assert_eq!(v["status"],"release_id_mismatch");}
    };
    check(&a,&b,json!("req-1.0"),json!("local-2.0"));
    a.enrichment.file_metadata[0].release_labels.get_mut("pin").unwrap().project_id=Some("Other".into());
    b.enrichment.file_metadata[0].release_labels.get_mut("installed").unwrap().version_number=Some("installed".into());
    check(&a,&b,Value::Null,Value::Null);
    b.enrichment.file_metadata[0].version_name=Some("verified hash release".into());
    check(&a,&b,Value::Null,json!("verified hash release"));
}
