//! Regression coverage for review findings; all upstreams and secrets are fixtures.
use super::*;
use axum::routing::get;
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn malformed_success_is_not_cached_and_license_failure_is_visible() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let app = axum::Router::new()
        .route("/tag/category", get(|| async { Json(json!([])) }))
        .route("/tag/game_version", get(|| async { Json(json!([])) }))
        .route("/tag/license", get(move || {
            let count = count.clone();
            async move {
                if count.fetch_add(1, Ordering::SeqCst) == 0 {
                    Json(json!({}))
                } else {
                    Json(json!([{"short":"MIT","name":"MIT License"}]))
                }
            }
        }));
    let (catalog, server) = mock_catalog(app).await;
    let first = catalog.filters(Provider::Mr).await.unwrap();
    assert_eq!(first["dictionary_errors"][0]["field"], "licenses");
    let second = catalog.filters(Provider::Mr).await.unwrap();
    assert_eq!(second["licenses"][0]["id"], "MIT");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn cf_dictionary_version_string_projection_and_basic_search_independence() {
    let app = axum::Router::new()
        .route("/categories", get(|| async { StatusCode::BAD_GATEWAY }))
        .route("/minecraft/version", get(|| async {
            Json(json!({"data":[{
                "versionString":"26.3", "gameVersionId":999,
                "gameVersionTypeId":777, "approved":true,
                "jarDownloadUrl":"https://example.invalid/never-return.jar",
                "jsonDownloadUrl":"https://example.invalid/never-return.json"
            }]}))
        }))
        .route("/mods/search", get(|| async {
            Json(json!({"data":[],"pagination":{"totalCount":0}}))
        }));
    let (catalog, server) = mock_catalog(app).await;
    let basic = catalog.search(q("curseforge", &[])).await.unwrap();
    assert_eq!(basic["pagination"]["total"], 0);
    let filters = catalog.filters(Provider::Cf).await.unwrap();
    assert_eq!(filters["game_versions"], json!([{"id":"26.3","name":"26.3"}]));
    assert!(!filters.to_string().contains("never-return"));
    assert_eq!(filters["dictionary_errors"][0]["field"], "categories");
    server.abort();
}

#[tokio::test]
async fn cache_stores_exact_bytes_and_rejects_wrong_project_before_admission() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let app = axum::Router::new().route("/project/Abcd1234", get(move || {
        let count = count.clone();
        async move {
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                Json(json!({"id":"Other123","project_type":"mod"}))
            } else {
                Json(json!({"id":"Abcd1234","project_type":"mod"}))
            }
        }
    }));
    let (catalog, server) = mock_catalog(app).await;
    assert!(catalog.detail(Provider::Mr, "Abcd1234").await.is_err());
    assert!(catalog.memory.lock().unwrap().cache.is_empty());
    assert!(catalog.detail(Provider::Mr, "Abcd1234").await.is_ok());
    let memory = catalog.memory.lock().unwrap();
    let entry = memory.cache.values().next().unwrap();
    let parsed: Value = serde_json::from_slice(&entry.bytes).unwrap();
    assert_eq!(parsed["id"], "Abcd1234");
    assert_eq!(entry.bytes.len(), json!({"id":"Abcd1234","project_type":"mod"}).to_string().len());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    drop(memory);
    server.abort();
}

#[tokio::test]
async fn mr_budget_has_more_uses_accessible_matches_not_scanned_rows() {
    let rows: Vec<_> = (0..5001).map(|index| json!({
        "id":format!("v{index}"), "project_id":"Abcd1234",
        "game_versions":[if index == 0 {"1.20.1"} else {"1.21.1"}], "loaders":["fabric"]
    })).collect();
    let app = axum::Router::new()
        .route("/project/Abcd1234", get(|| async {
            Json(json!({"id":"Abcd1234","project_type":"mod"}))
        }))
        .route("/project/Abcd1234/version", get(move || {
            let rows = rows.clone();
            async move { Json(json!(rows)) }
        }));
    let (catalog, server) = mock_catalog(app).await;
    let params = [("game_version".into(), "1.20.1".into()), ("limit".into(), "1".into())]
        .into_iter().collect();
    let result = catalog.versions(Provider::Mr, "Abcd1234", params).await.unwrap();
    assert_eq!(result["versions"].as_array().unwrap().len(), 1);
    assert_eq!(result["truncated"], true);
    assert!(result["pagination"]["total"].is_null());
    assert_eq!(result["pagination"]["has_more"], false);
    server.abort();
}

#[tokio::test]
async fn cf_exact_result_window_count_is_possibly_truncated() {
    let app = axum::Router::new()
        .route("/mods/12", get(|| async {
            Json(json!({"data":{"id":12,"gameId":432,"classId":6}}))
        }))
        .route("/mods/12/files", get(|| async {
            Json(json!({"data":[{"id":13,"modId":12,"gameVersions":["1.20.1","Fabric"]}],
                "pagination":{"totalCount":10000}}))
        }));
    let (catalog, server) = mock_catalog(app).await;
    let result = catalog.versions(Provider::Cf, "12", BTreeMap::new()).await.unwrap();
    assert_eq!(result["truncated"], true);
    server.abort();
}

#[tokio::test]
async fn cancelled_queue_waiters_release_capacity_and_secrets_keep_priority() {
    use crate::config::ConfigurableComponent;
    let store = Arc::new(crate::config::InMemoryConfigStore::new());
    store.register_schema("fetcher", crate::fetcher::schema::ArtifactFetcherConfigDef.config_schema())
        .await.unwrap();
    store.set("fetcher", "catalog_http_concurrency", ConfigValue::Integer(1)).await.unwrap();
    let catalog = Catalog::with_secret_store(store.clone(), Arc::new(TestSecrets(Some("fixture-fallback"))));
    assert_eq!(catalog.key().await.as_deref(), Some("fixture-fallback"));
    store.set("fetcher", "curseforge_api_key", ConfigValue::String("fixture-store".into())).await.unwrap();
    assert_eq!(catalog.key().await.as_deref(), Some("fixture-store"));
    let active = catalog.permit().await.unwrap();
    let waiting = catalog.clone();
    let task = tokio::spawn(async move { waiting.permit().await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(catalog.waiting.available_permits(), WAIT_QUEUE_CAPACITY - 1);
    task.abort();
    assert!(task.await.is_err());
    assert_eq!(catalog.waiting.available_permits(), WAIT_QUEUE_CAPACITY);
    drop(active);
    assert_eq!(catalog.active.load(Ordering::SeqCst), 0);
}

#[test]
fn official_disclosures_and_provider_loader_options_agree() {
    for (disclosure, _) in DISCLOSURES {
        assert!(Search::parse(&q("modrinth", &[("disclosures", &json!([disclosure]).to_string())])).is_ok());
    }
    assert!(Search::parse(&q("modrinth", &[("disclosures", "[\"unlisted_disclosure\"]")])).is_err());
    assert!(Search::parse(&q("modrinth", &[("loader", "cauldron")])).is_err());
    assert!(Search::parse(&q("curseforge", &[("game_version", "1.7.10"), ("loader", "cauldron")])).is_ok());
}

#[tokio::test]
async fn dependency_detail_resolves_mr_version_only_without_list_n_plus_one() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let root = json!({"id":"RootVer","project_id":"Root","game_versions":[],"loaders":[],
        "dependencies":[
            {"project_id":null,"version_id":"DepVer","dependency_type":"required"},
            {"project_id":"Dep","version_id":"WrongVer","dependency_type":"optional"},
            {"project_id":"Missing","dependency_type":"required"},
            {"project_id":null,"version_id":"BadVer","dependency_type":"required"},
            {"file_name":"bundled.jar","dependency_type":"embedded"},
            {"project_id":null,"version_id":"DepVer","dependency_type":"optional"}]});
    let listed = root.clone();
    let app = axum::Router::new()
        .route("/project/Root", get(|| async { Json(json!({"id":"Root","project_type":"mod"})) }))
        .route("/project/Root/version", get(move || { let root = listed.clone(); async move { Json(json!([root])) } }))
        .route("/version/RootVer", get(move || { let root = root.clone(); async move { Json(root) } }))
        .route("/version/DepVer", get(|| async { Json(json!({"id":"DepVer","project_id":"Dep","name":"Release 2","game_versions":[],"loaders":[]})) }))
        .route("/version/WrongVer", get(|| async { Json(json!({"id":"WrongVer","project_id":"Other","name":"Must not show","game_versions":[],"loaders":[]})) }))
        .route("/version/BadVer", get(|| async { Json(json!({"id":"NotRequested","project_id":"Dep","name":"Must not show","game_versions":[],"loaders":[]})) }))
        .route("/project/Dep", get(move || { let count = count.clone(); async move {
            count.fetch_add(1, Ordering::SeqCst);
            Json(json!({"id":"Dep","project_type":"mod","title":"Real dependency","description":"Useful library","icon_url":"https://cdn.modrinth.com/data/Dep/icon.png"}))
        } }));
    let (catalog, server) = mock_catalog(app).await;
    catalog.versions(Provider::Mr, "Root", BTreeMap::new()).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let result = catalog.version_detail(Provider::Mr, "Root", "RootVer").await.unwrap();
    let rows = &result["dependencies"];
    assert_eq!(rows[0]["project_id"], "Dep");
    assert_eq!(rows[0]["project_name"], "Real dependency");
    assert_eq!(rows[0]["summary"], "Useful library");
    assert_eq!(rows[0]["version_name"], "Release 2");
    assert!(rows[0]["icon_url"].as_str().unwrap().starts_with("/api/catalog/assets/"));
    assert!(rows[1]["project_name"].is_null());
    assert_eq!(rows[1]["resolution"], "version_mismatch");
    assert_eq!(rows[2]["resolution"], "unavailable");
    assert_eq!(rows[4]["resolution"], "file_only");
    assert_eq!(rows[4]["file_name"], "bundled.jar");
    assert!(rows[4]["project_name"].is_null());
    assert_eq!(rows[5]["resolution"], "resolved");
    assert_eq!(rows[5]["relation"], "optional");
    assert_eq!(rows[5]["project_name"], "Real dependency");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(rows[1]["version_name"].is_null());
    assert!(rows[2]["project_name"].is_null());
    assert!(rows[3]["project_name"].is_null());
    assert!(rows[3]["project_id"].is_null());
    assert_eq!(result["dependencies_truncated"], false);
    assert!(!result.to_string().contains("Must not show"));
    server.abort();
}

#[tokio::test]
async fn dependency_cf_detail_enriches_and_caps_failed_requests() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let app = axum::Router::new()
        .route("/mods/1", get(|| async { Json(json!({"data":{"id":1,"gameId":432,"classId":6}})) }))
        .route("/mods/1/files/2", get(|| async {
            let deps: Vec<_> = (10..50).map(|id| json!({"modId":id,"relationType":3})).collect();
            Json(json!({"data":{"id":2,"modId":1,"gameVersions":[],"dependencies":deps}}))
        }))
        .route("/mods/1/files/2/changelog", get(|| async { Json(json!({"data":"Changes"})) }))
        .route("/mods/:id", get(move |axum::extract::Path(id): axum::extract::Path<u64>| {
            let count = count.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                if id == 10 {
                    (StatusCode::OK, Json(json!({"data":{"id":10,"gameId":432,"classId":6,"name":"CF Library","summary":"Library summary","logo":{"thumbnailUrl":"https://media.forgecdn.net/avatars/1/2.png"}}})))
                } else { (StatusCode::BAD_GATEWAY, Json(json!({}))) }
            }
        }));
    let (catalog, server) = mock_catalog(app).await;
    let result = catalog.version_detail(Provider::Cf, "1", "2").await.unwrap();
    assert_eq!(result["dependencies"].as_array().unwrap().len(), 40);
    assert_eq!(result["dependencies"][0]["project_name"], "CF Library");
    assert_eq!(result["dependencies"][0]["summary"], "Library summary");
    assert!(result["dependencies"][0]["icon_url"].as_str().unwrap().starts_with("/api/catalog/assets/"));
    assert!(result["dependencies"][1]["project_name"].is_null());
    assert!(result["dependencies"][32]["project_name"].is_null());
    assert_eq!(result["dependencies_truncated"], true);
    // Existing HTTP policy retries a 5xx once: one success plus 31 bounded failures.
    assert_eq!(calls.load(Ordering::SeqCst), 63);
    server.abort();
}

#[tokio::test]
async fn dependency_time_budget_cancels_bounded_work_and_preserves_partial_success() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let app = axum::Router::new()
        .route("/project/Root", get(|| async { Json(json!({"id":"Root","project_type":"mod"})) }))
        .route("/version/RootVer", get(|| async {
            let deps: Vec<_> = (0..9).map(|i| json!({"project_id":format!("Dep{i}"),"dependency_type":"required"})).collect();
            Json(json!({"id":"RootVer","project_id":"Root","game_versions":[],"loaders":[],"dependencies":deps}))
        }))
        .route("/project/:id", get(move |axum::extract::Path(id): axum::extract::Path<String>| {
            let count = count.clone();
            async move {
                if id != "Dep0" {
                    count.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
                Json(json!({"id":id,"project_type":"mod","title":"Real name"}))
            }
        }));
    let (catalog, server) = mock_catalog(app).await;
    let started = Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(8), catalog.version_detail(Provider::Mr, "Root", "RootVer")).await.unwrap().unwrap();
    assert!(started.elapsed() >= Duration::from_secs(5));
    assert_eq!(result["dependencies_truncated"], true);
    assert_eq!(result["dependencies"][0]["resolution"], "resolved");
    assert_eq!(result["dependencies"][0]["project_name"], "Real name");
    for row in result["dependencies"].as_array().unwrap().iter().skip(1) {
        assert_eq!(row["resolution"], "budget");
        assert!(row["project_name"].is_null());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert_eq!(catalog.active.load(Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn unassociated_expanded_delight_can_browse_selected_curseforge_project() {
    let app = axum::Router::new()
        .route("/mods/620770", get(|| async {
            Json(json!({"data":{"id":620770,"classId":6,"gameId":432,"name":"Expanded Delight"}}))
        }))
        .route("/mods/620770/description", get(|| async { Json(json!({"data":"CF description"})) }))
        .route("/mods/620770/files", get(|| async {
            Json(json!({"data":[{"id":5708081,"modId":620770,"gameVersions":["1.20.1","Fabric"]}],"pagination":{"totalCount":1}}))
        }));
    let (catalog, server) = mock_catalog(app).await;
    let detail = catalog.detail(Provider::Cf, "620770").await.unwrap();
    assert_eq!(detail["description"], "CF description");
    assert_eq!(detail["provider"], "curseforge");
    let params = [("game_version".into(), "1.20.1".into()), ("loader".into(), "fabric".into())].into_iter().collect();
    let releases = catalog.versions(Provider::Cf, "620770", params).await.unwrap();
    assert_eq!(releases["project_id"], "620770");
    assert_eq!(releases["versions"].as_array().unwrap().len(), 1);
    server.abort();
}
