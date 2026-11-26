use super::*;

#[tokio::test]
async fn explicit_client_batch_includes_retained_target_and_discloses_required_dependents() {
    let (base, app, _temp, _transport, ctx) = fixture().await;
    for (file, id) in [("library.jar", "library"), ("consumer.jar", "consumer"),
        ("client-in-name.jar", "unrelated"), ("off.jar.disabled", "off")] {
        add_jar(&ctx, file, format!(r#"{{"schemaVersion":1,"id":"{id}","version":"1","environment":"*"}}"#).as_bytes(), None);
    }
    install_platform_transport(&app, &ctx, json!({
        "library.jar":{"environment":"client_only"}, "off.jar.disabled":{"environment":"client_only"},
        "consumer.jar":{"dependencies":[{"project_id":"library","dependency_type":"required"}]}
    })).await;
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap(); idle(&app).await;
    let inventory = info(&base).await;
    let library = inventory["mods"].as_array().unwrap().iter().find(|row| row["file"] == "library.jar").unwrap();
    assert_eq!(library["verified_client_only"], true);
    assert_eq!(library["metadata_assessment"]["auto_disable"], false, "recommendation must still retain a required library");
    let before = physical_names(&ctx.mods_dir()).unwrap();
    let plan = preview_body(&base).await;
    assert_eq!(physical_names(&ctx.mods_dir()).unwrap(), before);
    assert_eq!(plan["candidate_count"], 1);
    assert_eq!(plan["cascade_count"], 1);
    assert_eq!(plan["files"][0]["file"], "consumer.jar");
    assert_eq!(plan["files"][0]["reason"], "mandatory_dependency");
    assert_eq!(plan["files"][0]["causes"][0]["file"], "library.jar");
    assert_eq!(plan["files"][1]["file"], "library.jar");
    // A persisted pre-full-scope report must not fall back to the automatic
    // recommendation subset (which excludes library.jar), even with a token.
    let path = ctx.dir.join(".mcs/operations/diagnose/report.json");
    let mut legacy: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    legacy.as_object_mut().unwrap().remove("client_batch_scope_schema");
    std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let rejected = preview_response(&base).await;
    assert_eq!(rejected.status(), reqwest::StatusCode::CONFLICT);
    assert!(rejected.text().await.unwrap().contains("重新运行“模组信息分析”"));
    assert_eq!(post(&base, "/disable-clients", json!({"confirmation_token":plan["confirmation_token"]})).await.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(physical_names(&ctx.mods_dir()).unwrap(), before);
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap(); idle(&app).await;
    let fresh = preview_body(&base).await;
    assert_ne!(fresh["confirmation_token"], plan["confirmation_token"]);
    assert_eq!(fresh["files"], plan["files"]);
    assert_eq!(post(&base, "/disable-clients", json!({"confirmation_token":plan["confirmation_token"]})).await.status(), reqwest::StatusCode::CONFLICT);
    let response = post(&base, "/disable-clients", json!({"confirmation_token":fresh["confirmation_token"]})).await;
    assert_eq!(response.status(), reqwest::StatusCode::OK, "{}", response.text().await.unwrap());
    for file in ["library.jar.disabled", "consumer.jar.disabled", "client-in-name.jar", "off.jar.disabled"] {
        assert!(ctx.mods_dir().join(file).is_file());
    }
}

#[tokio::test]
async fn incomplete_declarations_in_removed_or_disabled_files_do_not_require_ack() {
    let (base, app, _temp, _transport, ctx) = fixture().await;
    add_jar(&ctx, "root.jar", br#"{"schemaVersion":1,"id":"root","version":"1"}"#, None);
    install_platform_transport(&app, &ctx, json!({
        "root.jar":{"environment":"client_only","dependencies":null},
        "client.jar.client-only-disabled":{"dependencies":null}
    })).await;
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap(); idle(&app).await;
    let path = ctx.dir.join(".mcs/operations/diagnose/report.json");
    let mut snapshot: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(snapshot["platform_dependencies_complete"], false);
    let preview = preview_body(&base).await;
    assert_eq!(preview["requires_ack"], false);
    assert_eq!(preview["unknown"], json!([]));
    assert_eq!(preview["files"][0]["file"], "root.jar");
    // A false aggregate is allowed; a missing survivor graph row is not.
    snapshot["disable_graph"].as_array_mut().unwrap().retain(|row| row["file"] != "plain.jar");
    std::fs::write(&path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
    assert_eq!(preview_response(&base).await.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(post(&base, "/disable-clients", json!({"confirmation_token":preview["confirmation_token"],"acknowledge_incomplete":true})).await.status(), reqwest::StatusCode::CONFLICT);
    assert!(ctx.mods_dir().join("root.jar").exists());
}

#[tokio::test]
async fn affected_ambiguous_required_provider_is_not_an_acknowledgeable_coverage_gap() {
    let (base, app, _temp, _transport, ctx) = fixture().await;
    for file in ["choice", "alternate"] {
        add_jar(&ctx, &format!("{file}.jar"), format!(r#"{{"schemaVersion":1,"id":"{file}","version":"1"}}"#).as_bytes(), None);
    }
    install_platform_transport(&app, &ctx, json!({
        "choice.jar":{"environment":"client_only","project_id":"library"},
        "alternate.jar":{"project_id":"library"},
        "plain.jar":{"dependencies":[{"project_id":"library","dependency_type":"required"}]}
    })).await;
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap(); idle(&app).await;
    let response = preview_response(&base).await;
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    assert!(response.text().await.unwrap().contains("多个可能提供者"));
    assert!(ctx.mods_dir().join("choice.jar").exists());
}

#[tokio::test]
async fn stale_release_pin_only_warns_when_its_local_project_is_in_the_batch() {
    let (base, app, _temp, _transport, ctx) = fixture().await;
    add_jar(&ctx, "root.jar", br#"{"schemaVersion":1,"id":"root","version":"1"}"#, None);
    add_jar(&ctx, "active.jar", br#"{"schemaVersion":1,"id":"active","version":"1"}"#, None);
    install_platform_transport(&app, &ctx, json!({
        "root.jar":{"environment":"client_only"},
        "plain.jar":{"dependencies":[
            {"project_id":"root","version_id":"old-root-release","dependency_type":"required"},
            {"project_id":"active","version_id":"old-active-release","dependency_type":"required"}]}
    })).await;
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap(); idle(&app).await;
    let preview = preview_body(&base).await;
    assert_eq!(preview["total_count"], 1, "a stale pin is not a verified cascade");
    assert_eq!(preview["requires_ack"], true);
    let unknown = preview["unknown"].as_array().unwrap();
    assert_eq!(unknown.len(), 1);
    assert!(unknown[0].as_str().unwrap().contains("old-root-release"));
    assert!(ctx.mods_dir().join("plain.jar").exists());
}
