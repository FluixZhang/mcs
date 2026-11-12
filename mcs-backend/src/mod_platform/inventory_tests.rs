use super::*;
use crate::{mod_enrichment::Provider, modmeta::{ModDependencyRef, ModEnvironment, ModMetadata, ProvidedId}, modpack::ModLoaderType};
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
struct Item { file: String, local: ModMetadata, provided: Vec<ProvidedId>, matches: Vec<ProviderMatch>, enabled: bool }
fn item(id: &str, local: Option<ModEnvironment>, side: Option<&str>) -> Item {
    let provided = vec![ProvidedId { id: id.into(), provider_mod_id: id.into(), provider_version: Some("1.0.0".into()), depth: 0 }];
    Item { file: format!("{id}.jar"), local: ModMetadata { descriptor: Some("fabric.mod.json".into()), mod_id: Some(id.into()), version: Some("1.0.0".into()), environment: local, mc_range: Some(">=1.20".into()), server_facts_complete: true, ..Default::default() }, provided,
        matches: side.map(|side| vec![ProviderMatch { provider: Provider::Modrinth, project_id: id.into(), version_id: Some(format!("version-{id}")), exact_file: Some(ExactFileMetadata { sha1: Some(SHA.into()), size: Some(100), game_versions: Some(vec!["1.20.1".into()]), loaders: Some(vec!["fabric".into()]), environment: Some(side.into()), environment_scope: Some("version".into()), dependencies: Some(vec![]), ..Default::default() }), ..Default::default() }]).unwrap_or_default(), enabled: true }
}
fn requires(item: &mut Item, id: &str, range: &str) { item.local.depends.push(ModDependencyRef { mod_id: id.into(), version_range: Some(range.into()) }); }
fn run(items: &[Item]) -> Vec<EffectiveMetadata> {
    let files: Vec<_> = items.iter().map(|i| InventoryFile { file: &i.file, sha1: SHA, sha512: "", size: 100, metadata: &i.local, provided: &i.provided, matches: i.matches.iter().collect(), enabled: i.enabled }).collect();
    assess_inventory(&files, "1.20.1", Some(ModLoaderType::Fabric), Some("0.16.10"))
}
#[test]
fn modrinth_client_only_wins_over_explicit_star_and_missing_environment() {
    let mut star = item("star", Some(ModEnvironment::Both), Some("client_only"));
    let mut cf = star.matches[0].clone(); cf.provider = Provider::CurseForge; cf.file_id = Some("7".into()); cf.exact_file.as_mut().unwrap().environment = Some("client_and_server".into());
    star.matches.insert(0, cf); // reverse order and contradict the preferred provider
    let results = run(&[star, item("omitted", None, Some("client_only"))]);
    for result in results { assert!(result.auto_disable); assert_eq!(result.environment, Some(ModEnvironment::Client)); assert_eq!(result.side_source, "platform"); assert_eq!(result.server_loadable, Some(true)); }
}
#[test]
fn athena_is_retained_for_enabled_chipped_but_skinlayers_remains_client_only() {
    let mut chipped = item("chipped", Some(ModEnvironment::Both), Some("client_and_server")); requires(&mut chipped, "athena", ">=3.1.1");
    let mut athena = item("athena", Some(ModEnvironment::Both), Some("client_only")); athena.provided[0].provider_version = Some("3.1.2".into());
    let mut items = vec![chipped, athena, item("skinlayers3d", None, Some("client_only"))];
    let results = run(&items);
    assert!(!results[1].auto_disable); assert_eq!(results[1].required_by[0].file, "chipped.jar");
    assert_eq!(results[1].environment, Some(ModEnvironment::Client)); assert_eq!(results[1].platform.server_compatible, Some(false));
    assert_eq!(results[1].compatible, None); assert_eq!(results[1].server_compatible, None); assert_eq!(results[1].side_source, "required_dependency");
    assert!(results[2].auto_disable); assert!(results[2].required_by.is_empty());
    items[0].enabled = false; assert!(run(&items)[1].auto_disable, "a disabled requester cannot justify retention");
}
#[test]
fn client_cycles_cannot_bootstrap_server_retention_but_real_roots_propagate_transitively() {
    let mut a = item("a", Some(ModEnvironment::Both), Some("client_only")); requires(&mut a, "b", "*");
    let mut b = item("b", None, Some("client_only")); requires(&mut b, "a", "*");
    assert!(run(&[a, b]).iter().all(|r| r.auto_disable));
    let mut root = item("root", Some(ModEnvironment::Both), None); requires(&mut root, "a", "*");
    let mut a = item("a", Some(ModEnvironment::Both), Some("client_only")); requires(&mut a, "b", "*");
    let mut b = item("b", None, Some("client_only")); requires(&mut b, "a", "*");
    let results = run(&[root, a, b]); assert!(!results[1].auto_disable); assert!(!results[2].auto_disable); assert_eq!(results[2].required_by[0].file, "a.jar");
}
#[test]
fn optional_relations_and_disabled_roots_do_not_protect_client_mods() {
    let mut root = item("root", Some(ModEnvironment::Both), Some("client_and_server"));
    root.local.recommends.push(ModDependencyRef { mod_id: "client".into(), version_range: None });
    root.matches[0].exact_file.as_mut().unwrap().dependencies = Some(vec![PlatformDependency { project_id: Some("client".into()), version_id: None, kind: DependencyKind::Optional }]);
    let mut disabled = item("disabled", Some(ModEnvironment::Both), None); requires(&mut disabled, "client", "*"); disabled.enabled = false;
    assert!(run(&[root, disabled, item("client", None, Some("client_only"))])[2].auto_disable);
}
#[test]
fn nonloadable_wrong_version_and_wrong_loader_files_are_not_declared_server_dependencies() {
    let mut root = item("root", Some(ModEnvironment::Both), None);
    requires(&mut root, "old", ">=2.0"); requires(&mut root, "client", "*"); requires(&mut root, "foreign", "*");
    let mut foreign = item("foreign", Some(ModEnvironment::Both), Some("client_only")); foreign.matches[0].exact_file.as_mut().unwrap().loaders = Some(vec!["neoforge".into()]);
    let results = run(&[root, item("old", None, Some("client_only")), item("client", Some(ModEnvironment::Client), Some("client_only")), foreign]);
    assert!(results[1..].iter().all(|r| r.auto_disable && r.required_by.is_empty()));
}
#[test]
fn platform_required_edges_are_namespaced_hash_verified_and_version_specific() {
    let mut root = item("root", Some(ModEnvironment::Both), Some("client_and_server"));
    root.matches[0].exact_file.as_mut().unwrap().dependencies = Some(vec![PlatformDependency { project_id: Some("lib".into()), version_id: Some("version-lib".into()), kind: DependencyKind::Required }]);
    let mut target = item("lib", None, Some("client_only"));
    let mut cf = target.matches[0].clone(); cf.provider = Provider::CurseForge; cf.file_id = Some("version-lib".into()); target.matches = vec![cf];
    let mut items = vec![root, target]; assert!(run(&items)[1].auto_disable, "CF identifiers must not satisfy a Modrinth edge");
    let mut mr = items[1].matches[0].clone(); mr.provider = Provider::Modrinth; mr.exact_file.as_mut().unwrap().sha1 = Some("b".repeat(40)); items[1].matches.push(mr);
    assert!(run(&items)[1].auto_disable, "an unverified association is not evidence");
    items[1].matches[1].exact_file.as_mut().unwrap().sha1 = Some(SHA.into()); items[1].matches[1].version_id = Some("wrong-version".into());
    assert!(run(&items)[1].auto_disable);
    items[1].matches[1].version_id = Some("version-lib".into());
    assert_eq!(run(&items)[1].required_by[0].source, "modrinth");
}
#[test]
fn complete_server_provider_avoids_retaining_extra_client_alias_but_client_nested_ids_do_not() {
    let mut root = item("root", Some(ModEnvironment::Both), None); requires(&mut root, "api", ">=1.0");
    let mut server = item("server", Some(ModEnvironment::Both), None); server.provided[0].id = "api".into();
    let mut client = item("client", None, Some("client_only")); client.provided[0].id = "api".into();
    let mut items = vec![root, server, client]; assert!(run(&items)[2].auto_disable);
    items[1].local.server_provided = Some(vec![]); // old all-side index includes a client-only nested ID
    assert!(!run(&items)[2].auto_disable);
}
#[test]
fn incomplete_roots_and_retained_dependency_trees_defer_filtering_without_inventing_server_support() {
    let mut root = item("root", Some(ModEnvironment::Both), None); root.local.server_facts_complete = false;
    let results = run(&[root, item("client", None, Some("client_only"))]);
    assert!(!results[1].auto_disable); assert!(results[1].filter_deferred); assert_eq!(results[1].server_compatible, Some(false));
    let mut root = item("root", Some(ModEnvironment::Both), None); requires(&mut root, "lib", "*");
    let mut lib = item("lib", None, Some("client_only")); lib.local.server_facts_complete = false;
    assert!(run(&[root, lib, item("client", None, Some("client_only"))])[2].filter_deferred);
}
#[test]
fn server_optional_is_not_client_only_and_file_fallback_only_fills_missing_platform_side() {
    let mut both = item("both", Some(ModEnvironment::Client), Some("client_only_server_optional"));
    let cf = ProviderMatch { provider: Provider::CurseForge, project_id: "cf".into(), file_id: Some("1".into()), exact_file: Some(ExactFileMetadata { sha1: Some(SHA.into()), size: Some(100), environment: Some("client_only".into()), environment_scope: Some("version".into()), ..Default::default() }), ..Default::default() };
    both.matches.insert(0, cf);
    let results = run(&[both, item("local_client", Some(ModEnvironment::Client), None)]);
    assert!(!results[0].auto_disable); assert_eq!(results[0].environment, Some(ModEnvironment::Both)); assert_eq!(results[0].platform.side_provider.as_deref(), Some("modrinth"));
    assert!(results[1].auto_disable); assert_eq!(results[1].side_source, "jar_fallback");
}
#[test]
fn relationship_budget_defers_filtering_instead_of_treating_truncation_as_no_dependencies() {
    let mut root = item("root", Some(ModEnvironment::Both), None);
    root.local.depends = (0..131073).map(|i| ModDependencyRef { mod_id: format!("id{i}"), version_range: None }).collect();
    let results = run(&[root, item("client", None, Some("client_only"))]);
    assert!(results[1].filter_deferred); assert!(!results[1].auto_disable);
}
