use super::*;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[derive(Clone)]
struct MockMojang {
    base: String,
    package_hits: Arc<AtomicUsize>,
}

async fn mock_manifest(State(mock): State<MockMojang>) -> Json<Value> {
    Json(json!({
        "latest": { "release": "26.3", "snapshot": "26.3" },
        "versions": [
            { "id": "26.3", "type": "release", "url": format!("{}/pkg/26.3", mock.base) },
            { "id": "1.12.2", "type": "release", "url": format!("{}/pkg/1.12.2", mock.base) },
            { "id": "9.9.9", "type": "release", "url": format!("{}/pkg/9.9.9", mock.base) }
        ]
    }))
}

async fn mock_package(
    State(mock): State<MockMojang>,
    Path(id): Path<String>,
) -> Response {
    mock.package_hits.fetch_add(1, Ordering::SeqCst);
    match id.as_str() {
        // Modern release: Mojang declares the authoritative Java major.
        "26.3" => {
            Json(json!({ "id": "26.3", "javaVersion": { "majorVersion": 25 } }))
                .into_response()
        }
        // Old release that predates `javaVersion`.
        "1.12.2" => Json(json!({ "id": "1.12.2" })).into_response(),
        // Simulates an upstream package failure.
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "boom" })),
        )
            .into_response(),
    }
}

struct MockServer {
    base_url: String,
    package_hits: Arc<AtomicUsize>,
    _shutdown: oneshot::Sender<()>,
}

async fn start_mock_mojang() -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let base_url = format!("http://{}", addr);
    let package_hits = Arc::new(AtomicUsize::new(0));
    let mock = MockMojang { base: base_url.clone(), package_hits: package_hits.clone() };
    let app = Router::new()
        .route("/mc/game/version_manifest_v2.json", get(mock_manifest))
        .route("/pkg/:id", get(mock_package))
        .with_state(mock);
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await
            .unwrap();
    });
    MockServer { base_url, package_hits, _shutdown: tx }
}

fn manifest_url(mock: &MockServer) -> String {
    format!("{}/mc/game/version_manifest_v2.json", mock.base_url)
}

struct ApiServer {
    base_url: String,
    _shutdown: oneshot::Sender<()>,
}

async fn start_api(manifest_url: String) -> ApiServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let base_url = format!("http://{}", addr);
    let state = super::api_modpack_tests::configured_state(&[(sources::MOJANG, manifest_url)]).await;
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
    ApiServer { base_url, _shutdown: tx }
}

async fn get_java(api: &ApiServer, mc_version: &str) -> (reqwest::StatusCode, Value) {
    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{}/api/mc/versions/{}/java", api.base_url, mc_version))
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let body = resp.json().await.unwrap_or(Value::Null);
    (status, body)
}

#[tokio::test]
async fn mojang_java_version_is_authoritative() {
    let mock = start_mock_mojang().await;
    let api = start_api(manifest_url(&mock)).await;
    let (status, body) = get_java(&api, "26.3").await;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(
        body,
        json!({ "mc_version": "26.3", "java_major": 25, "source": "mojang" })
    );
}

#[tokio::test]
async fn old_version_falls_back_to_rule_engine() {
    let mock = start_mock_mojang().await;
    let api = start_api(manifest_url(&mock)).await;
    let (status, body) = get_java(&api, "1.12.2").await;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(
        body,
        json!({ "mc_version": "1.12.2", "java_major": 8, "source": "rule_fallback" })
    );
}

#[tokio::test]
async fn unknown_version_id_is_404() {
    let mock = start_mock_mojang().await;
    let api = start_api(manifest_url(&mock)).await;
    let (status, body) = get_java(&api, "does-not-exist").await;
    assert_eq!(status, reqwest::StatusCode::NOT_FOUND);
    assert_eq!(body, json!({ "error": "unknown_mc_version", "mc_version": "does-not-exist" }));
    assert!(body.get("java_major").is_none());
}

#[tokio::test]
async fn upstream_error_never_fabricates_value() {
    let mock = start_mock_mojang().await;
    let api = start_api(manifest_url(&mock)).await;
    let (status, body) = get_java(&api, "9.9.9").await;
    assert_eq!(status, reqwest::StatusCode::BAD_GATEWAY);
    assert_eq!(body.get("error").and_then(Value::as_str), Some("upstream_error"));
    assert!(body.get("java_major").is_none());
    assert!(body.get("source").is_none());
}

#[tokio::test]
async fn successful_lookup_is_cached() {
    let mock = start_mock_mojang().await;
    let api = start_api(manifest_url(&mock)).await;
    let (first_status, first) = get_java(&api, "26.3").await;
    let (second_status, second) = get_java(&api, "26.3").await;
    assert_eq!(first_status, reqwest::StatusCode::OK);
    assert_eq!(second_status, reqwest::StatusCode::OK);
    assert_eq!(first, second);
    assert_eq!(
        mock.package_hits.load(Ordering::SeqCst),
        1,
        "the second lookup must be served from the in-process cache"
    );
}
