use super::*;

// Legacy metadata shape: measured aggregate requirements and root depends, no
// exact nested declarer. No archive names or live scans are used to establish origin.
fn projection(case: &str, per_direction: usize) -> Vec<Value> {
    let mut rows = vec![row("consumer"), row("api"), row("carrier")];
    let req = |id: &str, range: &str| modmeta::ModDependencyRef { mod_id: id.into(), version_range: Some(range.into()) };
    rows[0].metadata.nested_jars = vec!["internal.jar".into()];
    rows[0].metadata.depends.push(req("api", "*"));
    let direct = matches!(case, "direct" | "bundled");
    if direct { rows[0].metadata.depends.push(req("lib", ">=1")); }
    for i in 1..=2 {
        rows[i].provided.push(modmeta::ProvidedId { id: "lib".into(), provider_mod_id: if case == "wrong owner" && i == 2 { "other" } else { "lib" }.into(),
            provider_version: if case == "unversioned" && i == 2 { None } else { Some(if case == "mismatch" && i == 2 { "0.1" } else { "1.2" }.into()) }, depth: 2 });
    }
    if case == "bundled" { let p = rows[1].provided[1].clone(); rows[0].provided.push(p); }
    if case == "disabled" { rows[2].file = "carrier.jar.disabled".into(); rows[2].enabled = false; }
    if case == "conflict" { rows[0].metadata.breaks.push(req("lib", "*")); }
    if case == "other conflict" { rows[2].metadata.breaks.push(req("lib", "*")); }
    if case == "platform" {
        rows[0].enrichment.file_metadata = vec![matched(Provider::Modrinth, "c", "v", Some("api-project"))];
        rows[1].enrichment.file_metadata = vec![matched(Provider::Modrinth, "api-project", "v2", None)];
    }
    for r in &mut rows { r.hashes.sha512 = "a".repeat(128); r.metadata.descriptor = Some("fabric.mod.json".into()); }
    let mut facts: Vec<_> = rows.iter().map(|r| json!({"file":r.file,"complete":true,"provided":r.provided,"issues":[],"parse_error":null,
        "metadata":r.metadata,"dependencies":r.metadata.depends})).collect();
    facts[0]["dependencies"].as_array_mut().unwrap().push(json!(req("lib", ">=1.1")));
    if case == "bad range" { facts[0]["dependencies"].as_array_mut().unwrap().push(json!(req("lib", ">=3"))); }
    if case == "absent root" { facts[0]["metadata"].as_object_mut().unwrap().remove("depends"); }
    if case == "issue" { facts[1]["issues"] = json!(["nested read failed"]); }
    if case == "incomplete" { facts[2]["complete"] = json!(false); }
    if case == "new" || case == "reported unknown" {
        facts[0]["metadata"]["nested_dependency_declarers"] = json!([{"mod_id":"lib","version_range":">=1.1","declarer_mod_id":"measured_child"}]);
    }
    let report = json!({"facts_context":{"loader":"fabric"},"files":rows.iter().map(|r|json!({"file":r.file,"sha512":r.hashes.sha512})).collect::<Vec<_>>(),"local_facts":facts});
    let mut mods:Vec<_> = rows.iter().map(|r| json!({"file":r.file,"diagnosis":{"dependencies":[]}})).collect();
    if case == "reported unknown" || case == "bundled" {
        mods[0]["diagnosis"]["dependencies"] = json!([{"kind":"depends","mod_id":"lib","version_range":if direct { ">=1" } else { ">=1.1" },
            "status":if direct { "ambiguous_provider" } else { "unknown" }, "satisfied":false}]);
    }
    let mut settings = RelationSettings { per_direction, ..Default::default() };
    if case == "low work" { settings.max_work = 25; }
    if case == "low edges" { settings.max_edges = 1; }
    super::super::attach(&mut mods, &rows, Some(&report), settings);
    mods
}

#[test]
fn legacy_nested_only_rows_partition_before_grouping_and_pagination() {
    for case in ["legacy", "new", "platform"] {
        let mods = projection(case, 100);
        let out = mods[0]["dependency_relations"]["outgoing"].as_array().unwrap();
        let visible: Vec<_> = out.iter().filter(|e| e["embedded_only"] != true).collect();
        assert_eq!(visible.len(), 1, "{case}");
        assert_eq!(visible[0]["target_file"], "api.jar");
        assert_eq!(visible[0]["evidence"].as_array().unwrap().len(), if case == "platform" { 2 } else { 1 });
        let nested: Vec<_> = out.iter().filter(|e| e["embedded_only"] == true).collect();
        assert_eq!(nested.len(), 2, "keep both measured carriers");
        for e in nested {
            assert_eq!(e["status"], "embedded_requirement");
            assert_eq!(e["evidence"][0]["status"], "embedded_requirement");
            assert_eq!(e["declared_by"], e["evidence"][0]["declared_by"]);
            assert_eq!(e["evidence"][0]["declared_by"], if case == "new" { json!(["measured_child"]) } else { Value::Null });
        }
        let capped = projection(case, 1);
        let rel = &capped[0]["dependency_relations"];
        assert_eq!(rel["outgoing_partial"], true); assert_eq!(rel["outgoing_total"], 3);
        assert_eq!(rel["outgoing"][0], *visible[0]);
    }
}

#[test]
fn true_errors_unknown_evidence_and_root_declarations_never_fold() {
    for case in ["incomplete", "issue", "absent root", "disabled", "wrong owner", "unversioned", "bad range", "mismatch", "conflict", "other conflict", "direct", "reported unknown"] {
        let mods = projection(case, 100);
        let out = mods[0]["dependency_relations"]["outgoing"].as_array().unwrap();
        assert!(out.iter().all(|e| e["embedded_only"] != true), "{case}: {out:?}");
        assert!(out.iter().any(|e| e["evidence"].as_array().unwrap().iter().any(|v| v["dependency_id"] == "lib")));
        if case == "reported unknown" {
            assert!(out.iter().any(|e| e["status"] == "unknown" && e["evidence"][0]["declared_by"] == json!(["measured_child"])));
        }
    }
}

#[test]
fn incomplete_work_or_edge_prefix_is_not_a_fold_proof() {
    for case in ["low work", "low edges"] {
        let mods = projection(case, 100);
        assert_eq!(mods[0]["dependency_relations"]["outgoing_partial"], true);
        assert!(!mods[0]["dependency_relations"]["outgoing"].to_string().contains("embedded_only"));
    }
}

#[test]
fn direct_all_nested_sources_report_current_archive_not_a_runtime_winner() {
    let mods = projection("bundled", 100);
    let dep = &mods[0]["diagnosis"]["dependencies"][0];
    assert_eq!(dep["status"], "ambiguous_provider"); assert_eq!(dep["satisfied"], false);
    assert_eq!(dep["display_status"], "bundled_provider");
    let out = mods[0]["dependency_relations"]["outgoing"].as_array().unwrap();
    let lib: Vec<_> = out.iter().filter(|e| e["dependency_id"] == "lib").collect();
    assert_eq!(lib.len(), 1); assert_ne!(lib[0]["embedded_only"], true);
    assert_eq!(lib[0]["target_file"], "consumer.jar"); assert_eq!(lib[0]["provided_in_source"], true);
    assert_eq!(lib[0]["target_version"], "1.2"); assert_eq!(lib[0]["status"], "bundled_provider");
    assert_eq!(mods[0]["dependency_relations"]["incoming_total"], 0);
}
