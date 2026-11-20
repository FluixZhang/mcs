use crate::{
    api_messages::router,
    application::{
        AppError, Application, ApplicationConfig, ApplicationStore, ProcessInspector, SqliteStore,
        StoredInstance,
    },
    auth::{Actor, AuthError, Authenticator},
    installer::LaunchSpec,
    instance::{InstanceMetadata, InstanceState},
};
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};
use tower::ServiceExt;
struct Inspector;
impl ProcessInspector for Inspector {
    fn ensure_stopped(&self, _: &std::path::Path) -> Result<(), AppError> {
        Ok(())
    }
    fn identity(&self, _: u32) -> Option<String> {
        None
    }
}
struct Auth;
#[async_trait::async_trait]
impl Authenticator for Auth {
    async fn authenticate(&self, _: &str) -> Result<Actor, AuthError> {
        Ok(Actor {
            sub: "user:test".into(),
            username: "test".into(),
        })
    }
}
async fn fixture() -> (Arc<Application>, tempfile::TempDir) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let dir = root.join("instances/srv");
    std::fs::create_dir_all(&dir).unwrap();
    let java = root.join("java");
    std::fs::create_dir(&java).unwrap();
    let config = ApplicationConfig {
        database_path: root.join("state/db.sqlite"),
        instances_root: root.join("instances"),
        java_roots: vec![java.clone()],
    };
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    store
        .insert_instance(StoredInstance {
            metadata: InstanceMetadata {
                id: "srv".into(),
                name: "srv".into(),
                mc_version: "1.20.1".into(),
                loader: None,
                loader_version: None,
                instance_dir: dir.clone(),
                launch_spec: LaunchSpec {
                    working_dir: dir,
                    java_path: java.join("java"),
                    jvm_args: vec![],
                    env: HashMap::new(),
                },
                jvm_options: None,
                state: InstanceState::Stopped,
                pid: None,
                modpack_info: None,
                created_at: "1".into(),
                updated_at: "1".into(),
            },
            last_error: None,
            recovery_required: false,
        })
        .await
        .unwrap();
    let app = Application::initialize_with_inspector(config, store, Arc::new(Inspector))
        .await
        .unwrap();
    (app, temp)
}
#[tokio::test]
async fn delete_message_archive_is_protected_scoped_and_serialized() {
    let (app, temp) = fixture().await;
    let router = router(app, Arc::new(Auth), "http://localhost:3000".into());
    let dir = temp.path().join("instances/srv");
    drop(crate::messages::MessageWriter::create(&dir, "1000").unwrap());
    drop(crate::messages::MessageWriter::create(&dir, "1000-2").unwrap());
    let delete = |instance: &str, run: &str, auth, csrf| {
        let path = format!("/api/instances/{instance}/messages/runs/{run}");
        router.clone().oneshot(request("DELETE", &path, Value::Null, auth, csrf))
    };
    for (instance, run, auth, csrf, expected) in [
        ("srv", "1000", false, false, StatusCode::UNAUTHORIZED),
        ("srv", "1000", true, false, StatusCode::FORBIDDEN),
        ("srv", "..%2F1000", true, true, StatusCode::BAD_REQUEST),
        ("ghost", "1000", true, true, StatusCode::NOT_FOUND),
    ] {
        assert_eq!(delete(instance, run, auth, csrf).await.unwrap().status(), expected);
    }
    let (first, second) = tokio::join!(delete("srv", "1000", true, true), delete("srv", "1000", true, true));
    let mut statuses = [first.unwrap().status().as_u16(), second.unwrap().status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [204, 404]);
    assert_eq!(crate::messages::history(&dir).unwrap().into_iter().map(|r| r.run_id).collect::<Vec<_>>(), ["1000-2"]);
}
fn request(
    method: &str,
    path: &str,
    body: Value,
    authenticated: bool,
    csrf: bool,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("Content-Type", "application/json");
    if authenticated {
        builder = builder.header("Cookie", "auth_session=test");
    }
    if csrf {
        builder = builder
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1");
    }
    builder
        .body(if method == "GET" {
            Body::empty()
        } else {
            Body::from(body.to_string())
        })
        .unwrap()
}
#[tokio::test]
async fn messages_api_auth_csrf_configuration_history_and_stopped_send() {
    let (app, temp) = fixture().await;
    let router = router(app.clone(), Arc::new(Auth), "http://localhost:3000".into());
    for path in [
        "/api/instances/srv/messages",
        "/api/instances/srv/messages/config",
        "/api/instances/srv/messages/runs",
        "/api/instances/srv/messages/ws",
    ] {
        let response = router
            .clone()
            .oneshot(request("GET", path, Value::Null, false, false))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let response = router
        .clone()
        .oneshot(request(
            "POST",
            "/api/instances/srv/messages",
            json!({"message":"hello"}),
            true,
            false,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = router
        .clone()
        .oneshot(request(
            "POST",
            "/api/instances/srv/messages",
            json!({"message":"hello"}),
            true,
            true,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let response = router
        .clone()
        .oneshot(request(
            "POST",
            "/api/instances/srv/messages",
            json!({"message":"hello\nstop"}),
            true,
            true,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = router
        .clone()
        .oneshot(request(
            "GET",
            "/api/instances/ghost/messages",
            Value::Null,
            true,
            false,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = router
        .clone()
        .oneshot(request(
            "GET",
            "/api/instances/srv/messages/config",
            Value::Null,
            true,
            false,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let config: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(config["retention_runs"], 10);
    assert_eq!(config["max_total_bytes"], 104857600);
    let config = json!({"retention_runs":3,"max_total_bytes":2097152,"batch_interval_ms":500});
    let response = router
        .clone()
        .oneshot(request(
            "PUT",
            "/api/instances/srv/messages/config",
            config.clone(),
            true,
            true,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        serde_json::to_value(crate::messages::config(&temp.path().join("instances/srv")).unwrap())
            .unwrap(),
        config
    );
    let mut invalid = config;
    invalid["retention_runs"] = json!(0);
    let response = router
        .clone()
        .oneshot(request(
            "PUT",
            "/api/instances/srv/messages/config",
            invalid,
            true,
            true,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let dir = temp.path().join("instances/srv");
    let mut archive = crate::messages::MessageWriter::create(&dir, "1000").unwrap();
    let message=crate::messages::from_event(json!({"type":"event","event":"chat","timestamp":1,"player":{"uuid":"id","name":"Alex"},"message":"archived"})).unwrap();
    archive
        .append(crate::messages::MessageBatch {
            messages: vec![message],
            dropped: 0,
        })
        .unwrap();
    let response = router
        .oneshot(request(
            "GET",
            "/api/instances/srv/messages?run_id=1000",
            Value::Null,
            true,
            false,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(body["batches"][0]["messages"][0]["text"], "archived");
    assert_eq!(body["status"]["supported"], false);
    assert_eq!(body["status"]["event_capabilities"]["chat"], false);
    assert_eq!(body["status"]["can_send"], false);
}
