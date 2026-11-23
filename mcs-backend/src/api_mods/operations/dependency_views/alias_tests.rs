use super::*;

// Use unrelated synthetic IDs. The requesting mod itself ships a sentinel;
// it does not therefore bundle the library declared by the root descriptor.
const LIB: &str = "canonical-lib";
fn alias_fixture(primary: bool) -> Vec<CachedFile> {
    let mut rows = vec![row("consumer"), row("other")];
    for (r, owner) in rows.iter_mut().zip(["sentinel-a", "sentinel-b"]) {
        r.metadata.nested_jars = vec!["child.jar".into()];
        let nested = provided(owner, "1.0", 2);
        r.provided.push(nested.clone());
        r.provided.push(modmeta::ProvidedId { id: LIB.into(), ..nested });
    }
    if primary { rows.push(row(LIB)); }
    rows
}

#[test]
fn own_and_external_nested_aliases_are_evidence_not_copies_or_reverse_targets() {
    for primary in [false, true] {
        let mut rows = alias_fixture(primary);
        if primary {
            rows[0].enrichment.file_metadata.push(matched(Provider::Modrinth,"consumer","v1",Some("platform-lib")));
            rows[2].enrichment.file_metadata.push(matched(Provider::Modrinth,"platform-lib","v2",None));
        }
        let mods = project(rows, LIB, ">=1.0", |_| {});
        let status = if primary { "primary_with_aliases" } else { "alias_only_unverified" };
        let edge = direct(&mods, status, LIB, ">=1.0");
        let summary = &edge["alias_summary"];
        assert!(edge["provider_summary"].is_null() && edge["shared_provider"].is_null());
        assert_eq!(summary["primary_id"], LIB);
        assert_eq!(summary["alias_file_count"], 2);
        assert_eq!(summary["examples"], json!([
            {"file":"consumer.jar","owner":"sentinel-a","version":"1.0"},
            {"file":"other.jar","owner":"sentinel-b","version":"1.0"}]));
        let local = edge["evidence"].as_array().unwrap().iter().find(|e| e["source"] == "file").unwrap();
        assert_eq!(local["alias_summary"], *summary);
        assert_eq!(mods[1]["dependency_relations"]["incoming_total"], 0);
        if primary {
            assert_eq!(summary["primary_file"], "canonical-lib.jar");
            assert_eq!(summary["primary_version"], "1.0");
            assert_eq!(edge["target_file"], summary["primary_file"]);
            assert_eq!(edge["evidence"].as_array().unwrap().len(), 2);
            assert_eq!(mods[2]["dependency_relations"]["incoming"], json!([edge]));
        } else {
            assert!(edge["target_file"].is_null() && summary.get("primary_file").is_none());
        }
    }
}

#[test]
fn alias_projection_preserves_mismatch_unknown_competing_root_and_incomplete_evidence() {
    for case in ["root mismatch", "alias mismatch", "unknown alias version", "incomplete", "two roots", "orphan alias", "unsupported range", "nested primary"] {
        let mut rows = alias_fixture(true);
        if case == "two roots" {
            let mut other = row(LIB); other.file = "other-primary.jar".into(); rows.push(other);
        }
        if case == "root mismatch" {
            rows[2].metadata.version = Some("0.5".into());
            rows[2].provided[0].provider_version = Some("0.5".into());
        }
        if case == "alias mismatch" {
            for p in &mut rows[1].provided[1..] { p.provider_version = Some("0.5".into()); }
        }
        if case == "nested primary" {
            rows.pop(); rows[1].provided.push(provided(LIB, "1.0", 2));
        }
        if case == "unknown alias version" { rows[0].provided[2].provider_version = None; }
        if case == "orphan alias" { rows[0].provided.remove(1); }
        let range = match case { "root mismatch" | "alias mismatch" => ">=1.0", "unsupported range" => "banana ^?", _ => "*" };
        let mods = project(rows, LIB, range, |r| {
            if case == "incomplete" { r["local_facts"][0]["complete"] = json!(false); }
        });
        assert!(mods[0]["dependencies"][0]["display_status"].is_null(), "{case}");
        let out = mods[0]["dependency_relations"]["outgoing"].as_array().unwrap();
        assert!(out.iter().all(|edge| edge["alias_summary"].is_null()), "{case}");
        if case.ends_with("mismatch") { assert!(out.iter().any(|e| e["status"] == "version_mismatch")); }
    }
}

#[test]
fn colliding_root_and_nested_aliases_do_not_identify_the_library_or_its_carriers() {
    for mismatch in [false, true] {
        let mut rows = alias_fixture(false);
        let mut root_alias = row("another-owner");
        root_alias.provided.push(modmeta::ProvidedId { id: LIB.into(), depth: 1, ..root_alias.provided[0].clone() });
        rows.push(root_alias);
        // Preserve a real, unrelated outer-file relationship to the alias carrier.
        rows[0].metadata.depends.push(modmeta::ModDependencyRef { mod_id: "other".into(), version_range: Some("*".into()) });
        if mismatch {
            for p in &mut rows[1].provided[1..] { p.provider_version = Some("0.5".into()); }
        }
        let mods = project(rows, LIB, ">=1.0", |_| {});
        let out = mods[0]["dependency_relations"]["outgoing"].as_array().unwrap();
        if mismatch {
            assert!(out.iter().flat_map(|r|r["evidence"].as_array().unwrap()).any(|e| e["dependency_id"] == LIB && e["status"] == "version_mismatch"));
            assert!(mods[0]["dependencies"][0]["display_status"].is_null());
        } else {
            let aliases = out.iter().find(|r| r["dependency_id"] == LIB).unwrap();
            assert_eq!(aliases["status"], "alias_only_unverified");
            assert!(aliases["target_file"].is_null() && aliases["alias_summary"]["primary_file"].is_null());
            assert_eq!(aliases["alias_summary"]["alias_file_count"], 3);
            assert!(aliases["alias_summary"]["examples"].as_array().unwrap().contains(&json!({"file":"another-owner.jar","owner":"another-owner","version":"1.0"})));
            assert_eq!(mods[0]["dependencies"][0]["display_status"], "alias_only_unverified");
        }
        let incoming = mods[1]["dependency_relations"]["incoming"].as_array().unwrap();
        assert_eq!(incoming.len(), 1);
        assert_eq!(incoming[0]["status"], "satisfied");
        assert_eq!(incoming[0]["evidence"].as_array().unwrap().len(), 1);
        assert_eq!(incoming[0]["dependency_id"], "other");
    }
}

#[test]
fn client_scope_survives_on_local_evidence_only_when_grouped_with_platform() {
    let target = Target { file: "renderer.jar".into(), version: Some("1.0".into()), enabled: true };
    let edge = |source, id| relation("client.jar", Some(&target), id, source, "required", None, modmeta::RangeMatch::Match);
    let mut local = edge("file", "renderer"); local["verification_scope"] = json!("client_files");
    let rows = grouping::group(&[edge("modrinth", "modrinth:project"), local], &mut false, usize::MAX);
    assert_eq!(rows.len(), 1);
    let evidence = rows[0]["evidence"].as_array().unwrap();
    assert_eq!(evidence.len(), 2);
    assert!(evidence[0].get("verification_scope").is_none());
    assert_eq!(evidence[1]["verification_scope"], "client_files");
}
