use super::*;

fn version(id: &str, game: &str, loader: &str, kind: &str) -> Value {
    json!({"id":id,"project_id":SQUAREMAP_PROJECT,"game_versions":[game],"loaders":[loader],
        "version_type":kind,"version_number":"1.3.0","name":"squaremap 1.3.0",
        "date_published":"2026-01-01T00:00:00Z", "dependencies":[],
        "files":[{"url":"https://never-expose.invalid/artifact.jar"}]})
}
fn fixture(loader: &str, rows: Value) -> Catalog {
    fixture_for_game("1.20.1", loader, rows)
}
fn fixture_for_game(game: &str, loader: &str, rows: Value) -> Catalog {
    let mut url = reqwest::Url::parse(&format!(
        "https://fixture.invalid/project/{SQUAREMAP_PROJECT}/version"
    ))
    .unwrap();
    url.query_pairs_mut().extend_pairs([
        ("game_versions", json!([game]).to_string()),
        ("loaders", json!([loader]).to_string()),
    ]);
    let path = format!("{}?{}", url.path(), url.query().unwrap());
    Catalog::acquisition_fixture(&[
        (
            &format!("/project/{SQUAREMAP_PROJECT}"),
            json!({"id":SQUAREMAP_PROJECT,"project_type":"mod","server_side":"required"}),
        ),
        (&path, rows),
    ])
}

// Reduced Modrinth v2 response for PFb7ZqK6/version, filtered to 26.3 + neoforge.
// Keep this offline: the latest release upstream will change independently of this test.
#[tokio::test]
async fn squaremap_neoforge_26_3_official_release_is_discoverable() {
    let catalog = fixture_for_game(
        "26.3",
        "neoforge",
        json!([{
        "project_id": "PFb7ZqK6", "id": "hAl8UrIV", "version_type": "release",
        "version_number": "1.4.4", "name": "squaremap-neoforge 1.4.4",
        "game_versions": ["26.3"], "loaders": ["neoforge"],
        "environment": "server_only_client_optional",
        "dependencies": [{"project_id": "KOHu7RCS", "dependency_type": "optional"}],
        "files": [{"primary": true, "filename": "squaremap-neoforge-mc26.3-1.4.4.jar"}]
    } ]),
    );
    let result = catalog
        .squaremap_release("26.3", Some(ModLoaderType::NeoForge))
        .await
        .unwrap();
    assert_eq!(result["status"], "available");
    assert_eq!(result["release"]["version_id"], "hAl8UrIV");
    assert_eq!(result["release"]["dependencies"][0]["relation"], "optional");
    assert!(result["release"].get("files").is_none());
}

#[tokio::test]
async fn squaremap_exact_release_uses_same_mc_loader_and_stable_version() {
    for (loader, name) in [
        (ModLoaderType::Fabric, "fabric"),
        (ModLoaderType::NeoForge, "neoforge"),
    ] {
        let catalog = fixture(
            name,
            json!([
                version("Beta", "1.20.1", name, "beta"),
                version("WrongGame", "1.20.2", name, "release"),
                version("WrongLoader", "1.20.1", "paper", "release"),
                version("Exact", "1.20.1", name, "release"),
                version("Older", "1.20.1", name, "release"),
            ]),
        );
        let result = catalog
            .squaremap_release("1.20.1", Some(loader))
            .await
            .unwrap();
        assert_eq!(result["status"], "available");
        assert_eq!(result["project_id"], SQUAREMAP_PROJECT);
        assert_eq!(result["provider"], "modrinth");
        assert_eq!(result["mc_version"], "1.20.1");
        assert_eq!(result["loader"], name);
        assert_eq!(result["release"]["version_id"], "Exact");
        assert_eq!(result["release"]["release_type"], "release");
        assert!(!result.to_string().contains("never-expose"));
        assert!(result["release"].get("files").is_none());
    }
}

#[tokio::test]
async fn squaremap_empty_incompatible_and_prerelease_only_are_honest_absence() {
    for rows in [
        json!([]),
        json!([version("Wrong", "1.20.2", "fabric", "release")]),
        json!([version("Wrong", "1.20.1", "forge", "release")]),
        json!([version("Beta", "1.20.1", "fabric", "beta")]),
    ] {
        let result = fixture("fabric", rows)
            .squaremap_release("1.20.1", Some(ModLoaderType::Fabric))
            .await
            .unwrap();
        assert_eq!(result["status"], "no_compatible_release");
        assert!(result["release"].is_null());
    }
}

#[tokio::test]
async fn squaremap_unsupported_is_local_and_does_not_probe_provider() {
    let catalog = Catalog::acquisition_fixture(&[]); // cache miss would fail with rate limit
    for loader in [None, Some(ModLoaderType::Quilt), Some(ModLoaderType::Forge)] {
        let result = catalog.squaremap_release("1.20.1", loader).await.unwrap();
        assert_eq!(result["status"], "unsupported");
        assert_eq!(result["reason"], "unsupported_loader");
    }
    for game in ["", "invalid/version"] {
        let result = catalog
            .squaremap_release(game, Some(ModLoaderType::Fabric))
            .await
            .unwrap();
        assert_eq!(result["status"], "unsupported");
        assert_eq!(result["reason"], "unsupported_minecraft_version");
    }
}

#[tokio::test]
async fn squaremap_malformed_or_wrong_project_metadata_is_failure_not_absence() {
    let mut wrong = version("Wrong", "1.20.1", "fabric", "release");
    wrong["project_id"] = json!("OtherProject");
    let mut missing = version("Missing", "1.20.1", "fabric", "release");
    missing["game_versions"] = Value::Null;
    let mut unknown = version("Unknown", "1.20.1", "fabric", "release");
    unknown["version_type"] = Value::Null;
    for rows in [
        json!({}),
        json!([wrong]),
        json!([missing]),
        json!([unknown]),
    ] {
        let error = fixture("fabric", rows)
            .squaremap_release("1.20.1", Some(ModLoaderType::Fabric))
            .await
            .unwrap_err();
        assert_eq!(error.status, StatusCode::BAD_GATEWAY);
        assert_eq!(error.message, "catalog_upstream_unavailable");
    }
}

#[tokio::test]
async fn squaremap_upstream_http_errors_remain_distinct_and_redacted() {
    use axum::{routing::get, Router};
    for status in [
        StatusCode::NOT_FOUND,
        StatusCode::BAD_GATEWAY,
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::FOUND,
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let catalog = Catalog::acquisition_http_fixture(listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route(
                    "/*path",
                    get(move || async move {
                        (
                            status,
                            [
                                ("retry-after", "2"),
                                ("location", "http://must-not-follow.invalid"),
                            ],
                            "private-upstream-body",
                        )
                    }),
                ),
            )
            .await
            .unwrap()
        });
        let error = catalog
            .squaremap_release("1.20.1", Some(ModLoaderType::Fabric))
            .await
            .unwrap_err();
        assert_eq!(
            error.status,
            if status == StatusCode::TOO_MANY_REQUESTS {
                status
            } else {
                StatusCode::BAD_GATEWAY
            }
        );
        let response = error.into_response();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(!text.contains("private-upstream-body") && !text.contains("must-not-follow"));
        server.abort();
    }
}
