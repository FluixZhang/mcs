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
