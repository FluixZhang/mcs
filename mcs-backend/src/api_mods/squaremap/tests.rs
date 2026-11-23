use super::*;
use crate::{
    auth::{self, Actor, AuthError, Authenticator},
    catalog::Catalog,
};
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use tower::ServiceExt;

struct Auth;
#[async_trait::async_trait]
impl Authenticator for Auth {
    async fn authenticate(&self, session: &str) -> Result<Actor, AuthError> {
        if session == "fixture" {
            Ok(Actor {
                sub: "test".into(),
                username: "test".into(),
            })
        } else {
            Err(AuthError::Unauthorized)
        }
    }
}
fn fixture_catalog(rows: Value) -> Catalog {
    Catalog::acquisition_fixture(&[
        (
            "/project/PFb7ZqK6",
            json!({"id":"PFb7ZqK6","project_type":"mod","server_side":"required"}),
        ),
        (
            "/project/PFb7ZqK6/version?game_versions=%5B%221.20.1%22%5D&loaders=%5B%22fabric%22%5D",
            rows,
        ),
    ])
}
fn router(app: Arc<Application>, catalog: Catalog) -> Router {
    auth::protected_router(
        Router::new()
            .route("/api/instances/:id/mods/squaremap-release", get(release))
            .with_state(Arc::new(SquaremapState { app, catalog })),
        Arc::new(Auth),
        "http://localhost:3000".into(),
    )
}
async fn request(router: Router, path: &str, cookie: bool) -> (StatusCode, Value) {
    let mut request = Request::builder().uri(path);
    if cookie {
        request = request.header("cookie", "mcs_session=fixture");
    }
    let response = router
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn squaremap_route_auth_instance_context_and_get_is_read_only() {
    let (_base, app, _store, temp) = crate::api_mods::tests::http_fixture().await;
    let version = json!({"id":"ExactV","project_id":"PFb7ZqK6","game_versions":["1.20.1"],"loaders":["fabric"],
        "version_type":"release","version_number":"1.3.0"});
    let routes = router(app.clone(), fixture_catalog(json!([version])));
    let path = "/api/instances/inst/mods/squaremap-release";
    // Includes production route wiring beneath the common authentication boundary.
    let production =
        crate::api_mods::router(app.clone(), Arc::new(Auth), "http://localhost:3000".into());
    assert_eq!(
        request(production, path, false).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(routes.clone(), path, false).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(
            routes.clone(),
            "/api/instances/missing/mods/squaremap-release",
            true
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let before = app.events("inst", 100).await.unwrap().len();
    let mods = temp.path().join("instances/inst/mods");
    let files_before: Vec<_> = std::fs::read_dir(&mods)
        .unwrap()
        .map(|e| {
            let p = e.unwrap().path();
            (p.clone(), std::fs::read(p).unwrap())
        })
        .collect();
    let (status, body) = request(routes.clone(), path, true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "available");
    assert_eq!(body["instance_id"], "inst");
    assert_eq!(body["mc_version"], "1.20.1");
    assert_eq!(body["loader"], "fabric");
    assert_eq!(body["release"]["version_id"], "ExactV");
    assert_eq!(
        request(routes, &format!("{path}?game_version=1.21"), true)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    for (path, bytes) in files_before {
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
    assert_eq!(std::fs::read_dir(mods).unwrap().count(), 3);
    assert!(!temp
        .path()
        .join("instances/inst/.mcs/mod-metadata")
        .exists());
    assert_eq!(app.events("inst", 100).await.unwrap().len(), before);
}

#[tokio::test]
async fn squaremap_route_empty_is_success_but_upstream_failure_is_not() {
    let (_base, app, _store, _temp) = crate::api_mods::tests::http_fixture().await;
    let path = "/api/instances/inst/mods/squaremap-release";
    let (status, body) = request(router(app.clone(), fixture_catalog(json!([]))), path, true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "no_compatible_release");
    let (status, body) = request(router(app, Catalog::acquisition_fixture(&[])), path, true).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"], "catalog_rate_limited");
    assert!(body.get("status").is_none());
}
