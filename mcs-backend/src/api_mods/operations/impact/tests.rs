use super::*;
use crate::instance::InstanceState;
use crate::modmeta::ModMetadata;
use crate::modpack::ModLoaderType;
use crate::api_mods::operations::mutations::descriptor_matches_loader_or_library;

#[tokio::test]
async fn impact_capacity_rejects_idle_fixture_without_mutation_and_recovers_after_release() {
    let _fixture_guard = lock_impact_http_fixture().await;
    let (base, app, _store, _temp) = crate::api_mods::tests::http_fixture().await;
    install_test_transport(&app).await;
    let ctx = load_context(&app, "inst").await.unwrap();
    let requested = app.request_mod_operation("inst", Kind::Diagnose, "capacity-test").await.unwrap();
    let ops = app.mod_operations();
    tokio::time::timeout(std::time::Duration::from_secs(10), ops.tasks.wait_idle()).await.unwrap();
    let diagnosis = ops.tasks.current("inst", Kind::Diagnose).unwrap();
    assert_eq!(diagnosis.id, requested.id);
    assert_eq!(diagnosis.status, crate::mod_operations::Status::Succeeded, "{diagnosis:?}");
    assert!(!ops.tasks.busy("inst"));
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(10)).build().unwrap();
    let preview_request = || client.post(format!("{base}/api/instances/inst/mods/impact/preview"))
        .header("Cookie", "mcs_session=test").header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&json!({"action":"delete", "file":"plain.jar", "cascade_files":[]}));

    // Model two unrelated requests occupying the process-wide preview slots.
    // No task or write lease is held on this disposable instance.
    let preview_slots = preview_hash_semaphore().try_acquire_many_owned(2).unwrap();
    let rejected = preview_request().send().await.unwrap();
    assert_eq!(rejected.status(), reqwest::StatusCode::CONFLICT);
    let error: Value = rejected.json().await.unwrap();
    assert_eq!(error, json!({"error":"state_conflict", "message":"服务正忙，请稍后重试"}));
    assert!(!ops.tasks.busy("inst"));
    assert!(ctx.mods_dir().join("plain.jar").is_file());
    drop(preview_slots);
    let ready = preview_request().send().await.unwrap();
    assert_eq!(ready.status(), reqwest::StatusCode::OK);
    let plan: Value = ready.json().await.unwrap();
    let token = plan["confirmation_token"].as_str().unwrap();
    let delete_request = || client.delete(format!("{base}/api/instances/inst/mods/plain.jar"))
        .header("Cookie", "mcs_session=test").header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .json(&json!({"action":"delete", "file":"plain.jar", "cascade_files":[],
            "confirmation_token":token, "acknowledge_risks":true}));

    // The exact confirmed single-delete path also fails on global capacity,
    // independently of the instance's already-drained sync/diagnosis tasks.
    let commit_slots = commit_semaphore().try_acquire_many_owned(2).unwrap();
    let rejected = delete_request().send().await.unwrap();
    assert_eq!(rejected.status(), reqwest::StatusCode::CONFLICT);
    let error: Value = rejected.json().await.unwrap();
    assert_eq!(error, json!({"error":"state_conflict", "message":"服务正忙，请稍后重试"}));
    assert!(!ops.tasks.busy("inst"));
    assert!(ctx.mods_dir().join("plain.jar").is_file());
    assert!(!app.events("inst", 100).await.unwrap().iter().any(|event| event.kind == "mod_impact_delete"));
    drop(commit_slots);

    // Explicit release is the tested state transition, not an HTTP retry policy.
    let accepted = delete_request().send().await.unwrap();
    assert_eq!(accepted.status(), reqwest::StatusCode::OK);
    let result: Value = accepted.json().await.unwrap();
    assert_eq!(result["changed"], json!(["plain.jar"]));
    assert_eq!(result["partial"], false);
    assert!(!ctx.mods_dir().join("plain.jar").exists());
    let refresh_id = result["refresh_task"]["id"].as_str().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), ops.tasks.wait_idle()).await.unwrap();
    let refreshed = ops.tasks.current("inst", Kind::Diagnose).unwrap();
    assert_eq!(refreshed.id, refresh_id);
    assert_eq!(refreshed.status, crate::mod_operations::Status::Succeeded, "{refreshed:?}");
    assert!(!ops.tasks.busy("inst"));
    app.shutdown().await.unwrap();
}

fn make_context(loader: Option<ModLoaderType>) -> ModsContext {
    let temp = std::env::temp_dir().join(format!("mcs-impact-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&temp);
    ModsContext {
        id: "test-inst".into(),
        dir: temp.clone(),
        mc_version: "1.20.1".into(),
        loader,
        loader_version: None,
        java_version: None,
        state: InstanceState::Stopped,
        recovery_required: false,
        has_pack_provenance: false,
    }
}

fn make_report(
    files: &[&str],
    graph: Vec<Value>,
    mods: Vec<Value>,
    local_facts: Vec<Value>,
) -> Value {
    let files_json: Vec<_> = files
        .iter()
        .map(|f| json!({ "file": f, "sha512": format!("sha_{f}") }))
        .collect();
    json!({
        "schema": 1,
        "graph_schema": 2,
        "operation_id": "op_test_123",
        "revision": "rev_test_456",
        "files": files_json,
        "disable_graph": graph,
        "mods": mods,
        "local_facts": local_facts,
        "instance_generation": { "device": 1, "inode": 1 },
    })
}

#[test]
fn test_library_loader_matching_and_facts_preservation() {
    // 1. Forge root manifest library with mod_id None
    let mut lib_meta = ModMetadata {
        descriptor: Some("META-INF/MANIFEST.MF".into()),
        mod_id: None,
        parse_error: None,
        ..Default::default()
    };
    assert!(descriptor_matches_loader_or_library(&lib_meta, Some(ModLoaderType::Forge)));
    assert!(descriptor_matches_loader_or_library(&lib_meta, Some(ModLoaderType::NeoForge)));
    // Real loader error preserved: Forge library on Fabric is false!
    assert!(!descriptor_matches_loader_or_library(&lib_meta, Some(ModLoaderType::Fabric)));

    // 2. Corrupted library with parse error
    lib_meta.parse_error = Some("corrupted jar".into());
    assert!(!descriptor_matches_loader_or_library(&lib_meta, Some(ModLoaderType::Forge)));

    // 3. Regular Forge mod
    let forge_mod = ModMetadata {
        descriptor: Some("META-INF/mods.toml".into()),
        mod_id: Some("forge_mod".into()),
        ..Default::default()
    };
    assert!(descriptor_matches_loader_or_library(&forge_mod, Some(ModLoaderType::Forge)));
    assert!(!descriptor_matches_loader_or_library(&forge_mod, Some(ModLoaderType::Fabric)));

    // 4. Regular Fabric mod
    let fabric_mod = ModMetadata {
        descriptor: Some("fabric.mod.json".into()),
        mod_id: Some("fabric_mod".into()),
        ..Default::default()
    };
    assert!(descriptor_matches_loader_or_library(&fabric_mod, Some(ModLoaderType::Fabric)));
    assert!(!descriptor_matches_loader_or_library(&fabric_mod, Some(ModLoaderType::Forge)));
}

#[test]
fn test_impact_direct_and_indirect_closure() {
    let ctx = make_context(Some(ModLoaderType::Forge));
    // A -> B -> C
    // Target A. B depends on A (sole provider). C depends on B (sole provider).
    let graph = vec![
        json!({
            "file": "a.jar",
            "is_bridge": false,
            "dependencies": []
        }),
        json!({
            "file": "b.jar",
            "is_bridge": false,
            "dependencies": [
                {
                    "dependency": "mod_a",
                    "providers": ["a.jar"],
                    "uncertain_providers": []
                }
            ]
        }),
        json!({
            "file": "c.jar",
            "is_bridge": false,
            "dependencies": [
                {
                    "dependency": "mod_b",
                    "providers": ["b.jar"],
                    "uncertain_providers": []
                }
            ]
        }),
    ];

    let mods = vec![
        json!({ "file": "a.jar", "name": "Mod A", "icon_url": null }),
        json!({ "file": "b.jar", "name": "Mod B", "icon_url": null }),
        json!({ "file": "c.jar", "name": "Mod C", "icon_url": null }),
    ];

    let report = make_report(&["a.jar", "b.jar", "c.jar"], graph, mods, vec![]);

    let plan = build_impact_plan(
        &ctx,
        &report,
        ImpactAction::Disable,
        "a.jar",
        None, // Default selection
    )
    .unwrap();

    assert_eq!(plan.file, "a.jar");
    assert_eq!(plan.dependents.len(), 2);
    assert_eq!(plan.cascade_files.len(), 2);
    assert_eq!(plan.total, 3);
    assert_eq!(plan.selected_files, vec!["a.jar", "b.jar", "c.jar"]);
    assert!(plan.residual_risks.is_empty());
    assert!(!plan.requires_ack);

    let b_impact = plan.dependents.iter().find(|m| m.file == "b.jar").unwrap();
    assert!(b_impact.direct);
    assert!(b_impact.selected);
    assert!(b_impact.reason.contains("mod_a"));

    let c_impact = plan.dependents.iter().find(|m| m.file == "c.jar").unwrap();
    assert!(!c_impact.direct);
    assert!(c_impact.selected);
    assert!(c_impact.reason.contains("mod_b"));
}

#[test]
fn test_provider_alternative_does_not_cascade() {
    let ctx = make_context(Some(ModLoaderType::Fabric));
    // B depends on dep_x. Providers: [a.jar, alt.jar]
    // When a.jar is removed, alt.jar remains. B is NOT affected.
    let graph = vec![
        json!({
            "file": "a.jar",
            "is_bridge": false,
            "dependencies": []
        }),
        json!({
            "file": "alt.jar",
            "is_bridge": false,
            "dependencies": []
        }),
        json!({
            "file": "b.jar",
            "is_bridge": false,
            "dependencies": [
                {
                    "dependency": "dep_x",
                    "providers": ["a.jar", "alt.jar"],
                    "uncertain_providers": []
                }
            ]
        }),
    ];

    let mods = vec![
        json!({ "file": "a.jar", "name": "Mod A" }),
        json!({ "file": "alt.jar", "name": "Mod Alt" }),
        json!({ "file": "b.jar", "name": "Mod B" }),
    ];

    let report = make_report(&["a.jar", "alt.jar", "b.jar"], graph, mods, vec![]);

    let plan = build_impact_plan(
        &ctx,
        &report,
        ImpactAction::Disable,
        "a.jar",
        None,
    )
    .unwrap();

    assert_eq!(plan.dependents.len(), 0);
    assert_eq!(plan.cascade_files.len(), 0);
    assert_eq!(plan.total, 1);
    assert_eq!(plan.selected_files, vec!["a.jar"]);
    assert!(plan.residual_risks.is_empty());
    assert!(!plan.requires_ack);
}

#[test]
fn test_bridge_companion_protection() {
    let ctx = make_context(Some(ModLoaderType::Forge));
    let report = make_report(&[BRIDGE_COMPANION], vec![], vec![], vec![]);

    // 1. Direct target is Bridge companion
    let err = build_impact_plan(
        &ctx,
        &report,
        ImpactAction::Delete,
        BRIDGE_COMPANION,
        None,
    )
    .unwrap_err();

    assert!(matches!(err, ApiError::Mods(ModsError::BridgeProtected { .. })));

    // 2. Cascade reverse impact hits Bridge companion
    let graph = vec![
        json!({
            "file": "a.jar",
            "is_bridge": false,
            "dependencies": []
        }),
        json!({
            "file": BRIDGE_COMPANION,
            "is_bridge": true,
            "dependencies": [
                {
                    "dependency": "core",
                    "providers": ["a.jar"],
                    "uncertain_providers": []
                }
            ]
        }),
    ];

    let report_bridge = make_report(&["a.jar", BRIDGE_COMPANION], graph, vec![], vec![]);

    let err_cascade = build_impact_plan(
        &ctx,
        &report_bridge,
        ImpactAction::Disable,
        "a.jar",
        None,
    )
    .unwrap_err();

    assert!(matches!(err_cascade, ApiError::Mods(ModsError::BridgeProtected { .. })));
}

#[test]
fn test_disabled_file_deletion_has_no_runtime_impact() {
    let ctx = make_context(Some(ModLoaderType::Fabric));
    let report = make_report(&["old.jar.disabled"], vec![], vec![], vec![]);

    // 1. Deleting already disabled file is valid and has 0 runtime impact
    let plan = build_impact_plan(
        &ctx,
        &report,
        ImpactAction::Delete,
        "old.jar.disabled",
        None,
    )
    .unwrap();

    assert_eq!(plan.dependents.len(), 0);
    assert!(plan.cascade_files.is_empty());
    assert!(plan.residual_risks.is_empty());
    assert!(!plan.requires_ack);
    assert_eq!(plan.total, 1);
    assert_eq!(plan.selected_files, vec!["old.jar.disabled"]);
    assert!(!plan.confirmation_token.is_empty());

    // 2. Disabling already disabled file is rejected
    let err = build_impact_plan(
        &ctx,
        &report,
        ImpactAction::Disable,
        "old.jar.disabled",
        None,
    )
    .unwrap_err();

    assert!(matches!(err, ApiError::Mods(ModsError::AlreadyInState { enabled: false })));
}

#[test]
fn delete_reports_only_dormant_direct_required_matches_without_runtime_consequences() {
    let ctx = make_context(Some(ModLoaderType::Fabric));
    for target in ["provider.jar", "provider.jar.disabled"] {
        let enabled = target == "provider.jar";
        let edge = json!({"kind":"depends", "provider_file":target, "provider_enabled":enabled,
            "status":if enabled { "satisfied" } else { "disabled" }, "provider_version":"1.0"});
        let mut mods = vec![];
        let mut files = vec![target];
        for (file, kind, status, provider) in [
            ("z.jar.disabled", "depends", edge["status"].as_str().unwrap(), target),
            ("a.jar.client-only-disabled", "depends", edge["status"].as_str().unwrap(), target),
            ("enabled.jar", "depends", edge["status"].as_str().unwrap(), target),
            ("optional.jar.disabled", "recommends", edge["status"].as_str().unwrap(), target),
            ("breaks.jar.disabled", "breaks", edge["status"].as_str().unwrap(), target),
            ("unknown.jar.disabled", "depends", "unknown", target),
            ("wrong.jar.disabled", "depends", "version_mismatch", target),
            ("unrelated.jar.disabled", "depends", edge["status"].as_str().unwrap(), "elsewhere.jar"),
        ] {
            files.push(file);
            let mut dep = edge.clone();
            dep["kind"] = json!(kind); dep["status"] = json!(status); dep["provider_file"] = json!(provider);
            mods.push(json!({"file":file, "enabled":false, "dependencies":[dep, dep]}));
        }
        // Self and absent inventory rows never become reverse consumers. A disabled
        // provider is not necessarily a version-compatible provider.
        mods.push(json!({"file":target,"enabled":false,"dependencies":[edge]}));
        mods.push(json!({"file":"absent.jar.disabled","enabled":false,"dependencies":[edge]}));
        if !enabled {
            let mut wrong = edge.clone(); wrong["version_range"] = json!(">=2.0");
            files.push("wrong-range.jar.disabled");
            mods.push(json!({"file":"wrong-range.jar.disabled","enabled":false,"dependencies":[wrong]}));
        }
        let report = make_report(&files, vec![json!({"file":target,"dependencies":[]})], mods,
            vec![json!({"file":"z.jar.disabled","complete":false,"issues":["incomplete"]})]);
        let plan = build_impact_plan(&ctx, &report, ImpactAction::Delete, target, None).unwrap();
        assert_eq!(plan.dormant_required_consumers, ["a.jar.client-only-disabled", "z.jar.disabled"]);
        assert!(plan.dependents.is_empty() && plan.cascade_files.is_empty() && plan.residual_risks.is_empty());
        assert!(!plan.requires_ack);
        assert_eq!(plan.selected_files, [target]);
        if enabled {
            let disable = build_impact_plan(&ctx, &report, ImpactAction::Disable, target, None).unwrap();
            assert!(disable.dormant_required_consumers.is_empty());
            assert!(build_impact_plan(&ctx, &report, ImpactAction::Delete, target,
                Some(&["z.jar.disabled".to_string()])).is_err());
        }
    }
}

#[test]
fn test_user_unselection_generates_residual_risks_and_new_token() {
    let ctx = make_context(Some(ModLoaderType::Forge));
    let graph = vec![
        json!({
            "file": "a.jar",
            "is_bridge": false,
            "dependencies": []
        }),
        json!({
            "file": "b.jar",
            "is_bridge": false,
            "dependencies": [
                {
                    "dependency": "dep_a",
                    "providers": ["a.jar"],
                    "uncertain_providers": []
                }
            ]
        }),
    ];
    let mods = vec![
        json!({ "file": "a.jar", "name": "Mod A" }),
        json!({ "file": "b.jar", "name": "Mod B" }),
    ];
    let report = make_report(&["a.jar", "b.jar"], graph, mods, vec![]);

    // Scenario 1: All selected (default)
    let plan_all = build_impact_plan(
        &ctx,
        &report,
        ImpactAction::Disable,
        "a.jar",
        None,
    )
    .unwrap();

    assert_eq!(plan_all.cascade_files.len(), 1);
    assert_eq!(plan_all.total, 2);
    assert!(plan_all.residual_risks.is_empty());
    assert!(!plan_all.requires_ack);

    // Scenario 2: User explicitly unchecks b.jar
    let plan_unselected = build_impact_plan(
        &ctx,
        &report,
        ImpactAction::Disable,
        "a.jar",
        Some(&[]),
    )
    .unwrap();

    assert_eq!(plan_unselected.cascade_files.len(), 0);
    assert_eq!(plan_unselected.total, 1);
    assert_eq!(plan_unselected.selected_files, vec!["a.jar"]);
    assert_eq!(plan_unselected.residual_risks.len(), 1);
    assert!(plan_unselected.residual_risks[0].contains("b.jar"));
    assert!(plan_unselected.requires_ack);

    // Confirmation token MUST differ between selections!
    assert_ne!(plan_all.confirmation_token, plan_unselected.confirmation_token);
}

#[test]
fn test_uncertain_provider_generates_unknown_and_requires_ack() {
    let ctx = make_context(Some(ModLoaderType::Forge));
    let graph = vec![
        json!({
            "file": "target.jar",
            "is_bridge": false,
            "dependencies": []
        }),
        json!({
            "file": "consumer.jar",
            "is_bridge": false,
            "dependencies": [
                {
                    "dependency": "core_api",
                    "providers": ["target.jar"],
                    "uncertain_providers": ["maybe_alt.jar"]
                }
            ]
        }),
    ];
    let mods = vec![
        json!({ "file": "target.jar", "name": "Target Mod" }),
        json!({ "file": "consumer.jar", "name": "Consumer Mod" }),
    ];
    let report = make_report(&["target.jar", "consumer.jar"], graph, mods, vec![]);

    let plan = build_impact_plan(
        &ctx,
        &report,
        ImpactAction::Disable,
        "target.jar",
        None,
    )
    .unwrap();

    assert_eq!(plan.dependents.len(), 1);
    assert!(!plan.unknown.is_empty());
    assert!(plan.unknown.iter().any(|u| u.contains("版本不确定")));
    assert!(plan.requires_ack);
}

#[test]
fn test_target_parse_error_generates_warning_and_requires_ack() {
    let ctx = make_context(Some(ModLoaderType::Forge));
    let graph = vec![
        json!({
            "file": "broken.jar",
            "is_bridge": false,
            "dependencies": []
        }),
    ];
    let mods = vec![
        json!({ "file": "broken.jar", "name": "Broken Mod" }),
    ];
    let local_facts = vec![
        json!({
            "file": "broken.jar",
            "parse_error": "META-INF/mods.toml is corrupted"
        }),
    ];
    let report = make_report(&["broken.jar"], graph, mods, local_facts);

    let plan = build_impact_plan(
        &ctx,
        &report,
        ImpactAction::Delete,
        "broken.jar",
        None,
    )
    .unwrap();

    assert_eq!(plan.warnings.len(), 1);
    assert!(plan.warnings[0].contains("corrupted"));
    assert!(plan.requires_ack);
}

#[test]
fn test_token_sensitivity_to_options_and_report() {
    let ctx = make_context(Some(ModLoaderType::Forge));
    let graph = vec![
        json!({ "file": "a.jar", "is_bridge": false, "dependencies": [] }),
        json!({ "file": "b.jar", "is_bridge": false, "dependencies": [] }),
    ];
    let mods = vec![
        json!({ "file": "a.jar", "name": "Mod A" }),
        json!({ "file": "b.jar", "name": "Mod B" }),
    ];
    let report1 = make_report(&["a.jar", "b.jar"], graph.clone(), mods.clone(), vec![]);

    let plan_a_dis = build_impact_plan(&ctx, &report1, ImpactAction::Disable, "a.jar", None).unwrap();
    let plan_a_del = build_impact_plan(&ctx, &report1, ImpactAction::Delete, "a.jar", None).unwrap();
    let plan_b_dis = build_impact_plan(&ctx, &report1, ImpactAction::Disable, "b.jar", None).unwrap();

    // Different action -> different token
    assert_ne!(plan_a_dis.confirmation_token, plan_a_del.confirmation_token);
    // Different target -> different token
    assert_ne!(plan_a_dis.confirmation_token, plan_b_dis.confirmation_token);

    // Different revision -> different token
    let mut report2 = report1.clone();
    report2["revision"] = json!("rev_other_999");
    let plan_rev = build_impact_plan(&ctx, &report2, ImpactAction::Disable, "a.jar", None).unwrap();
    assert_ne!(plan_a_dis.confirmation_token, plan_rev.confirmation_token);

    // Different inventory hash (file content changed) -> different token
    let mut report3 = report1.clone();
    report3["files"][0]["sha512"] = json!("sha_changed_hash_here");
    let plan_hash = build_impact_plan(&ctx, &report3, ImpactAction::Disable, "a.jar", None).unwrap();
    assert_ne!(plan_a_dis.confirmation_token, plan_hash.confirmation_token);
}

#[test]
fn test_diagnostic_graph_with_root_manifest_library() {
    use crate::api_mods::operations::ModRecord;
    use crate::api_mods::{FileState, Hashes};
    use crate::modmeta::{ModDependencyRef, ProvidedId};

    let ctx_forge = make_context(Some(ModLoaderType::Forge));
    let ctx_fabric = make_context(Some(ModLoaderType::Fabric));

    // Mod 1: Kotlin runtime library (descriptor MANIFEST.MF, mod_id None, server_provided: ["kotlinforforge"])
    let lib_record = ModRecord {
        file: "kotlin.jar".into(),
        enabled_name: "kotlin.jar".into(),
        path: ctx_forge.dir.join("kotlin.jar"),
        state: FileState::Enabled,
        hashes: Hashes { sha1: "1".into(), sha256: "2".into(), sha512: "3".into(), murmur2: 0 },
        size: 1000,
        modified_ms: 0,
        metadata: ModMetadata {
            descriptor: Some("META-INF/MANIFEST.MF".into()),
            mod_id: None,
            server_provided: Some(vec![ProvidedId {
                id: "kotlinforforge".into(),
                provider_mod_id: "kotlin".into(),
                provider_version: Some("4.0.0".into()),
                depth: 0,
            }]),
            ..Default::default()
        },
        provided: vec![],
        enrichment: Default::default(),
    };

    // Mod 2: Dependent mod relying on "kotlinforforge"
    let dep_record = ModRecord {
        file: "consumer.jar".into(),
        enabled_name: "consumer.jar".into(),
        path: ctx_forge.dir.join("consumer.jar"),
        state: FileState::Enabled,
        hashes: Hashes { sha1: "a".into(), sha256: "b".into(), sha512: "c".into(), murmur2: 0 },
        size: 2000,
        modified_ms: 0,
        metadata: ModMetadata {
            descriptor: Some("META-INF/mods.toml".into()),
            mod_id: Some("consumer".into()),
            server_dependencies: Some(vec![ModDependencyRef {
                mod_id: "kotlinforforge".into(),
                version_range: Some("[4.0.0,)".into()),
            }]),
            ..Default::default()
        },
        provided: vec![],
        enrichment: Default::default(),
    };

    let records = vec![lib_record, dep_record];

    // On Forge: kotlin.jar is recognized as provider!
    let graph_forge = mutations::diagnostic_graph(&ctx_forge, &records).unwrap();
    let consumer_row = graph_forge.as_array().unwrap().iter().find(|r| r["file"] == "consumer.jar").unwrap();
    let dep = &consumer_row["dependencies"][0];
    assert_eq!(dep["dependency"], "kotlinforforge");
    assert_eq!(dep["providers"], json!(["kotlin.jar"]));

    // On Fabric: kotlin.jar is NOT recognized as provider (loader mismatch)!
    let graph_fabric = mutations::diagnostic_graph(&ctx_fabric, &records).unwrap();
    for row in graph_fabric.as_array().unwrap() {
        assert!(row["dependencies"].as_array().unwrap().is_empty());
    }
}

#[test]
fn test_sanitize_icon_url_rewrites_legacy_route() {
    // 1. Legacy /api/mod-assets/key -> /api/instances/inst1/mod-assets/key
    assert_eq!(
        sanitize_icon_url("inst1", Some("/api/mod-assets/hash123.png")),
        Some("/api/instances/inst1/mod-assets/hash123.png".into())
    );
    // 2. Existing /api/instances/inst1/mod-assets/key
    assert_eq!(
        sanitize_icon_url("inst1", Some("/api/instances/other/mod-assets/hash456.png")),
        Some("/api/instances/inst1/mod-assets/hash456.png".into())
    );
    // 3. Path traversal attack rejected
    assert_eq!(
        sanitize_icon_url("inst1", Some("/api/mod-assets/../../etc/passwd")),
        None
    );
    // 4. Empty or None
    assert_eq!(sanitize_icon_url("inst1", None), None);
    assert_eq!(sanitize_icon_url("inst1", Some("")), None);
}

#[test]
fn test_graph_schema_version_mismatch_rejected() {
    let ctx = make_context(Some(ModLoaderType::Forge));
    let mut report = make_report(&["a.jar"], vec![], vec![], vec![]);
    report["graph_schema"] = json!(1); // old schema

    let err = build_impact_plan(&ctx, &report, ImpactAction::Disable, "a.jar", None).unwrap_err();
    assert!(matches!(err, ApiError::App(AppError::Conflict(msg)) if msg.contains("graph_schema")));
}

#[test]
fn test_target_not_in_report_files_rejected() {
    let ctx = make_context(Some(ModLoaderType::Forge));
    let report = make_report(&["other.jar"], vec![], vec![], vec![]);

    let err = build_impact_plan(&ctx, &report, ImpactAction::Disable, "target.jar", None).unwrap_err();
    assert!(matches!(err, ApiError::App(AppError::Conflict(msg)) if msg.contains("不在当前依赖分析清单")));
}

#[test]
fn test_cascade_files_validation_rejects_unrelated_or_duplicates() {
    let ctx = make_context(Some(ModLoaderType::Forge));
    let graph = vec![
        json!({ "file": "a.jar", "is_bridge": false, "dependencies": [] }),
        json!({
            "file": "b.jar",
            "is_bridge": false,
            "dependencies": [{ "dependency": "dep_a", "providers": ["a.jar"], "uncertain_providers": [] }]
        }),
    ];
    let mods = vec![
        json!({ "file": "a.jar", "name": "Mod A" }),
        json!({ "file": "b.jar", "name": "Mod B" }),
        json!({ "file": "unrelated.jar", "name": "Mod Unrelated" }),
    ];
    let report = make_report(&["a.jar", "b.jar", "unrelated.jar"], graph, mods, vec![]);

    // 1. Unrelated file passed in cascade_files
    let err_unrelated = build_impact_plan(
        &ctx,
        &report,
        ImpactAction::Disable,
        "a.jar",
        Some(&["unrelated.jar".into()]),
    )
    .unwrap_err();
    assert!(matches!(err_unrelated, ApiError::App(AppError::Conflict(msg)) if msg.contains("不属于当前目标模组的反向依赖影响范围")));

    // 2. Duplicate file passed in cascade_files
    let err_dup = build_impact_plan(
        &ctx,
        &report,
        ImpactAction::Disable,
        "a.jar",
        Some(&["b.jar".into(), "b.jar".into()]),
    )
    .unwrap_err();
    assert!(matches!(err_dup, ApiError::App(AppError::Conflict(msg)) if msg.contains("重复项")));
}

#[test]
fn test_accurate_residual_risk_reasons_distinguish_retained_vs_removed() {
    let ctx = make_context(Some(ModLoaderType::Forge));
    // A -> B -> C
    let graph = vec![
        json!({ "file": "a.jar", "is_bridge": false, "dependencies": [] }),
        json!({
            "file": "b.jar",
            "is_bridge": false,
            "dependencies": [{ "dependency": "dep_a", "providers": ["a.jar"], "uncertain_providers": [] }]
        }),
        json!({
            "file": "c.jar",
            "is_bridge": false,
            "dependencies": [{ "dependency": "dep_b", "providers": ["b.jar"], "uncertain_providers": [] }]
        }),
    ];
    let mods = vec![
        json!({ "file": "a.jar", "name": "Mod A" }),
        json!({ "file": "b.jar", "name": "Mod B" }),
        json!({ "file": "c.jar", "name": "Mod C" }),
    ];
    let report = make_report(&["a.jar", "b.jar", "c.jar"], graph, mods, vec![]);

    // User unchecks both B and C (neither is disabled/deleted)
    let plan = build_impact_plan(
        &ctx,
        &report,
        ImpactAction::Disable,
        "a.jar",
        Some(&[]),
    )
    .unwrap();

    assert_eq!(plan.residual_risks.len(), 2);
    // B depends on A (which is actually removed) -> provider a.jar 将被停用
    let risk_b = plan.residual_risks.iter().find(|r| r.contains("b.jar")).unwrap();
    assert!(risk_b.contains("a.jar 将被停用"));

    // C depends on B (which is RETAINED, not removed!) -> provider b.jar 虽然被保留但其自身依赖受损
    let risk_c = plan.residual_risks.iter().find(|r| r.contains("c.jar")).unwrap();
    assert!(risk_c.contains("b.jar 虽然被保留但其自身依赖受损"));
    assert!(!risk_c.contains("b.jar 将被停用")); // Must NOT falsely claim b.jar is removed!
}

#[test]
fn test_global_incomplete_local_facts_surfaced_in_unknown() {
    let ctx = make_context(Some(ModLoaderType::Forge));
    let graph = vec![
        json!({ "file": "a.jar", "is_bridge": false, "dependencies": [] }),
    ];
    let mods = vec![
        json!({ "file": "a.jar", "name": "Mod A" }),
        json!({ "file": "other.jar", "name": "Other Mod" }),
    ];
    let local_facts = vec![
        json!({
            "file": "other.jar",
            "complete": false,
            "issues": ["nested jar unreadable"]
        }),
    ];
    let report = make_report(&["a.jar", "other.jar"], graph, mods, local_facts);

    let plan = build_impact_plan(
        &ctx,
        &report,
        ImpactAction::Disable,
        "a.jar",
        None,
    )
    .unwrap();

    assert!(!plan.unknown.is_empty());
    assert!(plan.unknown.iter().any(|u| u.contains("other.jar") && u.contains("nested jar unreadable")));
    assert!(plan.requires_ack);
}
