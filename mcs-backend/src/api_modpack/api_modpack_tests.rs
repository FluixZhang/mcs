use super::*;
use serde_json::Value;
use std::net::SocketAddr;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

// These are API contract tests, not a CurseForge availability/credential test.
// Use a local upstream and a dummy key so a developer without production secrets
// can still verify the real HTTP adapter, filters and response mapping.
async fn curseforge_fixture(uri: axum::http::Uri, axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>) -> axum::Json<Value> {
    let path = uri.path();
    let project = json!({"id":832629,"name":"ATM9 fixture","slug":"atm9-fixture","summary":"Local contract fixture","downloadCount":9000,"authors":[{"name":"Fixture"}],"categories":[],"latestFilesIndexes":[{"gameVersion":"1.20.1","modLoader":1}]});
    let body = if path.ends_with("/search") {
        assert_eq!(query.get("gameId").map(String::as_str), Some("432"));
        assert_eq!(query.get("classId").map(String::as_str), Some("4471"));
        assert_eq!(query.get("sortOrder").map(String::as_str), Some("desc"));
        if query.get("gameVersion").map(String::as_str) == Some("1.20.1") { assert_eq!(query.get("modLoaderType").map(String::as_str), Some("1")); }
        if query.get("searchFilter").map(String::as_str) == Some("Better MC") { assert_eq!(query.get("modLoaderType").map(String::as_str), Some("6")); }
        let mut second = project.clone(); second["id"] = json!(123456); second["downloadCount"] = json!(8000);
        json!({"data":[project,second],"pagination":{"totalCount":2,"index":0,"resultCount":2,"pageSize":5}})
    } else if path.ends_with("/changelog") || path.ends_with("/description") { json!({"data":"<p>Local fixture content</p>"}) }
    else if path.ends_with("/files") { json!({"data":[{"id":100,"modId":832629,"displayName":"Fixture release","fileName":"fixture.zip","releaseType":1,"fileDate":"2024-01-01T00:00:00Z","gameVersions":["1.20.1","Forge"],"downloadUrl":"https://edge.forgecdn.net/files/0/100/fixture.zip","serverPackFileId":101}]}) }
    else { json!({"data":project}) };
    axum::Json(body)
}

// Small, explicit upstream fixtures, not claimed as live official metadata.
async fn loader_fixture(uri: axum::http::Uri) -> Response {
    match uri.path() {
        "/net/minecraftforge/forge/maven-metadata.xml" => ([ ("content-type", "text/xml") ], "<?xml version=\"1.0\"?>\n<metadata>\n<versioning>\n<versions>\n  <version>1.12.2-14.23.5.2859</version>\n  <version>1.12.2-14.23.5.2860</version>\n  <version>1.20.1-47.3.0</version>\n</versions>\n</versioning>\n</metadata>").into_response(),
        "/net/neoforged/forge/maven-metadata.xml" => "<metadata>\n<versions>\n<version>1.20.1-47.1.106</version>\n</versions>\n</metadata>".into_response(),
        "/net/neoforged/neoforge/maven-metadata.xml" => ([ ("content-type", "text/xml") ], "<metadata>\n<versioning>\n<versions>\n  <version>20.4.100</version>\n  <version>20.4.101</version>\n  <version>20.6.1</version>\n  <version>26.1.0.0-alpha.1+snapshot-1</version>\n  <version>26.1.0.0-alpha.15+pre-3</version>\n  <version>26.1.0.19-beta</version>\n  <version>26.1.1.15-beta</version>\n  <version>26.1.2.127</version>\n</versions>\n</versioning>\n</metadata>").into_response(),
        "/fabric/versions/loader/1.20.1" => Json(json!([{"loader":{"version":"0.15.11"}},{"loader":{"version":"0.15.10"}}])).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(super) async fn configured_state(settings: &[(sources::Source, String)]) -> ModpackApiState {
    use crate::config::{ConfigStore, ConfigValue, ConfigurableComponent};
    let store = Arc::new(InMemoryConfigStore::new());
    store.register_schema("fetcher", crate::fetcher::ArtifactFetcherConfigDef.config_schema()).await.unwrap();
    for (source, value) in settings { store.set("fetcher", source.0, ConfigValue::String(value.clone())).await.unwrap(); }
    ModpackApiState::new(store)
}

struct TestServer {
    pub base_url: String,
    _shutdown: oneshot::Sender<()>,
    _upstream_shutdown: oneshot::Sender<()>,
}

impl TestServer {
    async fn start() -> Self {
        Self::start_with_loader_sources(false).await
    }

    async fn start_with_loader_sources(live: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        let base_url = format!("http://{}", addr);
        use crate::config::{ConfigStore, ConfigValue, ConfigurableComponent};
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", upstream.local_addr().unwrap());
        let (upstream_tx, upstream_rx) = oneshot::channel();
        tokio::spawn(async move { axum::serve(upstream, Router::new().route("/net/minecraftforge/forge/maven-metadata.xml", get(loader_fixture)).route("/net/neoforged/neoforge/maven-metadata.xml", get(loader_fixture)).route("/net/neoforged/forge/maven-metadata.xml", get(loader_fixture)).route("/fabric/versions/loader/:mc", get(loader_fixture)).route("/manifest", get(|| async { Json(json!({"versions":[{"id":"1.20.4","type":"release","url":"a"},{"id":"1.12.2","type":"release","url":"b"}]})) })).fallback(get(curseforge_fixture))).with_graceful_shutdown(async { let _ = upstream_rx.await; }).await.unwrap(); });
        let config = Arc::new(InMemoryConfigStore::new());
        config.register_schema("fetcher", crate::fetcher::ArtifactFetcherConfigDef.config_schema()).await.unwrap();
        config.set("fetcher", "curseforge_base_url", ConfigValue::String(upstream_url.clone())).await.unwrap();
        let secrets = Arc::new(crate::secret::EnvSecretStore::new());
        secrets.set_override("curseforge_api_key", "local-fixture-not-a-production-credential");
        config.set("fetcher", sources::MOJANG.0, ConfigValue::String(format!("{upstream_url}/manifest"))).await.unwrap();
        if !live {
            for (source, url) in [(sources::FORGE, upstream_url.clone()), (sources::NEO, upstream_url.clone()), (sources::FABRIC, format!("{upstream_url}/fabric"))] {
                config.set("fetcher", source.0, ConfigValue::String(url)).await.unwrap();
            }
        }
        let state = ModpackApiState { fetcher: Arc::new(UnifiedArtifactFetcher::with_secret_store(config, None, secrets)), ..Default::default() };
        let app = router(state);

        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });

        Self {
            base_url,
            _shutdown: tx,
            _upstream_shutdown: upstream_tx,
        }
    }
}

#[tokio::test]
async fn test_mc_versions_endpoint() {
    let server = TestServer::start().await;
    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{}/api/mc/versions", server.base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let json: Value = resp.json().await.unwrap();
    assert_eq!(json["policy"]["min_mc_version"], "1.20");
    let arr = json["versions"].as_array().unwrap();
    assert!(!arr.is_empty(), "MC versions should return supported official releases");
    assert!(arr.iter().any(|v| v["id"] == "1.20.4" && v["supported"] == true));
    assert!(!arr.iter().any(|v| v["id"] == "1.12.2"), "default omits historical < 1.20");
    assert!(json["historical_count"].as_u64().unwrap_or(0) >= 1);

    let hist_resp = client
        .get(format!("{}/api/mc/versions?include_historical=true", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(hist_resp.status(), reqwest::StatusCode::OK);
    let hist_json: Value = hist_resp.json().await.unwrap();
    let hist_arr = hist_json["versions"].as_array().unwrap();
    assert!(hist_arr.iter().any(|v| v["id"] == "1.12.2" && v["supported"] == false && v["support_tier"] == "historical_unsupported"));
}

#[tokio::test]
#[ignore = "explicit live official Forge metadata diagnostic; no credentials"]
async fn live_forge_metadata_transport_diagnostic() {
    let state = ModpackApiState::default();
    let started = std::time::Instant::now();
    let response = state.http_client.get("https://maven.minecraftforge.net/net/minecraftforge/forge/maven-metadata.xml")
        .send().await.expect("official Forge request must succeed");
    eprintln!("Forge headers: status={} version={:?} content_type={:?} content_encoding={:?} content_length={:?} elapsed={:?}",
        response.status(), response.version(), response.headers().get("content-type"),
        response.headers().get("content-encoding"), response.content_length(), started.elapsed());
    assert!(response.status().is_success());
    let bytes = response.bytes().await.expect("official Forge body must be readable, not replaced by an empty string");
    eprintln!("Forge body: bytes={} prefix_hex={:02x?} elapsed={:?}", bytes.len(), &bytes[..bytes.len().min(24)], started.elapsed());
    let text = std::str::from_utf8(&bytes).expect("official XML must be UTF-8 text, not an undecoded compressed body");
    let matches = text.lines().map(str::trim).filter(|line| line.starts_with("<version>1.12.2-") && line.ends_with("</version>")).count();
    eprintln!("Forge XML: lines={} old_parser_1_12_2_matches={} contains_expected={}", text.lines().count(), matches, text.contains("1.12.2-14.23.5.2860"));
    assert!(text.contains("1.12.2-14.23.5.2860"));
    assert!(matches > 0, "official Forge metadata must yield 1.12.2 versions");
}

#[tokio::test]
async fn test_loaders_endpoint_all_types() {
    let server = TestServer::start().await;
    assert_loader_versions(&server).await;
    let client = reqwest::Client::new();
    for (path, expected) in [
        ("forge/1.12.2", json!(["14.23.5.2860", "14.23.5.2859"])),
        ("neoforge/1.20.1", json!(["47.1.106"])),
        ("neoforge/1.20.4", json!(["20.4.101", "20.4.100"])),
        ("neoforge/26.1", json!(["26.1.0.19-beta"])),
        ("neoforge/26.1.1", json!(["26.1.1.15-beta"])),
        ("neoforge/26.1.2", json!(["26.1.2.127"])),
        ("neoforge/26.bad.1", json!([])),
        ("fabric/1.20.1", json!(["0.15.11", "0.15.10"])),
        ("forge/0.0.0", json!([])),
    ] {
        let result: Value = client.get(format!("{}/api/loaders/{path}", server.base_url))
            .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        assert_eq!(result, expected, "filter/order contract for {path}");
    }
}

#[tokio::test]
#[ignore = "explicit live official Forge/Fabric/NeoForge endpoint verification; external network required"]
async fn live_loaders_endpoint_all_types() {
    let server = TestServer::start_with_loader_sources(true).await;
    assert_loader_versions(&server).await;
}

async fn assert_loader_versions(server: &TestServer) {
    let client = reqwest::Client::new();

    // 1. NeoForge 1.20.4 (应当返回 20.4.x 系列)
    let resp = client
        .get(format!("{}/api/loaders/neoforge/1.20.4", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let json: Value = resp.json().await.unwrap();
    assert!(json.is_array());
    let arr = json.as_array().unwrap();
    assert!(!arr.is_empty(), "NeoForge 1.20.4 should have versions");
    assert!(arr.iter().any(|v| v.as_str().unwrap_or("").starts_with("20.4.")));

    // 2. Fabric 1.20.1
    let resp = client
        .get(format!("{}/api/loaders/fabric/1.20.1", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let json: Value = resp.json().await.unwrap();
    assert!(json.is_array());
    let arr = json.as_array().unwrap();
    assert!(!arr.is_empty(), "Fabric 1.20.1 should have versions");

    // 3. Forge 1.12.2 (应当返回 14.23.5.2860 等构建)
    let resp = client
        .get(format!("{}/api/loaders/forge/1.12.2", server.base_url))
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let body = resp.text().await.unwrap();
    assert_eq!(status, reqwest::StatusCode::OK, "Forge response: {body}");
    let json: Value = serde_json::from_str(&body).unwrap();
    assert!(json.is_array());
    let arr = json.as_array().unwrap();
    assert!(!arr.is_empty(), "Forge 1.12.2 should have versions");
    assert!(arr.iter().any(|v| v.as_str().unwrap_or("").contains("14.23.5.2860")));
}

#[tokio::test]
async fn test_loader_body_failures_are_502_not_empty_success() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for loader in ["forge", "neoforge", "fabric"] {
        for stall in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let upstream = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0u8; 4096];
                // Only the request line/headers matter to this fake upstream, so
                // observe the read amount instead of treating any read as whole.
                let read = stream.read(&mut request).await.unwrap();
                assert!(read > 0, "client closed before sending a request");
                // Headers succeed; the declared body never completes. This
                // reproduces EOF/total-deadline failures after HTTP 200.
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n<metadata>").await.unwrap();
                if stall { tokio::time::sleep(std::time::Duration::from_secs(4)).await; }
            });
            let state = configured_state(&[(sources::FORGE,url.clone()),(sources::NEO,url.clone()),(sources::FABRIC,url)]).await;
            state.fetcher.store().set("fetcher", "request_timeout_secs", crate::config::ConfigValue::Integer(3)).await.unwrap();
            let response = get_loader_versions_handler(State(state), Path((loader.into(), "1.20.4".into())), Query(Default::default())).await;
            assert_eq!(response.status(), StatusCode::BAD_GATEWAY, "{loader}, stall={stall}");
            let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["error"], "upstream_body_error", "{body}");
            assert_eq!(body["loader"], loader);
            assert_eq!(body["timeout"], stall);
            upstream.abort();
        }
    }
}

#[tokio::test]
async fn test_modrinth_search_all_conditions_and_sorting() {
    let server = TestServer::start().await;
    let client = reqwest::Client::new();

    // A. 基础搜索 + 关键词
    let resp = client
        .get(format!("{}/api/modpacks/search?provider=modrinth&query=Cobblemon&limit=5", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let json: Value = resp.json().await.unwrap();
    let total = json["total"].as_u64().unwrap_or(0);
    let hits = json["hits"].as_array().unwrap();
    assert!(total > 0, "Modrinth should find Cobblemon");
    assert!(!hits.is_empty());
    assert!(hits[0]["download_count"].as_u64().unwrap_or(0) > 0, "Download count must be mapped");

    // B. 条件筛选: game_version=1.20.1 & loader=fabric
    let resp = client
        .get(format!("{}/api/modpacks/search?provider=modrinth&query=Cobblemon&game_version=1.20.1&loader=fabric&limit=3", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let json: Value = resp.json().await.unwrap();
    let hits = json["hits"].as_array().unwrap();
    assert!(!hits.is_empty());

    // C. 排序测试: 按下载量 downloads 降序排序
    let resp = client
        .get(format!("{}/api/modpacks/search?provider=modrinth&query=Cobblemon&sort_by=downloads&limit=5", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let json: Value = resp.json().await.unwrap();
    let hits = json["hits"].as_array().unwrap();
    if hits.len() >= 2 {
        let first_dl = hits[0]["download_count"].as_u64().unwrap_or(0);
        let second_dl = hits[1]["download_count"].as_u64().unwrap_or(0);
        assert!(first_dl >= second_dl, "Downloads sort must be descending: {} >= {}", first_dl, second_dl);
    }

    // D. 分页测试: offset & limit
    let resp_p1 = client
        .get(format!("{}/api/modpacks/search?provider=modrinth&query=Cobblemon&offset=0&limit=2", server.base_url))
        .send()
        .await
        .unwrap();
    let json_p1: Value = resp_p1.json().await.unwrap();
    let _id_1 = json_p1["hits"][0]["id"].as_str().unwrap();

    let resp_p2 = client
        .get(format!("{}/api/modpacks/search?provider=modrinth&query=Cobblemon&offset=1&limit=2", server.base_url))
        .send()
        .await
        .unwrap();
    let json_p2: Value = resp_p2.json().await.unwrap();
    let id_offset = json_p2["hits"][0]["id"].as_str().unwrap();

    assert_eq!(json_p1["hits"][1]["id"], id_offset, "Offset pagination must align");
}

#[tokio::test]
async fn test_curseforge_search_all_conditions_and_sorting() {
    let server = TestServer::start().await;
    let client = reqwest::Client::new();

    // A. 基础搜索 + 关键词
    let resp = client
        .get(format!("{}/api/modpacks/search?provider=curseforge&query=ATM9&limit=5", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let json: Value = resp.json().await.unwrap();
    let total = json["total"].as_u64().unwrap_or(0);
    let hits = json["hits"].as_array().unwrap();
    assert!(total > 0, "CurseForge should return results");
    assert!(!hits.is_empty());
    assert!(hits[0]["download_count"].as_u64().unwrap_or(0) > 0, "CurseForge download count must be non-zero");

    // B. 条件筛选: game_version=1.20.1 & loader=forge (ATM9 官方在 CF 标注为 Forge)
    let resp = client
        .get(format!("{}/api/modpacks/search?provider=curseforge&query=ATM9&game_version=1.20.1&loader=forge&limit=2", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let json: Value = resp.json().await.unwrap();
    let hits = json["hits"].as_array().unwrap();
    assert!(!hits.is_empty());

    // B2. 条件筛选: loader=neoforge 验证
    let resp_nf = client
        .get(format!("{}/api/modpacks/search?provider=curseforge&query=Better+MC&loader=neoforge&limit=2", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_nf.status(), reqwest::StatusCode::OK);
    let json_nf: Value = resp_nf.json().await.unwrap();
    assert!(!json_nf["hits"].as_array().unwrap().is_empty(), "NeoForge search must return hits");

    // C. 排序测试: 按下载量 downloads 降序排序
    let resp = client
        .get(format!("{}/api/modpacks/search?provider=curseforge&query=Create&sort_by=downloads&limit=5", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let json: Value = resp.json().await.unwrap();
    let hits = json["hits"].as_array().unwrap();
    if hits.len() >= 2 {
        let first_dl = hits[0]["download_count"].as_u64().unwrap_or(0);
        let second_dl = hits[1]["download_count"].as_u64().unwrap_or(0);
        assert!(first_dl >= second_dl, "CurseForge downloads sort must be descending: {} >= {}", first_dl, second_dl);
    }

    // D. 详情与 HTML 描述测试: 获取项目详情 /api/modpacks/curseforge/:id
    let first_id = hits[0]["raw_id"].as_str().unwrap();
    let resp_detail = client
        .get(format!("{}/api/modpacks/curseforge/{}", server.base_url, first_id))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_detail.status(), reqwest::StatusCode::OK);
    let json_detail: Value = resp_detail.json().await.unwrap();
    assert_eq!(json_detail["raw_id"].as_str().unwrap(), first_id);
    assert!(!json_detail["versions"].as_array().unwrap().is_empty(), "Modpack files/versions must be returned");
}

#[tokio::test]
async fn test_modpack_versions_and_changelog_endpoints() {
    let server = TestServer::start().await;
    let client = reqwest::Client::new();

    // 1. Modrinth: 获取 Cobblemon 版本列表与 Changelog
    // Cobblemon project slug = "cobblemon-fabric", raw_id = "5FFgwNNP"
    let resp_m_vers = client
        .get(format!("{}/api/modpacks/modrinth/5FFgwNNP/versions", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_m_vers.status(), reqwest::StatusCode::OK);
    let json_m_vers: Value = resp_m_vers.json().await.unwrap();
    assert!(json_m_vers.is_array());
    let m_vers_arr = json_m_vers.as_array().unwrap();
    assert!(!m_vers_arr.is_empty(), "Modrinth versions must not be empty");
    let first_m_ver = &m_vers_arr[0];
    let first_m_ver_id = first_m_ver["version_id"].as_str().unwrap();

    // 获取 Modrinth 该版本的 Changelog
    let resp_m_cl = client
        .get(format!("{}/api/modpacks/modrinth/5FFgwNNP/changelog/{}", server.base_url, first_m_ver_id))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_m_cl.status(), reqwest::StatusCode::OK);
    let json_m_cl: Value = resp_m_cl.json().await.unwrap();
    assert_eq!(json_m_cl["format"], "markdown");
    assert!(json_m_cl.get("changelog").is_some());

    // 2. CurseForge: 获取 832629 (ATM9 衍生包) 版本列表与文件 Changelog
    let resp_cf_vers = client
        .get(format!("{}/api/modpacks/curseforge/832629/versions", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_cf_vers.status(), reqwest::StatusCode::OK);
    let json_cf_vers: Value = resp_cf_vers.json().await.unwrap();
    assert!(json_cf_vers.is_array());
    let cf_vers_arr = json_cf_vers.as_array().unwrap();
    assert!(!cf_vers_arr.is_empty(), "CurseForge versions must not be empty");
    let first_cf_ver = &cf_vers_arr[0];
    let first_cf_file_id = first_cf_ver["version_id"].as_str().unwrap();

    // 获取 CurseForge 该文件的 Changelog
    let resp_cf_cl = client
        .get(format!("{}/api/modpacks/curseforge/832629/changelog/{}", server.base_url, first_cf_file_id))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_cf_cl.status(), reqwest::StatusCode::OK);
    let json_cf_cl: Value = resp_cf_cl.json().await.unwrap();
    assert_eq!(json_cf_cl["format"], "html");
    assert!(json_cf_cl.get("changelog").is_some());
}

#[tokio::test]
async fn configured_service_origins_are_used_at_request_time() {
    use crate::config::{ConfigStore, ConfigValue, ConfigurableComponent};
    use crate::jvm::{AdoptiumReleaseProvider, JvmReleaseProvider};
    let store = Arc::new(InMemoryConfigStore::new());
    store.register_schema("fetcher", crate::fetcher::ArtifactFetcherConfigDef.config_schema()).await.unwrap();
    let state = ModpackApiState::new(store.clone());
    let java = AdoptiumReleaseProvider::configured(store.clone());
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", upstream.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let app = Router::new()
            .route("/one/version/123", get(|| async { Json(json!({"changelog":"mirror one"})) }))
            .route("/two/version/123", get(|| async { Json(json!({"changelog":"mirror two"})) }))
            .route("/cf/mods/1/files/123/changelog", get(|h: reqwest::header::HeaderMap| async move {
                assert!(!h.contains_key("x-api-key")); Json(json!({"data":"selected file"}))
            }))
            .route("/jdk/assets/feature_releases/21/ga", get(|| async { Json(json!([{"release_name":"fixture-21", "binaries":[{"package":{"link":"https://example.invalid/jdk"}}]}])) }));
        axum::serve(upstream, app).await.unwrap();
    });
    store.set("fetcher", "curseforge_api_key", ConfigValue::String("test-only".into())).await.unwrap();
    for (provider, source, prefix, expected) in [("modrinth", sources::MR, "one", "mirror one"), ("modrinth", sources::MR, "two", "mirror two"), ("curseforge", sources::CF, "cf", "selected file")] {
        store.set("fetcher", source.0, ConfigValue::String(format!("{base}/{prefix}/"))).await.unwrap();
        let response = get_modpack_changelog_handler(State(state.clone()), Path((provider.into(), "1".into(), "123".into()))).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap()["changelog"], expected);
    }
    store.set("fetcher", sources::ADOPTIUM.0, ConfigValue::String(format!("{base}/jdk/"))).await.unwrap();
    assert_eq!(java.query_release(21, "linux", "x86_64").await.unwrap().full_version, "fixture-21");
    for invalid in ["file:///tmp/test", "https://user:key@example.org/path", "https://example.org/#fragment", "/path/relative", "http:///empty-authority", "https://@example.org", "https://example.org/foo bar"] {
        assert!(store.set("fetcher", sources::ADOPTIUM.0, ConfigValue::String(invalid.into())).await.is_err());
    }
    assert!(store.set("fetcher", sources::FABRIC_INSTALLER.0, ConfigValue::String("../installer".into())).await.is_err());
    task.abort();
}

#[tokio::test]
async fn non_secret_manifest_follows_cross_origin_redirect() {
    use axum::response::Redirect;
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mirror = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let manifest = format!("http://{}/start", origin.local_addr().unwrap());
    let target = format!("http://{}", mirror.local_addr().unwrap());
    let package = format!("{target}/package");
    let task = tokio::spawn(async move {
        let location = format!("{target}/manifest");
        let app = Router::new().route("/start", get(move || async move { Redirect::temporary(&location) }));
        axum::serve(origin, app).await.unwrap();
    });
    let upstream = tokio::spawn(async move {
        let app = Router::new().route("/manifest", get(move || async move {
            Json(json!({"versions":[{"id":"fixture","url":package}]}))
        })).route("/package", get(|| async {
            Json(json!({"downloads":{"server":{"url":"https://example.invalid/server.jar","sha1":"fixture"}}}))
        }));
        axum::serve(mirror, app).await.unwrap();
    });
    let state = configured_state(&[(sources::MOJANG, manifest)]).await;
    assert_eq!(state.fetcher.resolve_vanilla_server("fixture").await.unwrap().sha1, "fixture");
    task.abort();
    upstream.abort();
}
