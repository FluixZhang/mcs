use super::*;
use crate::mod_enrichment::{Provider, ProviderMatch};
use crate::mod_platform::{DependencyKind, ExactFileMetadata, PlatformDependency};

fn context() -> ModsContext {
    ModsContext { id: "graph-test".into(), dir: std::env::temp_dir(), mc_version: "1.20.1".into(),
        loader: Some(crate::modpack::ModLoaderType::Fabric), loader_version: None, java_version: None,
        state: crate::instance::InstanceState::Stopped, recovery_required: false, has_pack_provenance: false }
}
fn record(file: &str, provider: Provider, project: &str, version: &str) -> ModRecord {
    let (enabled_name, state) = split_state(file).unwrap();
    let sha1 = "a".repeat(40);
    ModRecord { file: file.into(), enabled_name, state, path: file.into(), size: 100, modified_ms: 0,
        hashes: Hashes { sha1: sha1.clone(), ..Default::default() },
        metadata: ModMetadata { mod_id: Some("same-local-id".into()), version: Some("99".into()), ..Default::default() },
        provided: vec![], enrichment: Enrichment { file_metadata: vec![ProviderMatch {
            provider, project_id: project.into(), version_id: Some(version.into()), file_id: Some(version.into()),
            exact_file: Some(ExactFileMetadata { sha1: Some(sha1), size: Some(100), dependencies: Some(vec![]), ..Default::default() }),
            ..Default::default()
        }], ..Default::default() } }
}
fn dependency(record: &mut ModRecord, project: &str, version: Option<&str>, kind: DependencyKind) {
    record.enrichment.file_metadata[0].exact_file.as_mut().unwrap().dependencies.as_mut().unwrap().push(
        PlatformDependency { project_id: Some(project.into()), version_id: version.map(str::to_owned), kind });
}
fn edges<'a>(graph: &'a Value, file: &str) -> &'a Value {
    &graph.as_array().unwrap().iter().find(|row| row["file"] == file).unwrap()["dependencies"]
}

#[test]
fn platform_graph_uses_verified_namespace_and_exact_version_only() {
    let mut consumer = record("consumer.jar", Provider::Modrinth, "consumer", "consumer-v1");
    dependency(&mut consumer, "library", Some("library-v1"), DependencyKind::Required);
    dependency(&mut consumer, "optional", None, DependencyKind::Optional);
    let good = record("good.jar", Provider::Modrinth, "library", "library-v1");
    let alternative = record("alternative.jar", Provider::Modrinth, "library", "library-v1");
    let wrong_version = record("wrong-version.jar", Provider::Modrinth, "library", "library-v2");
    let wrong_project = record("wrong-project.jar", Provider::Modrinth, "other", "library-v1");
    let wrong_namespace = record("wrong-namespace.jar", Provider::CurseForge, "library", "library-v1");
    let disabled = record("disabled.jar.disabled", Provider::Modrinth, "library", "library-v1");
    let mut unverified = record("unverified.jar", Provider::Modrinth, "library", "library-v1");
    unverified.enrichment.file_metadata[0].exact_file.as_mut().unwrap().sha1 = Some("b".repeat(40));
    let mut local_only = record("local-only.jar", Provider::Modrinth, "library", "library-v1");
    local_only.enrichment.file_metadata.clear();
    let graph = diagnostic_graph(&context(), &[consumer, good, alternative, wrong_version, wrong_project, wrong_namespace, disabled, unverified, local_only]).unwrap();
    assert_eq!(edges(&graph, "consumer.jar"), &json!([{"dependency":"modrinth:library@library-v1","providers":["alternative.jar","good.jar"]}]));
    assert!(edges(&graph, "local-only.jar").as_array().unwrap().is_empty());
    assert!(graph.as_array().unwrap().iter().all(|row| row["file"] != "disabled.jar.disabled"));
}

#[test]
fn curseforge_only_cannot_contribute_installed_policy_edges() {
    let mut consumer = record("consumer.jar", Provider::CurseForge, "100", "101");
    dependency(&mut consumer, "200", Some("201"), DependencyKind::Required);
    let good = record("good.jar", Provider::CurseForge, "200", "201");
    let mut label_only = record("label-only.jar", Provider::CurseForge, "200", "201");
    label_only.enrichment.file_metadata[0].file_id = Some("202".into());
    let graph = diagnostic_graph(&context(), &[consumer, good, label_only]).unwrap();
    assert_eq!(edges(&graph, "consumer.jar"), &json!([]));
}

#[tokio::test]
async fn bulk_plan_rejects_legacy_graph_even_when_marked_complete() {
    let error = checked_plan(&context(), &json!({"graph_schema":3,"platform_dependencies_complete":true})).await.unwrap_err();
    assert!(matches!(error, ApiError::App(AppError::Conflict(_))));
    assert_eq!(impact::REQUIRED_GRAPH_SCHEMA, 4);
}
