use super::*;

fn fixture() -> (Vec<CachedFile>, Vec<Value>, Value) {
    let mut rows = vec![row("indium"), row("sodium"), row("bundle"), row("older"), row("absent"), row("disabled")];
    for (i, r) in rows.iter_mut().enumerate() {
        r.hashes.sha512 = format!("{i:0128x}");
        r.metadata.descriptor = Some("fabric.mod.json".into());
    }
    rows[0].metadata.environment = Some(modmeta::ModEnvironment::Client);
    rows[1].metadata.environment = Some(modmeta::ModEnvironment::Client);
    rows[4].metadata.environment = Some(modmeta::ModEnvironment::Server);
    rows[5].file.push_str(".disabled");
    rows[5].enabled = false;
    let dep = |id: &str, r: &str| modmeta::ModDependencyRef { mod_id: id.into(), version_range: Some(r.into()) };
    rows[0].metadata.depends = vec![
        dep("sodium", "~0.5.11"),
        dep("renderer", ">=3.2.0"),
        dep("resources", ">=0.4.0"),
        dep("absent", "*"),
        dep("disabled", "*"),
        dep("wrong", ">=3"),
        dep("java", ">=17"),
        dep("minecraft", "1.20.1"),
        dep("fabricloader", ">=0.8"),
    ];
    rows[1].metadata.version = Some("0.5.13".into());
    rows[0].metadata.breaks = vec![dep("renderer", "<3.2.0")];
    let manifest: Vec<_> = rows.iter().map(|r| json!({"file":r.file,"sha512":r.hashes.sha512})).collect();
    let mut facts:Vec<_>=rows.iter().map(|r|json!({"file":r.file,"complete":true,"parse_error":null,"issues":[],"provided":[],"dependencies":[],"metadata":r.metadata})).collect();
    for (i, r) in rows.iter().enumerate() {
        let mut ids = if i == 4 {
            vec![]
        } else {
            vec![provided(r.metadata.mod_id.as_deref().unwrap(), r.metadata.version.as_deref().unwrap(), 0)]
        };
        if i == 2 || i == 3 {
            ids.extend([
                provided("renderer", if i == 2 { "3.2.2" } else { "3.0.1" }, 2),
                provided("resources", "0.11.7", 2),
                provided("wrong", "1.0.0", 2),
            ]);
        }
        facts[i]["metadata"]["client_provider_inventory"] = json!({"complete":true,"provided":ids});
    }
    let mut mods: Vec<_> = rows.iter().map(|r| json!({"file":r.file})).collect();
    let deps:Vec<_>=rows[0].metadata.depends.iter().map(|d|json!({"kind":"depends","mod_id":d.mod_id,"version_range":d.version_range,"status":"missing","satisfied":false})).collect();
    mods[0]["diagnosis"] = json!({"dependencies":deps});
    mods[0]["dependencies"] = json!(deps);
    (
        rows,
        mods,
        json!({"files":manifest,"facts_context":{"loader":"fabric","mc_version":"1.20.1"},"local_facts":facts}),
    )
}
fn get<'a>(m: &'a Value, id: &str, k: &str) -> &'a Value {
    m["dependency_relations"]["outgoing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["dependency_id"] == id && e["kind"] == k)
        .unwrap()
}
#[test]
fn measured_client_candidates_include_client_roots_and_nested_versions_not_server_only_roots() {
    let (rows, mut mods, report) = fixture();
    attach(&mut mods, &rows, Some(&report));
    let rel = &mods[0]["dependency_relations"];
    assert_eq!(rel["verification_scope"], "client_files");
    assert_eq!(rel["client_inventory_complete"], true);
    for (id, status) in [
        ("sodium", "satisfied"),
        ("renderer", "client_candidates_mixed"),
        ("resources", "embedded_providers"),
        ("absent", "missing"),
        ("disabled", "client_unverified"),
        ("wrong", "version_mismatch"),
        ("minecraft", "satisfied"),
        ("fabricloader", "client_unverified"),
        ("java", "client_unverified"),
    ] {
        assert_eq!(get(&mods[0], id, "required")["status"], status, "{id}");
        let dep = mods[0]["dependencies"].as_array().unwrap().iter().find(|d| d["mod_id"] == id).unwrap();
        assert_eq!(dep["status"], "missing");
        assert_eq!(dep["display_status"], status);
    }
    assert_eq!(mods[0]["dependencies"], mods[0]["diagnosis"]["dependencies"]);
    let renderer = get(&mods[0], "renderer", "required");
    assert_eq!(renderer["provider_summary"]["matching_files"], 1);
    assert_eq!(renderer["provider_summary"]["mismatching_files"], 1);
    assert_eq!(get(&mods[0], "renderer", "incompatible")["status"], "conflict");
    assert_eq!(mods[1]["dependency_relations"]["incoming_total"], 1);
    for m in &mods[2..] {
        assert_eq!(m["dependency_relations"]["incoming_total"], 0);
    }
}
#[test]
fn missing_fact_stale_digest_and_work_limits_never_expose_server_verdicts_as_client_findings() {
    for case in ["legacy", "stale", "incomplete", "work", "bytes"] {
        let (rows, mut mods, mut report) = fixture();
        let mut settings = RelationSettings::default();
        match case {
            "legacy" => {
                for f in report["local_facts"].as_array_mut().unwrap() {
                    f["metadata"].as_object_mut().unwrap().remove("client_provider_inventory");
                }
            }
            "stale" => report["files"][2]["sha512"] = json!("f".repeat(128)),
            "incomplete" => {
                report["local_facts"][2]["metadata"]["client_provider_inventory"]["complete"] = json!(false)
            }
            "work" => settings.max_work = 1,
            _ => settings.max_bytes = 1,
        }
        super::super::super::attach(&mut mods, &rows, Some(&report), settings);
        let m = &mods[0];
        let raw = m["dependencies"].as_array().unwrap();
        assert_eq!(m["dependencies"], m["diagnosis"]["dependencies"]);
        assert!(raw.iter().all(|d| d["status"] == "missing"
            && d["verification_scope"] == "client_files"
            && d["display_status"].is_string()));
        if case == "bytes" {
            assert_eq!(raw[1]["display_status"], "client_candidates_mixed");
        } else {
            assert_eq!(raw[3]["display_status"], "client_unverified");
            assert_ne!(raw[1]["display_status"], "version_mismatch");
        }
        if case == "legacy" {
            assert_eq!(raw[0]["display_status"], "satisfied");
            assert_eq!(raw[1]["display_status"], "client_unverified");
        }
    }
}
