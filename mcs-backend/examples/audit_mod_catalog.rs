//! Read-only public-provider acceptance. No application database, listener, Jar
//! downloads or instance writes. Optional CF key is supplied privately via env.
use std::{collections::BTreeMap, sync::Arc, time::Instant};
use mcs_backend::{catalog::{Catalog, Provider}, config::{ConfigStore, ConfigValue, InMemoryConfigStore}};
use serde_json::json;

fn query(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}
fn checked<T>(result: Result<T, mcs_backend::catalog::Error>) -> Result<T, String> {
    result.map_err(|error| format!("catalog status={} code={}", error.status, error.message))
}

#[tokio::main]
async fn main() -> Result<(), String> {
    let store = Arc::new(InMemoryConfigStore::new());
    mcs_backend::api_ops::register_default_schemas(store.as_ref()).await;
    let key = ["CURSE_FORGE_API_KEY", "CURSEFORGE_API_KEY"].iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()));
    let has_cf = key.is_some();
    if let Some(key) = key {
        store.set("fetcher", "curseforge_api_key", ConfigValue::String(key)).await.map_err(|_| "cannot configure CF key")?;
    }
    let catalog = Catalog::new(store);
    for (provider, id) in [(Provider::Mr, "modrinth"), (Provider::Cf, "curseforge")] {
        if id == "curseforge" && !has_cf {
            println!("{}", json!({"provider":id,"skipped":"no privately supplied credential"}));
            continue;
        }
        let started = Instant::now();
        let capabilities = catalog.capabilities(provider).await;
        assert_eq!(capabilities["available"], true);
        let filters = checked(catalog.filters(provider).await)?;
        let categories = filters["categories"].as_array().ok_or("invalid categories")?;
        assert!(!categories.is_empty());
        let games = filters["game_versions"].as_array().ok_or("invalid game versions")?;
        assert!(!games.is_empty());
        let search = checked(catalog.search(query(&[
            ("provider", id), ("q", "fabric api"), ("game_version", "1.20.1"),
            ("loader", "fabric"), ("sort", "downloads"), ("limit", "2"),
        ])).await)?;
        let hits = search["hits"].as_array().ok_or("invalid hits")?;
        assert!(!hits.is_empty());
        let hit = &hits[0];
        let project = hit["project_id"].as_str().ok_or("missing stable identity")?;
        assert_eq!(hit["compatibility"], "not_checked");
        let detail = checked(catalog.detail(provider, project).await)?;
        assert_eq!(detail["project_id"], project);
        let versions = checked(catalog.versions(provider, project, query(&[
            ("game_version", "1.20.1"), ("loader", "fabric"), ("limit", "2"),
        ])).await)?;
        let rows = versions["versions"].as_array().ok_or("invalid versions")?;
        assert!(!rows.is_empty());
        for row in rows {
            assert!(row["game_versions"].as_array().unwrap().contains(&json!("1.20.1")));
            assert!(row["loaders"].as_array().unwrap().contains(&json!("fabric")));
            assert!(row.get("download_url").is_none());
            assert!(row.get("files").is_none());
        }
        let version_id = rows[0]["version_id"].as_str().ok_or("missing version id")?;
        let version = checked(catalog.version_detail(provider, project, version_id).await)?;
        assert_eq!(version["version_id"], version_id);
        let icon_status = if let Some(icon) = hit["icon_url"].as_str() {
            let key = icon.strip_prefix("/api/catalog/assets/").ok_or("non-local icon")?;
            Some(checked(catalog.asset(key).await)?.status().as_u16())
        } else { None };
        let extended = if id == "curseforge" {
            query(&[("provider", id), ("categories", "[\"407\",\"412\"]"), ("category_mode", "all"),
                ("game_versions", "[\"1.20.1\",\"1.21.1\"]"), ("loaders", "[\"forge\",\"fabric\"]"), ("limit", "2")])
        } else {
            query(&[("provider", id), ("categories", "[\"utility\",\"optimization\"]"), ("category_mode", "any"),
                ("game_versions", "[\"1.20.1\",\"1.21.1\"]"), ("loaders", "[\"forge\",\"fabric\"]"),
                ("open_source", "true"), ("environment", "client_and_server"), ("limit", "2")])
        };
        let advanced = checked(catalog.search(extended).await)?;
        assert!(advanced["hits"].is_array());
        if std::env::args().any(|arg| arg == "--dependencies") {
            let candidates = checked(catalog.search(query(&[
                ("provider", id), ("q", "chipped"), ("game_version", "1.20.1"),
                ("loader", "fabric"), ("sort", "downloads"), ("limit", "1"),
            ])).await)?;
            let dependency_project = candidates["hits"][0]["project_id"].as_str().ok_or("dependency sample project not found")?;
            let releases = checked(catalog.versions(provider, dependency_project, query(&[
                ("game_version", "1.20.1"), ("loader", "fabric"), ("limit", "1"),
            ])).await)?;
            let release = releases["versions"][0]["version_id"].as_str().ok_or("dependency sample version not found")?;
            let release = checked(catalog.version_detail(provider, dependency_project, release).await)?;
            let dependencies = release["dependencies"].as_array().ok_or("dependency sample missing declarations")?;
            assert!(!dependencies.is_empty());
            let mut resolved = 0;
            let mut icons = 0;
            for dependency in dependencies {
                if dependency["resolution"] != "resolved" { continue; }
                assert!(!dependency["project_name"].as_str().unwrap_or("").trim().is_empty());
                resolved += 1;
                if let Some(icon) = dependency["icon_url"].as_str() {
                    let key = icon.strip_prefix("/api/catalog/assets/").ok_or("dependency icon is not local")?;
                    assert_eq!(checked(catalog.asset(key).await)?.status().as_u16(), 200);
                    icons += 1;
                }
            }
            assert!(resolved > 0, "no real dependency names resolved");
            assert!(icons > 0, "no real dependency icons resolved");
            println!("{}", json!({"provider":id,"dependency_sample":dependency_project,
                "declared":dependencies.len(),"resolved_names":resolved,"verified_icons":icons,
                "truncated":release["dependencies_truncated"],"jar_downloads":false}));
        }
        println!("{}", json!({"provider":id,"success":true,"category_count":categories.len(),
            "game_version_count":games.len(),"dictionary_errors":filters["dictionary_errors"],
            "search_hits":hits.len(),"project_id":project,"matching_versions":rows.len(),
            "extended_hits":advanced["hits"].as_array().map(Vec::len),"icon_status":icon_status,
            "elapsed_ms":started.elapsed().as_millis(),"instance_mutations":false,"jar_downloads":false}));
    }
    Ok(())
}
