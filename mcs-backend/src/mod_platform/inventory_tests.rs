use super::*;
use crate::{mod_enrichment::Provider, modmeta::{ModDependencyRef, ModEnvironment, ModMetadata, ProvidedId}, modpack::ModLoaderType};
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
struct Item { file: String, local: ModMetadata, provided: Vec<ProvidedId>, matches: Vec<ProviderMatch>, enabled: bool }
fn item(id: &str, local: Option<ModEnvironment>, side: Option<&str>) -> Item {
    let provided = vec![ProvidedId { id: id.into(), provider_mod_id: id.into(), provider_version: Some("1.0.0".into()), depth: 0 }];
    Item { file: format!("{id}.jar"), local: ModMetadata { descriptor: Some("fabric.mod.json".into()), mod_id: Some(id.into()), version: Some("1.0.0".into()), environment: local, mc_range: Some(">=1.20".into()), server_facts_complete: true, ..Default::default() }, provided,
        matches: side.map(|side| vec![ProviderMatch { provider: Provider::Modrinth, project_id: id.into(), version_id: Some(format!("version-{id}")), exact_file: Some(ExactFileMetadata { sha1: Some(SHA.into()), size: Some(100), game_versions: Some(vec!["1.20.1".into()]), loaders: Some(vec!["fabric".into()]), environment: Some(side.into()), environment_scope: Some("version".into()), dependencies: Some(vec![]), ..Default::default() }), dependency_graph: Some(crate::platform_dependencies::Graph { complete: true, ..Default::default() }), ..Default::default() }]).unwrap_or_default(), enabled: true }
}
fn requires(item: &mut Item, id: &str) {
    item.matches[0].exact_file.as_mut().unwrap().dependencies.as_mut().unwrap().push(PlatformDependency { project_id: Some(id.into()), version_id: None, kind: DependencyKind::Required });
}
fn run(items: &[Item]) -> Vec<EffectiveMetadata> {
    let files: Vec<_> = items.iter().map(|i| InventoryFile { file: &i.file, sha1: SHA, sha512: "", size: 100, metadata: &i.local, provided: &i.provided, matches: i.matches.iter().collect(), enabled: i.enabled }).collect();
    assess_inventory(&files, "1.20.1", Some(ModLoaderType::Fabric), Some("0.16.10"))
}
#[test]
fn modrinth_client_classification_preserves_descriptor_admission() {
    let mut star = item("star", Some(ModEnvironment::Both), Some("client_only"));
    let mut cf = star.matches[0].clone(); cf.provider = Provider::CurseForge; cf.file_id = Some("7".into()); cf.exact_file.as_mut().unwrap().environment = Some("client_and_server".into());
    star.matches.insert(0, cf);
    let results = run(&[star, item("omitted", None, Some("client_only"))]);
    for result in results {
        assert!(result.auto_disable); assert_eq!(result.environment, Some(ModEnvironment::Client));
        assert_eq!(result.side_source, "platform"); assert_eq!(result.server_loadable, Some(true)); assert!(result.jar_fallback_allowed);
    }
}
#[test]
fn verified_required_relation_retains_client_without_claiming_server_support() {
    let mut chipped = item("chipped", Some(ModEnvironment::Both), Some("client_and_server")); requires(&mut chipped, "athena");
    // A coherent server-loadable descriptor permits retaining the platform dependency.
    let athena = item("athena", Some(ModEnvironment::Both), Some("client_only"));
    let mut items = vec![chipped, athena, item("skinlayers3d", None, Some("client_only"))];
    let results = run(&items);
    assert!(!results[1].auto_disable); assert_eq!(results[1].required_by[0].file, "chipped.jar");
    assert_eq!(results[1].environment, Some(ModEnvironment::Client)); assert_eq!(results[1].platform.server_compatible, Some(false));
    assert_eq!(results[1].compatible, None); assert_eq!(results[1].server_compatible, None); assert_eq!(results[1].side_source, "required_dependency");
    assert!(results[2].auto_disable); assert!(results[2].required_by.is_empty());
    items[0].enabled = false; assert!(run(&items)[1].auto_disable);
}
#[test]
fn curseforge_required_relation_cannot_retain_client_or_fill_missing_declaration() {
    let mut root = item("root", Some(ModEnvironment::Both), Some("client_and_server"));
    root.matches[0].dependency_graph = None;
    let mut cf_root = root.matches[0].clone();
    cf_root.provider = Provider::CurseForge; cf_root.file_id = Some("root-file".into());
    cf_root.exact_file.as_mut().unwrap().dependencies = Some(vec![PlatformDependency {
        project_id: Some("cf-lib".into()), version_id: Some("lib-file".into()), kind: DependencyKind::Required,
    }]);
    root.matches.push(cf_root);
    let mut target = item("lib", Some(ModEnvironment::Both), Some("client_only"));
    let mut cf_target = target.matches[0].clone();
    cf_target.provider = Provider::CurseForge; cf_target.project_id = "cf-lib".into(); cf_target.file_id = Some("lib-file".into());
    target.matches.push(cf_target);
    let mut items = vec![root, target];
    let result = run(&items);
    assert!(result[0].platform.dependencies_complete, "direct declarations need no recursive graph");
    assert!(result[1].auto_disable);
    assert!(result[1].required_by.is_empty());
    items[0].matches[0].exact_file.as_mut().unwrap().dependencies = None;
    let result = run(&items);
    assert!(result[1].filter_deferred && !result[1].auto_disable);
    assert!(result[1].required_by.is_empty());
}
#[test]
fn client_cycles_need_a_real_root_and_propagate_verified_relations() {
    let mut a = item("a", Some(ModEnvironment::Both), Some("client_only")); requires(&mut a, "b");
    let mut b = item("b", None, Some("client_only")); requires(&mut b, "a");
    assert!(run(&[a, b]).iter().all(|r| r.auto_disable));
    let mut root = item("root", None, Some("client_and_server")); requires(&mut root, "a");
    let mut a = item("a", None, Some("client_only")); requires(&mut a, "b");
    let mut b = item("b", None, Some("client_only")); requires(&mut b, "a");
    let results = run(&[root, a, b]);
    assert!(!results[1].auto_disable); assert!(!results[2].auto_disable); assert_eq!(results[2].required_by[0].file, "a.jar");
}
#[test]
fn optional_relations_and_disabled_roots_do_not_protect_clients() {
    let mut root = item("root", None, Some("client_and_server"));
    root.matches[0].exact_file.as_mut().unwrap().dependencies = Some(vec![PlatformDependency { project_id: Some("client".into()), version_id: None, kind: DependencyKind::Optional }]);
    let mut disabled = item("disabled", None, Some("client_and_server")); requires(&mut disabled, "client"); disabled.enabled = false;
    assert!(run(&[root, disabled, item("client", None, Some("client_only"))])[2].auto_disable);
}
#[test]
fn local_dependencies_and_provided_aliases_cannot_change_platform_policy() {
    let mut root = item("root", None, Some("client_and_server"));
    root.local.depends.push(ModDependencyRef { mod_id: "api".into(), version_range: Some("*".into()) });
    let mut client = item("client", None, Some("client_only")); client.provided[0].id = "api".into();
    let mut items = vec![root, client];
    assert!(run(&items)[1].auto_disable); assert!(run(&items)[1].required_by.is_empty());
    items[0].local.server_facts_complete = false;
    items[0].local.parse_error = Some("unreadable descriptor".into());
    items[1].provided.clear();
    assert!(run(&items)[1].auto_disable, "only platform dependency completeness governs this policy");
}
#[test]
fn platform_required_edges_are_namespaced_hash_verified_and_version_specific() {
    let mut root = item("root", None, Some("client_and_server"));
    root.matches[0].exact_file.as_mut().unwrap().dependencies = Some(vec![PlatformDependency { project_id: Some("lib".into()), version_id: Some("version-lib".into()), kind: DependencyKind::Required }]);
    let mut target = item("lib", None, Some("client_only"));
    let mut cf = target.matches[0].clone(); cf.provider = Provider::CurseForge; cf.file_id = Some("version-lib".into()); target.matches = vec![cf];
    let mut items = vec![root, target]; assert!(run(&items)[1].required_by.is_empty(), "CF IDs cannot satisfy a Modrinth edge");
    assert!(run(&items)[1].filter_deferred);
    let mut mr = items[1].matches[0].clone(); mr.provider = Provider::Modrinth; mr.exact_file.as_mut().unwrap().sha1 = Some("b".repeat(40)); items[1].matches.push(mr);
    assert!(run(&items)[1].required_by.is_empty(), "unverified associations are not evidence");
    assert!(run(&items)[1].filter_deferred);
    items[1].matches[1].exact_file.as_mut().unwrap().sha1 = Some(SHA.into()); items[1].matches[1].version_id = Some("wrong-version".into());
    assert!(run(&items)[1].auto_disable);
    items[1].matches[1].version_id = Some("version-lib".into());
    assert_eq!(run(&items)[1].required_by[0].source, "modrinth");
}
#[test]
fn known_platform_incompatibility_is_not_relabelled_as_server_dependency() {
    let mut root = item("root", None, Some("client_and_server")); requires(&mut root, "foreign");
    let mut target = item("foreign", Some(ModEnvironment::Both), Some("client_only"));
    target.matches[0].exact_file.as_mut().unwrap().loaders = Some(vec!["neoforge".into()]);
    let results = run(&[root, target]);
    assert!(results[1].auto_disable); assert!(results[1].required_by.is_empty()); assert_eq!(results[1].compatible, Some(false));
}
#[test]
fn unknown_platform_dependencies_defer_filtering_without_inventing_server_support() {
    let root = item("root", Some(ModEnvironment::Both), None);
    let results = run(&[root, item("client", None, Some("client_only"))]);
    assert!(!results[1].auto_disable); assert!(results[1].filter_deferred); assert_eq!(results[1].server_compatible, Some(false));
    let mut root = item("root", None, Some("client_and_server")); requires(&mut root, "lib");
    root.matches[0].dependency_graph.as_mut().unwrap().complete = false;
    let results = run(&[root, item("lib", None, Some("client_only")), item("client", None, Some("client_only"))]);
    assert!(!results[1].required_by.is_empty(), "direct verified relations survive incomplete recursive expansion");
    assert!(!results[2].filter_deferred); assert!(results[2].auto_disable, "recursive graph completeness is irrelevant to direct declarations");
}
#[test]
fn server_optional_is_not_client_only_and_descriptor_side_fills_missing_platform_side() {
    let both = item("both", Some(ModEnvironment::Client), Some("client_only_server_optional"));
    let results = run(&[both, item("local_client", Some(ModEnvironment::Client), None)]);
    assert!(!results[0].auto_disable); assert_eq!(results[0].environment, Some(ModEnvironment::Both));
    assert!(!results[1].auto_disable); assert_eq!(results[1].side_source, "jar_fallback");
    assert_eq!(results[1].environment, Some(ModEnvironment::Client)); assert_eq!(results[1].compatible, Some(false));
    assert_eq!(results[1].dependency_source, "unknown"); assert!(!results[1].platform.dependencies_complete);
}
#[test]
fn relationship_budget_defers_filtering_instead_of_treating_truncation_as_empty() {
    let mut root = item("root", None, Some("client_and_server"));
    root.matches[0].exact_file.as_mut().unwrap().dependencies = Some((0..131073).map(|i| PlatformDependency { project_id: Some(format!("id{i}")), version_id: None, kind: DependencyKind::Required }).collect());
    let results = run(&[root, item("client", None, Some("client_only"))]);
    assert!(results[1].filter_deferred); assert!(!results[1].auto_disable);
}
