use super::*;

#[path = "client_tests.rs"]
mod client_tests;

const LOADER: &str = "fabric-resource-loader-v0";
const API: &str = "fabric-api";
const MIN_API: &str = ">=0.92.2+1.20.1";
const NEW: &str = "0.92.12+1.20.1";
const OLD: &str = "0.83.0+1.20.1";

fn provided(id: &str, version: &str, depth: u8) -> modmeta::ProvidedId {
    modmeta::ProvidedId { id: id.into(), provider_mod_id: id.into(), provider_version: Some(version.into()), depth }
}

fn structures() -> Vec<CachedFile> {
    let mut rows = vec![row("letsdo-addon-structures"), row(API), row("coroutil")];
    for (r, v) in rows[1..].iter_mut().zip(["0.11.12+fb82e9d777", "0.11.7+f7923f6d82"]) {
        r.provided.push(provided(LOADER, v, 2));
    }
    rows
}

fn beautify() -> Vec<CachedFile> {
    let mut root = row(API);
    root.metadata.version = Some(NEW.into());
    root.provided[0] = provided(API, NEW, 0);
    let mut old = row("coroutil");
    old.provided.push(provided(API, OLD, 2));
    vec![row("beautify"), root, old]
}

// Replay the legacy on-disk diagnosis; no scanner or platform call may be
// needed to derive the information view. Aggregate and root declarations are
// separate facts, even when their values happen to agree.
fn project(mut rows: Vec<CachedFile>, id: &str, range: &str, mutate: impl FnOnce(&mut Value)) -> Vec<Value> {
    rows[0].metadata.depends.push(modmeta::ModDependencyRef { mod_id: id.into(), version_range: Some(range.into()) });
    for (i, r) in rows.iter_mut().enumerate() {
        r.hashes.sha512 = format!("{i:0128x}");
        r.metadata.descriptor = Some("fabric.mod.json".into());
    }
    let facts: Vec<_> = rows.iter().map(|r| json!({"file":r.file,"complete":true,"metadata":r.metadata,
        "provided":r.provided,"dependencies":r.metadata.depends,"issues":[],"parse_error":null})).collect();
    let manifest: Vec<_> = rows.iter().map(|r| json!({"file":r.file,"sha512":r.hashes.sha512})).collect();
    let mut report = json!({"facts_context":{"loader":"fabric"},"local_facts":facts,"files":manifest});
    mutate(&mut report);
    let mut mods: Vec<_> = rows.iter().map(|r| json!({"file":r.file,"diagnosis":{"dependencies":[]}})).collect();
    mods[0]["diagnosis"]["dependencies"] = json!([{"kind":"depends","mod_id":id,"version_range":range,
        "status":"ambiguous_provider","status_label":"多个文件提供此模组","satisfied":false,"provider_file":null,"provider_version":null}]);
    mods[0]["dependencies"] = mods[0]["diagnosis"]["dependencies"].clone();
    attach(&mut mods, &rows, Some(&report));
    assert_eq!(mods[0]["dependencies"], mods[0]["diagnosis"]["dependencies"], "legacy projections must agree");
    let dep = &mods[0]["diagnosis"]["dependencies"][0];
    assert_eq!(dep["status"], "ambiguous_provider");
    assert_eq!(dep["status_label"], "多个文件提供此模组");
    assert_eq!(dep["satisfied"], false);
    assert!(dep["provider_file"].is_null() && dep["provider_version"].is_null());
    mods
}

fn direct<'a>(mods: &'a [Value], status: &str, id: &str, range: &str) -> &'a Value {
    let rel = &mods[0]["dependency_relations"];
    assert_eq!(rel["outgoing_total"], 1, "{rel}");
    let edge = &rel["outgoing"][0];
    assert_eq!(edge["status"], status);
    assert_ne!(edge["embedded_only"], true, "a root declaration is not a folded nested requirement");
    let local = edge["evidence"].as_array().unwrap().iter().find(|e| e["source"] == "file").unwrap();
    assert_eq!(local["dependency_id"], id);
    assert_eq!(local["version_range"], range);
    assert_eq!(local["status"], status);
    assert_eq!(local["provider_summary"], edge["provider_summary"]);
    assert_eq!(mods[0]["diagnosis"]["dependencies"][0]["display_status"], status);
    edge
}

#[test]
fn identical_provider_inventory_does_not_promote_a_nested_declaration_to_direct() {
    let mut rows = structures();
    let mut indirect = row("indirect");
    indirect.metadata.nested_jars = vec!["child.jar".into()];
    rows.push(indirect);
    let mods = project(rows, LOADER, "*", |r| {
        r["local_facts"][3]["dependencies"] = json!([{"mod_id":LOADER,"version_range":"*"}]);
    });
    direct(&mods, "embedded_providers", LOADER, "*");
    let folded = mods[3]["dependency_relations"]["outgoing"].as_array().unwrap();
    assert_eq!(folded.len(), 2);
    assert!(folded.iter().all(|r| r["embedded_only"] == true && r["status"] == "embedded_requirement" && r["provider_summary"].is_null()));
}

#[test]
fn structures_root_requirement_has_outgoing_only_embedded_provider_inventory() {
    let mods = project(structures(), LOADER, "*", |_| {});
    let edge = direct(&mods, "embedded_providers", LOADER, "*");
    assert!(edge["target_file"].is_null() && edge["target_version"].is_null());
    let summary = &edge["provider_summary"];
    assert_eq!(summary["owner"], LOADER);
    assert_eq!(summary["file_count"], 2);
    assert_eq!(summary["matching_files"], 2);
    assert_eq!(summary["mismatching_files"], 0);
    let examples = summary["examples"].as_array().unwrap();
    for (file, version) in [("fabric-api.jar", "0.11.12+fb82e9d777"), ("coroutil.jar", "0.11.7+f7923f6d82")] {
        assert!(examples.contains(&json!({"file":file,"version":version,"matches":true,"nested":true})));
    }
    for carrier in &mods[1..] { assert_eq!(carrier["dependency_relations"]["incoming_total"], 0); }
}

#[test]
fn beautify_matching_root_and_older_carried_copy_merge_compatible_platform_evidence() {
    let mut rows = beautify();
    rows[0].enrichment.file_metadata = vec![matched(Provider::Modrinth,"consumer","v1",Some("API"))];
    rows[1].enrichment.file_metadata = vec![matched(Provider::Modrinth,"API","v2",None)];
    let mods = project(rows.clone(), API, MIN_API, |_| {});
    let edge = direct(&mods, "root_matches_nested_mismatch", API, MIN_API);
    assert_eq!(edge["target_file"], "fabric-api.jar");
    assert_eq!(edge["version_range"], MIN_API, "the platform project vote has no loader range of its own");
    let summary = &edge["provider_summary"];
    assert_eq!(summary["owner"], API);
    assert_eq!(summary["file_count"], 2);
    assert_eq!(summary["matching_files"], 1);
    assert_eq!(summary["mismatching_files"], 1);
    assert!(summary["examples"].as_array().unwrap().contains(&json!({"file":"coroutil.jar","version":OLD,"matches":false,"nested":true})));
    let evidence = edge["evidence"].as_array().unwrap();
    assert_eq!(evidence.len(), 2);
    assert!(evidence.iter().any(|e| e["source"] == "modrinth" && e["status"] == "satisfied" && e["provider_summary"].is_null()));
    assert_eq!(mods[1]["dependency_relations"]["incoming"], json!([edge]));
    assert_eq!(mods[2]["dependency_relations"]["incoming_total"], 0);

    rows[0].enrichment.file_metadata[0].exact_file.as_mut().unwrap().dependencies.as_mut().unwrap()[0].version_id = Some("different".into());
    let mods = project(rows, API, MIN_API, |_| {});
    let out = mods[0]["dependency_relations"]["outgoing"].as_array().unwrap();
    let conflicting = out.iter().find(|r| r["evidence"].as_array().unwrap().iter().any(|e| e["source"] == "modrinth" && e["status"] == "version_mismatch")).unwrap();
    assert!(matches!(conflicting["status"].as_str(), Some("mixed" | "version_mismatch")), "platform contradiction must stay visible: {conflicting}");
    assert_eq!(mods[2]["dependency_relations"]["incoming_total"], 0);
}

#[test]
fn candidate_summary_requires_one_owner_complete_inventory_and_the_declared_range() {
    for case in ["two roots", "nothing matches", "different ranges", "mixed owners", "unknown version", "missing fact", "stale digest", "incomplete"] {
        let mut rows = beautify();
        if case == "two roots" {
            let mut second = rows[1].clone();
            second.file = "second-api.jar".into(); second.enabled_name = second.file.clone(); rows.push(second);
        }
        if case == "mixed owners" { rows[2].provided[1].provider_mod_id = "other".into(); }
        if case == "unknown version" { rows[2].provided[1].provider_version = None; }
        let range = if case == "nothing matches" { ">=1.0.0" } else { MIN_API };
        let mods = project(rows, API, range, |r| match case {
            "different ranges" => r["local_facts"][0]["dependencies"].as_array_mut().unwrap().push(json!({"mod_id":API, "version_range":">=1.0.0"})),
            "missing fact" => { r["local_facts"].as_array_mut().unwrap().pop(); }
            "stale digest" => r["files"][2]["sha512"] = json!("f".repeat(128)),
            "incomplete" => r["local_facts"][2]["complete"] = json!(false),
            _ => (),
        });
        let dep = &mods[0]["diagnosis"]["dependencies"][0];
        assert!(dep["display_status"].is_null(), "{case}: {dep}");
        let out = mods[0]["dependency_relations"]["outgoing"].as_array().unwrap();
        assert!(out.iter().all(|r| r["provider_summary"].is_null() && r["embedded_only"] != true), "{case}: {out:?}");
        assert!(out.iter().any(|r| r["status"] == "ambiguous_provider"), "{case}: {out:?}");
        if case == "nothing matches" { assert!(out.iter().any(|r| r["status"] == "version_mismatch")); }
    }
}

#[test]
fn client_only_local_ambiguity_does_not_make_a_carrier_a_reverse_dependency() {
    const LIB: &str = "cloth-config";
    const RANGE: &str = ">=11.0.99";
    for explicit in ["none", "file", "platform"] {
        let mut client = row("moreculling");
        client.metadata.environment = Some(modmeta::ModEnvironment::Client);
        let mut root = row(LIB);
        root.metadata.version = Some("11.1.136".into());
        root.provided[0] = provided(LIB, "11.1.136", 0);
        let mut carrier = row("bakery");
        carrier.provided.push(provided(LIB, "11.1.136", 2));
        let mut older = row("wildernature");
        older.provided.push(provided(LIB, "8.2.88", 2));
        match explicit {
            "file" => client.metadata.depends.push(modmeta::ModDependencyRef { mod_id:"bakery".into(), version_range:Some("*".into()) }),
            "platform" => {
                client.enrichment.file_metadata.push(matched(Provider::Modrinth,"Client","v1",Some("Bakery")));
                carrier.enrichment.file_metadata.push(matched(Provider::Modrinth,"Bakery","v2",None));
            }
            _ => (),
        }
        let mods = project(vec![client, root, carrier, older], LIB, RANGE, |r| {
            // The server scanner records the descriptor but skips the client-only root.
            r["local_facts"][0]["provided"] = json!([]);
            r["local_facts"][0]["dependencies"] = json!([]);
        });
        let out = mods[0]["dependency_relations"]["outgoing"].as_array().unwrap();
        assert!(out.iter().flat_map(|r| r["evidence"].as_array().unwrap()).any(|e|
            e["dependency_id"] == LIB && e["status"] == "client_unverified" && e["version_range"] == RANGE));
        assert_eq!(mods[0]["diagnosis"]["dependencies"][0]["display_status"], "client_unverified");
        assert_eq!(mods[0]["dependency_relations"]["client_inventory_complete"], false);
        assert_eq!(mods[3]["dependency_relations"]["incoming_total"], 0, "older nested candidate is not an outer requirement");
        let incoming = &mods[2]["dependency_relations"];
        if explicit == "none" {
            assert_eq!(incoming["incoming_total"], 0, "{incoming}");
        } else {
            assert_eq!(incoming["incoming_total"], 1, "{explicit}: {incoming}");
            let edge = &incoming["incoming"][0];
            assert_eq!(edge["source_file"], "moreculling.jar");
            assert_eq!(edge["target_file"], "bakery.jar");
            let evidence = edge["evidence"].as_array().unwrap();
            assert_eq!(evidence.len(), 1, "do not attribute the library evidence to this genuine outer relationship");
            let (source, id) = if explicit == "file" { ("file", "bakery") } else { ("modrinth", "modrinth:Bakery") };
            assert_eq!(evidence[0]["source"], source);
            assert_eq!(evidence[0]["dependency_id"], id);
            assert_eq!(edge["status"], "satisfied");
        }
    }
}

#[path = "alias_tests.rs"]
mod alias_tests;
