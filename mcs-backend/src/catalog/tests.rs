use super::*;
use crate::config::ConfigValue;
use query::*;

#[path = "regressions.rs"]
mod regressions;

fn q(provider: &str, fields: &[(&str, &str)]) -> BTreeMap<String, String> {
    std::iter::once(("provider".into(), provider.into()))
        .chain(fields.iter().map(|(key, value)| ((*key).into(), (*value).into())))
        .collect()
}

fn wire(search: Search) -> BTreeMap<String, String> {
    search.upstream.into_iter().collect()
}

#[test]
fn mr_facets_keep_loader_category_separate() {
    let native = wire(Search::parse(&q("modrinth", &[
        ("game_version", "1.20.1"), ("loader", "fabric"),
        ("categories", r#"["utility","technology"]"#),
        ("environment", "dedicated_server_only"), ("open_source", "true"),
        ("license", "MIT"), ("author", "alice"), ("disclosures", r#"["telemetry"]"#),
    ])).unwrap());
    let facets: Value = serde_json::from_str(&native["facets"]).unwrap();
    assert_eq!(facets, json!([
        ["project_type:mod"], ["categories:utility","categories:technology"],
        ["versions:1.20.1"], ["categories:fabric"], ["environment:dedicated_server_only"],
        ["open_source:true"], ["license:MIT"], ["author:alice"], ["disclosure_types:telemetry"]
    ]));
}

#[test]
fn cf_native_mapping_and_sorts() {
    let native = wire(Search::parse(&q("curseforge", &[
        ("categories", r#"["407","412"]"#),
        ("game_versions", r#"["1.20.1","1.21.1"]"#),
        ("loaders", r#"["forge","fabric"]"#), ("author_id", "7"),
        ("primary_author_id", "8"), ("game_version_type_id", "9"),
        ("slug", "test-mod"), ("sort", "released"),
    ])).unwrap());
    for (key, expected) in [
        ("categoryIds", "[407,412]"), ("modLoaderTypes", "[1,4]"),
        ("sortField", "11"), ("gameId", "432"), ("classId", "6"),
        ("authorId", "7"), ("primaryAuthorId", "8"), ("gameVersionTypeId", "9"),
    ] {
        assert_eq!(native[key], expected, "{key}");
    }
    assert!(!native.contains_key("categoryId"));
    for (sort, field, _) in CF_SORTS {
        let native = wire(Search::parse(&q("curseforge", &[("sort", sort)])).unwrap());
        assert_eq!(native["sortField"], field.to_string());
    }
    let native = wire(Search::parse(&q("curseforge", &[])).unwrap());
    assert!(!native.contains_key("sortField"));
}

#[test]
fn unsupported_and_boundary_inputs_are_rejected() {
    for (provider, fields) in [
        ("curseforge", vec![("environment", "server_only")]),
        ("curseforge", vec![("sort", "relevance")]),
        ("curseforge", vec![("loader", "fabric")]),
        ("curseforge", vec![("category_mode", "any")]),
        ("modrinth", vec![("author_id", "7")]),
        ("modrinth", vec![("facets", "[]")]),
        ("modrinth", vec![("loader", "fabric"), ("loaders", r#"["forge"]"#)]),
        ("modrinth", vec![("limit", "51")]),
        ("curseforge", vec![("offset", "9999"), ("limit", "2")]),
        ("modrinth", vec![("limit", "0")]),
        ("modrinth", vec![("open_source", "yes")]),
        ("modrinth", vec![("groups", r#"[[{"field":"author","value":"x OR project_type:modpack"}]]"#)]),
    ] {
        assert!(Search::parse(&q(provider, &fields)).is_err(), "{provider} {fields:?}");
    }
    assert!(Search::parse(&q("curse_forge", &[])).is_err());
    for (key, values) in [
        ("categories", json!((1..=11).map(|number| number.to_string()).collect::<Vec<_>>())),
        ("game_versions", json!(["1","2","3","4","5"])),
        ("loaders", json!(["forge","fabric","quilt","neoforge","liteloader","cauldron"])),
    ] {
        let mut params = q("curseforge", &[("game_version", "1.20.1")]);
        if key == "game_versions" { params.remove("game_version"); }
        params.insert(key.into(), values.to_string());
        assert!(Search::parse(&params).is_err());
    }
}

#[test]
fn typed_groups_and_category_all() {
    let native = wire(Search::parse(&q("modrinth", &[
        ("categories", r#"["utility","technology"]"#), ("category_mode", "all"),
        ("groups", r#"[[{"field":"author","value":"alice"},{"field":"author","value":"bob"}],[{"field":"license","value":"MIT"}]]"#),
    ])).unwrap());
    let facets: Value = serde_json::from_str(&native["facets"]).unwrap();
    assert_eq!(facets, json!([
        ["project_type:mod"], ["categories:utility"], ["categories:technology"],
        ["author:alice","author:bob"], ["license:MIT"]
    ]));
    assert!(Search::parse(&q("modrinth", &[
        ("groups", r#"[[{"field":"loader","value":"fabric"},{"field":"category","value":"utility"}]]"#),
    ])).is_err());
}

#[test]
fn version_mapping_is_metadata_only_and_intersects() {
    let raw = json!({
        "id":123, "gameVersions":["1.20.1","NeoForge"],
        "downloadUrl":"https://evil.test/a.jar", "hashes":["secret"],
        "releaseType":2, "dependencies":[{"modId":7,"relationType":3}]
    });
    let mapped = mapping::version(Provider::Cf, &raw).unwrap();
    assert_eq!(mapped["version_id"], "123");
    assert_eq!(mapped["loaders"], json!(["neoforge"]));
    assert_eq!(mapped["release_type"], "beta");
    assert!(mapping::matches_version(&mapped, Some("1.20.1"), Some("neoforge")));
    assert!(!mapping::matches_version(&mapped, Some("1.20.1"), Some("forge")));
    assert!(!mapping::matches_version(&mapped, Some("1.21.1"), Some("neoforge")));
    assert!(!mapped.to_string().contains("evil.test"));
    assert!(mapped.get("hashes").is_none());
}

#[test]
fn pagination_distinguishes_zero_unknown_and_window() {
    let zero = mapping::pagination(Provider::Mr, 0, 16, 0, Some(0));
    assert_eq!(zero["total"], 0);
    assert_eq!(zero["has_more"], false);
    let unknown = mapping::pagination(Provider::Mr, 0, 16, 16, None);
    assert!(unknown["total"].is_null());
    assert_eq!(unknown["has_more"], true);
    assert_eq!(mapping::pagination(Provider::Cf, 9984, 16, 16, Some(10000))["has_more"], false);
}

#[test]
fn security_ids_icons_and_image_magic() {
    for value in ["../x", "https://evil.test", "abc/def", "%2f", "", "abc?x=y"] {
        assert!(id(Provider::Mr, value).is_err());
        assert!(id(Provider::Cf, value).is_err());
    }
    for value in [
        "https://cdn.modrinth.com.evil.test/data/a.png", "http://cdn.modrinth.com/data/a.png",
        "https://127.0.0.1/data/a.png", "https://cdn.modrinth.com:444/data/a.png",
        "https://user@cdn.modrinth.com/data/a.png",
        "https://cdn.modrinth.com/data/a.png?url=http://localhost",
    ] {
        assert!(!safe_icon(Provider::Mr, value));
    }
    assert!(safe_icon(Provider::Mr, "https://cdn.modrinth.com/data/abcd/icon.png"));
    assert!(safe_icon(Provider::Cf, "https://media.forgecdn.net/avatars/1/2.png"));
    assert!(!safe_icon(Provider::Cf, "https://edge.forgecdn.net/files/1/a.jar"));
    assert!(!image_magic("image/svg+xml", b"<svg/>"));
    assert!(!image_magic("image/png", b"<script/>"));
    assert_eq!(retry_after(Some("3")), 3);
    assert_eq!(retry_after(None), 60);
}

#[tokio::test]
async fn config_defaults_bounds_and_missing_key() {
    let store = Arc::new(crate::config::InMemoryConfigStore::new());
    store.register_schema("fetcher", schema()).await.unwrap();
    let catalog = Catalog::with_secret_store(store.clone(), Arc::new(TestSecrets(None)));
    assert_eq!(catalog.setting("catalog_http_concurrency").await, 4);
    assert!(store.set("fetcher", "catalog_retry_count", ConfigValue::Integer(3)).await.is_err());
    store.set("fetcher", "catalog_http_concurrency", ConfigValue::Integer(1)).await.unwrap();
    assert_eq!(catalog.setting("catalog_http_concurrency").await, 1);
    let permit = catalog.permit().await.unwrap();
    let next = catalog.clone();
    let pending = tokio::spawn(async move { next.permit().await });
    tokio::task::yield_now().await;
    assert!(!pending.is_finished());
    drop(permit);
    assert!(pending.await.unwrap().is_ok());
    assert_eq!(catalog.capabilities(Provider::Mr).await["available"], true);
    assert_eq!(catalog.capabilities(Provider::Cf).await["available"], false);
}

async fn mock_catalog(app: axum::Router) -> (Catalog, tokio::task::JoinHandle<()>) {
    use crate::config::ConfigurableComponent;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let store = Arc::new(crate::config::InMemoryConfigStore::new());
    store.register_schema("fetcher", crate::fetcher::schema::ArtifactFetcherConfigDef.config_schema())
        .await.unwrap();
    store.set("fetcher", "curseforge_api_key", ConfigValue::String("fixture-not-production".into()))
        .await.unwrap();
    let mut catalog = Catalog::with_secret_store(store, Arc::new(TestSecrets(None)));
    catalog.test_origin = Some(origin);
    (catalog, task)
}

#[tokio::test]
async fn upstream_rate_limit_is_shared_and_errors_not_cached_as_empty() {
    use axum::routing::get;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let app = axum::Router::new().route("/search", get(move || {
        let calls = calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "7")], "sensitive upstream text never forwarded")
        }
    }));
    let (catalog, task) = mock_catalog(app).await;
    for _ in 0..2 {
        let error = catalog.search(q("modrinth", &[])).await.unwrap_err();
        assert_eq!(error.status, StatusCode::TOO_MANY_REQUESTS);
        assert!(!error.message.contains("sensitive"));
        assert!(error.retry.unwrap() <= 7);
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    task.abort();
}

#[tokio::test]
async fn search_is_cached_without_per_card_fetches_and_uses_stable_id() {
    use axum::{routing::get, extract::Query};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let app = axum::Router::new().route("/search", get(move |Query(params): Query<HashMap<String, String>>, headers: axum::http::HeaderMap| {
        let count = count.clone();
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            assert!(headers.contains_key("user-agent"));
            assert!(!headers.contains_key("x-api-key"));
            assert_eq!(params["index"], "downloads");
            Json(json!({"total_hits":1,"hits":[{
                "project_id":"A123abcd", "slug":"not-the-id", "title":"Title", "author":"alice",
                "categories":["utility"], "environment":["client_and_server"],
                "icon_url":"https://cdn.modrinth.com/data/A123abcd/icon.png"
            }]}))
        }
    }));
    let (catalog, task) = mock_catalog(app).await;
    let params = q("modrinth", &[("sort", "downloads")]);
    let first = catalog.search(params.clone()).await.unwrap();
    let second = catalog.search(params).await.unwrap();
    assert_eq!(first, second);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(first["hits"][0]["project_id"], "A123abcd");
    assert_eq!(first["hits"][0]["compatibility"], "not_checked");
    assert!(first["hits"][0]["icon_url"].as_str().unwrap().starts_with("/api/catalog/assets/"));
    task.abort();
}

#[tokio::test]
async fn version_lists_check_both_filters_and_version_ownership() {
    use axum::routing::get;
    let app = axum::Router::new()
        .route("/project/Abcd1234", get(|| async {
            Json(json!({"id":"Abcd1234","project_type":"mod"}))
        }))
        .route("/project/Abcd1234/version", get(|| async {
            Json(json!([
                {"id":"v1","project_id":"Abcd1234","game_versions":["1.20.1"],"loaders":["fabric"]},
                {"id":"v2","project_id":"Abcd1234","game_versions":["1.20.1"],"loaders":["forge"]},
                {"id":"v3","project_id":"Abcd1234","game_versions":["1.21.1"],"loaders":["fabric"]}
            ]))
        }))
        .route("/version/v2", get(|| async {
            Json(json!({"id":"v2","project_id":"Other123","game_versions":[],"loaders":[]}))
        }));
    let (catalog, task) = mock_catalog(app).await;
    let filters = [("game_version".into(), "1.20.1".into()), ("loader".into(), "fabric".into())]
        .into_iter().collect();
    let result = catalog.versions(Provider::Mr, "Abcd1234", filters).await.unwrap();
    assert_eq!(result["versions"].as_array().unwrap().len(), 1);
    assert_eq!(result["versions"][0]["version_id"], "v1");
    assert_eq!(result["pagination"]["total"], 1);
    assert_eq!(catalog.version_detail(Provider::Mr, "Abcd1234", "v2").await.unwrap_err().status, StatusCode::NOT_FOUND);
    task.abort();
}

#[tokio::test]
async fn malformed_or_redirected_upstream_is_not_success() {
    use axum::routing::get;
    for app in [
        axum::Router::new().route("/search", get(|| async { "not json" })),
        axum::Router::new().route("/search", get(|| async {
            (StatusCode::FOUND, [("location", "http://127.0.0.1:9/private")])
        })),
    ] {
        let (catalog, task) = mock_catalog(app).await;
        assert_eq!(catalog.search(q("modrinth", &[])).await.unwrap_err().status, StatusCode::BAD_GATEWAY);
        task.abort();
    }
}

#[tokio::test]
async fn cf_category_ownership_and_file_filter_mismatch_fail_closed() {
    use axum::{routing::get, extract::Query};
    let app = axum::Router::new()
        .route("/categories", get(|Query(params): Query<HashMap<String, String>>| async move {
            Json(if params.contains_key("classesOnly") {
                json!({"data":[{"id":6,"slug":"mc-mods"}]})
            } else {
                json!({"data":[{"id":407,"name":"Library","classId":6,"parentCategoryId":6}]})
            })
        }))
        .route("/mods/12", get(|| async {
            Json(json!({"data":{"id":12,"classId":6,"gameId":432}}))
        }))
        .route("/mods/12/files", get(|| async {
            Json(json!({"data":[{"id":13,"modId":12,"gameVersions":["1.20.1","Forge"]}],"pagination":{"totalCount":1}}))
        }));
    let (catalog, task) = mock_catalog(app).await;
    assert_eq!(catalog.search(q("curseforge", &[("category", "999")])).await.unwrap_err().status, StatusCode::BAD_REQUEST);
    let filters = [("game_version".into(), "1.20.1".into()), ("loader".into(), "fabric".into())]
        .into_iter().collect();
    assert_eq!(catalog.versions(Provider::Cf, "12", filters).await.unwrap_err().message, "upstream_version_filter_mismatch");
    task.abort();
}
