//! Explicit exact-file API fixtures. No Jar descriptor is used to invent platform facts.
use super::*;

struct PlatformTransport { versions: BTreeMap<String, Value> }

#[async_trait]
impl HttpTransport for PlatformTransport {
    async fn post_json(&self, url: &str, _: &[(String, String)], body: &Value) -> Result<HttpResponse, TransportError> {
        let value = if url.ends_with("/version_files") {
            let rows: serde_json::Map<String, Value> = body["hashes"].as_array().into_iter().flatten()
                .filter_map(Value::as_str).filter_map(|hash| self.versions.get(hash).map(|v| (hash.to_owned(), v.clone()))).collect();
            Value::Object(rows)
        } else if url.ends_with("/fingerprints/432") { json!({"data":{"exactMatches":[]}}) }
        else { return Err(TransportError::Network("unexpected fixture POST".into())); };
        Ok(HttpResponse { status: 200, headers: vec![], body: serde_json::to_vec(&value).unwrap() })
    }
    async fn get(&self, url: &str, _: &[(String, String)], _: u64) -> Result<HttpResponse, TransportError> {
        let Some((_, id)) = url.rsplit_once("/project/") else {
            return Err(TransportError::Network("unexpected fixture GET".into()));
        };
        Ok(HttpResponse { status: 200, headers: vec![], body: serde_json::to_vec(&json!({"id":id,"title":id})).unwrap() })
    }
}

/// Call before the first sync. Every current physical file gets explicitly empty
/// dependencies unless overridden. Overrides are API fields, not descriptor fields.
pub(in crate::api_mods) async fn install_platform_transport(app: &Arc<Application>, ctx: &ModsContext, overrides: Value) {
    let mut versions = BTreeMap::new();
    for file in physical_names(&ctx.mods_dir()).unwrap() {
        let path = ctx.mods_dir().join(&file);
        let hashes = hash_file(&path).unwrap();
        let (enabled, _) = split_state(&file).unwrap();
        let project = enabled.trim_end_matches(".jar");
        let mut version = json!({"id":format!("{project}-v1"),"project_id":project,
            "version_number":"1", "game_versions":[ctx.mc_version],"loaders":["fabric"],
            "environment":"client_and_server","dependencies":[],
            "files":[{"hashes":{"sha1":hashes.sha1,"sha512":hashes.sha512},"size":path.metadata().unwrap().len()}]});
        if let Some(fields) = overrides.get(&file).and_then(Value::as_object) {
            for (key, value) in fields { version[key] = value.clone(); }
        }
        versions.insert(hashes.sha1, version.clone());
        versions.insert(hashes.sha512, version);
    }
    let native = &app.mod_operations().native;
    let old = native.cache(ctx, true).await.unwrap().unwrap();
    let mut config = EnrichmentConfig::new(old.directory.path());
    config.cache_dir = old.directory.path().join("platform-fixture-cache");
    config.assets_dir = old.directory.path().join("assets");
    config.max_retries = 0;
    let enrichment = Arc::new(EnrichmentService::new(config).unwrap()
        .with_transport(Arc::new(PlatformTransport { versions })).with_api_keys(old.keys.clone()));
    native.handles.lock().await.insert(ctx.id.clone(), Arc::new(Cache {
        scanner: old.scanner.clone(), enrichment, keys: old.keys.clone(), directory: old.directory.clone(),
    }));
}

#[tokio::test]
async fn diagnosis_from_mixed_provider_cache_persists_only_modrinth_relations() {
    use crate::mod_enrichment::ProviderMatch;
    use crate::mod_platform::{DependencyKind, ExactFileMetadata, PlatformDependency};
    let (base, app, _temp, _transport, ctx) = fixture().await;
    add_jar(&ctx, "legacy.jar", br#"{"schemaVersion":1,"id":"legacy","version":"1"}"#, None);
    install_platform_transport(&app, &ctx, json!({
        "plain.jar":{"dependencies":[{"project_id":"unmatched","dependency_type":"incompatible"}]}
    })).await;
    app.request_mod_operation("inst", Kind::Sync, "test").await.unwrap(); idle(&app).await;
    let ops = app.mod_operations();
    let rows = ops.native.records(&ctx).await.unwrap();
    // Simulate retained exact CF metadata from a prior sync without changing any Jar bytes.
    let db = rusqlite::Connection::open(ctx.dir.join(".mcs/mod-metadata/index.sqlite3")).unwrap();
    for mut row in rows.into_iter().filter(|r| r.file == "plain.jar" || r.file == "legacy.jar") {
        if row.file == "legacy.jar" { row.enrichment.file_metadata.clear(); }
        row.enrichment.file_metadata.push(ProviderMatch {
            provider: EnrichProvider::CurseForge, project_id: "100".into(), file_id: Some("101".into()),
            exact_file: Some(ExactFileMetadata { sha512: Some(row.hashes.sha512.clone()), size: Some(row.size),
                dependencies: Some(vec![PlatformDependency { project_id: Some("42".into()), version_id: None, kind: DependencyKind::Required }]),
                ..Default::default() }), ..Default::default()
        });
        if row.file == "legacy.jar" {
            // Stale display preference is not an association. An explicit MR
            // request cannot use the exact CF project, even for a numeric MR ID.
            assert_eq!(description_project(&row, None).unwrap(), (EnrichProvider::CurseForge, "100"));
            assert!(description_project(&row, Some("modrinth")).is_err());
            let mut ambiguous = row.clone();
            ambiguous.enrichment.file_metadata.push(ProviderMatch {
                project_id: "200".into(), ..row.enrichment.file_metadata[0].clone()
            });
            assert!(description_project(&ambiguous, Some("curseforge")).is_err());
        }
        assert_eq!(db.execute("UPDATE mod_file SET enrichment_json=?1 WHERE instance_id=?2 AND path=?3",
            rusqlite::params![serde_json::to_string(&row.enrichment).unwrap(), ctx.id, row.file]).unwrap(), 1);
    }
    drop(db);
    ops.tasks.prepare_scan("inst", "test", false).unwrap(); idle(&app).await;
    let body = info(&base).await;
    let report = &body["diagnostic"];
    assert_eq!(report["graph_schema"], 4);
    assert_eq!(report["platform_dependencies_complete"], false);
    assert!(!report["disable_graph"].to_string().contains("curseforge:"));
    for (file, provider) in [("plain.jar", json!("modrinth")), ("legacy.jar", Value::Null)] {
        let saved = report["mods"].as_array().unwrap().iter().find(|m| m["file"] == file).unwrap();
        let visible = body["mods"].as_array().unwrap().iter().find(|m| m["file"] == file).unwrap();
        let platform = &saved["metadata_assessment"]["platform"];
        assert_eq!(platform["dependency_provider"], provider);
        assert_eq!(platform["dependencies_complete"], file == "plain.jar");
        assert!(!saved["dependencies"].to_string().contains("curseforge:"));
        let rel = &visible["dependency_relations"];
        assert_eq!(rel["partial"], true);
        if file == "legacy.jar" {
            assert_eq!(saved["dependencies"], json!([]));
            assert_eq!(rel["outgoing_partial"], true);
            assert_eq!(rel["outgoing_total"], 0);
        } else {
            assert_eq!(saved["dependencies"][0]["status"], "no_problem");
            assert_eq!(rel["outgoing_total"], 1);
            assert_eq!(rel["outgoing"][0]["source"], "modrinth");
            assert_eq!(rel["outgoing"][0]["status"], "no_problem");
        }
    }
    app.shutdown().await.unwrap();
}
