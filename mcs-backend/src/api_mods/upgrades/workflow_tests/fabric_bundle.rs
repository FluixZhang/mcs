//! A consumer upgrade must not ask the operator to upgrade Fabric API's own
//! embedded modules (or other, untouched consumers of the same library).
use super::*;

#[tokio::test]
async fn upgrading_a_consumer_keeps_satisfied_fabric_bundle_out_of_the_plan() {
    let f = Fixture::new("storage-old.jar").await;
    let metadata = json!({"schemaVersion":1,"id":"fabric-api","name":"Fabric API","version":"1.0.0",
        "jars":[{"file":"META-INF/jars/network.jar"},{"file":"META-INF/jars/registry.jar"}]});
    let bundle = jar_fixture(&[
        ("fabric.mod.json", &serde_json::to_vec(&metadata).unwrap()),
        ("META-INF/jars/network.jar", &jar("fabric-networking-api-v1", "1.0.0", json!({"fabric-registry-sync-v0":"*"}))),
        ("META-INF/jars/registry.jar", &jar("fabric-registry-sync-v0", "1.0.0", json!({}))),
    ]);
    let library = "fabric-api-1.jar";
    fs::write(f.mods.join(library), &bundle).unwrap();
    fs::write(f.mods.join("unrelated.jar"), jar("unrelated", "1.0.0", json!({"fabric-api":"*"}))).unwrap();
    f.app.request_mod_operation(INSTANCE, crate::mod_operations::Kind::Diagnose, ACTOR).await.unwrap();
    f.app.mod_operations().tasks.wait_idle().await;

    let new_root = jar("rootmod", "2.0.0", json!({"fabric-api":"*"}));
    CATALOG.scope(catalog(&new_root, &f.lib), async {
        let review = f.create().await;
        assert_eq!(review.phase, "review", "{:?}", review.message);
        let report = review.analysis.as_ref().unwrap();
        assert!(report.issues.iter().all(|i| i.code == "platform_declarations_unknown"));
        assert_eq!(report.changes.len(), 1);
        assert!(report.relations.is_empty(), "no platform declared a dependency");
        assert!(report.relations.iter().all(|r| r.file != library && r.file != "unrelated.jar"), "unrelated dependency rows: {:?}", report.relations);
        assert!(report.cycles.is_empty());
        let done = f.act(&review, Action::Confirm(report.required_acceptances.clone())).await.unwrap();
        assert_eq!(done.phase, "completed");
        assert_eq!(done.changed_files, [ROOT_NEW]);
        assert_eq!(fs::read(f.mods.join(library)).unwrap(), bundle);
        let history = f.app.operation_for_actor(INSTANCE, &done.unified_operation_id, ACTOR).await.unwrap();
        let result = history.operation.result.unwrap();
        let item = &result.item_results[0];
        assert_eq!(item["file"], f.root_name);
        assert_eq!(item["destination"], ROOT_NEW);
        assert_eq!(item["actual_file"], ROOT_NEW);
        assert_eq!(item["published"], true);
        f.app.mod_operations().tasks.wait_idle().await;
    }).await;
    f.app.shutdown().await.unwrap();
}
