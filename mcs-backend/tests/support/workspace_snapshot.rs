use super::*;
use futures_util::StreamExt;
use mcs_backend::application::Operation;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Error},
};

#[tokio::test]
async fn workspace_snapshot_and_stream() {
    let f = Fixture::new();
    let h = f.open().await;
    let path = "/api/workspace/snapshot?instance_id=beta";
    assert_eq!(h.raw(Method::GET, path).send().await.unwrap().status(), 401);
    let url = format!(
        "{}/api/workspace/stream?instance_id=beta",
        h.url.replace("http://", "ws://")
    );
    let request = |origin: Option<&str>, auth: bool| {
        let mut req = url.as_str().into_client_request().unwrap();
        if let Some(origin) = origin {
            req.headers_mut().insert("origin", origin.parse().unwrap());
        }
        if auth {
            req.headers_mut()
                .insert("cookie", "mcs_session=admin".parse().unwrap());
        }
        req
    };
    for (origin, auth, code) in [
        (None, true, 403),
        (Some("https://foreign.test"), true, 403),
        (Some(ORIGIN), false, 401),
    ] {
        assert!(
            matches!(connect_async(request(origin,auth)).await,Err(Error::Http(r)) if r.status()==code)
        );
    }
    let mut ws = connect_async(request(Some(ORIGIN), true)).await.unwrap().0;
    macro_rules! read_frame {
        ($socket:expr) => {{
            let msg = tokio::time::timeout(Duration::from_secs(6), $socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            serde_json::from_str::<Value>(msg.to_text().unwrap()).unwrap()
        }};
    }
    let empty = h.json(Method::GET, path, None, 200).await;
    assert_eq!(empty, read_frame!(ws));
    assert_eq!(empty["selected_instance_id"], Value::Null);
    assert_eq!(
        empty["instance_activity"],
        json!({"running":0,"blocked":0,"cleanup_pending":0})
    );
    assert!(tokio::time::timeout(Duration::from_millis(1600), ws.next())
        .await
        .is_err());
    h.register(f.registration("alpha")).await;
    let first = read_frame!(ws);
    assert_eq!(first["selected_instance_id"], "alpha");
    h.register(f.registration("beta")).await;
    drop(ws);

    let op = |instance: &str, source: &str, kind: &str, owner: Option<&str>| {
        let mut op = Operation::new(instance, "workspace", source, kind, "1");
        op.owner_sub = owner.map(str::to_owned);
        op
    };
    h.store
        .save_operation(op("beta", "life", "lifecycle_restart", None))
        .await
        .unwrap();
    for i in 0..5 {
        h.store
            .save_operation(op("beta", &i.to_string(), "mod_sync", Some(ACTOR)))
            .await
            .unwrap();
    }
    h.store
        .save_operation(op("alpha", "peer", "mod_sync", None))
        .await
        .unwrap();
    h.store
        .save_operation(op("beta", "server", "run", None))
        .await
        .unwrap();
    h.store
        .save_operation(op("beta", "other", "lifecycle_stop", Some("private")))
        .await
        .unwrap();
    let mut beta = h.store.get_instance("beta").await.unwrap();
    beta.metadata.launch_spec.env = (0..16)
        .map(|n| (format!("TEST_{n}"), n.to_string()))
        .collect();
    h.store.save_instance(beta).await.unwrap();
    let snap = h.json(Method::GET, path, None, 200).await;
    assert_eq!(
        snap["instances"],
        h.json(Method::GET, "/api/instances", None, 200).await
    );
    assert_eq!(snap["selected_instance_id"], "beta");
    assert_eq!(snap["global_activity"]["running"], 7);
    assert_eq!(snap["instance_activity"]["running"], 6);
    assert_eq!(snap["lifecycle_operation"]["source_id"], "life");
    let preview = snap["recent_operations"].as_array().unwrap();
    assert!(preview.iter().any(|op| op["kind"] == "run"));
    assert!(preview
        .iter()
        .all(|op| op["instance_id"] == "beta" && op["source_id"] != "other"));
    let mut ws = connect_async(request(Some(ORIGIN), true)).await.unwrap().0;
    // Reconnect receives the entire current view, not a delta from the old socket.
    assert_eq!(read_frame!(ws), snap);
    h.store
        .save_operation(op("beta", "private", "mod_sync", Some("private")))
        .await
        .unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(1600), ws.next())
        .await
        .is_err());
    h.store
        .save_operation(op("beta", "mine", "mod_sync", Some(ACTOR)))
        .await
        .unwrap();
    assert_eq!(read_frame!(ws), h.json(Method::GET, path, None, 200).await);
    drop(ws);
    h.close().await;
}

#[tokio::test]
async fn workspace_snapshot_idle_ping_and_revocation() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio_tungstenite::tungstenite::Message;
    struct Revocable(AtomicBool);
    #[async_trait::async_trait]
    impl Authenticator for Revocable {
        async fn authenticate(&self, session: &str) -> Result<Actor, AuthError> {
            if self.0.load(Ordering::SeqCst) {
                return Err(AuthError::Unauthorized);
            }
            FixtureAuth.authenticate(session).await
        }
    }
    let f = Fixture::new();
    let h = f.open().await;
    let auth = Arc::new(Revocable(AtomicBool::new(false)));
    let (url, server, shutdown) =
        serve(api::router(h.app.clone(), auth.clone(), ORIGIN.into())).await;
    let mut req = format!("{}/api/workspace/stream", url.replace("http://", "ws://"))
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("cookie", "mcs_session=admin".parse().unwrap());
    req.headers_mut().insert("origin", ORIGIN.parse().unwrap());
    let mut ws = connect_async(req).await.unwrap().0;
    assert!(ws.next().await.unwrap().unwrap().is_text());
    assert!(tokio::time::timeout(Duration::from_secs(25), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .is_ping());
    auth.0.store(true, Ordering::SeqCst);
    h.register(f.registration("must-not-send")).await;
    assert!(
        matches!(tokio::time::timeout(Duration::from_secs(4),ws.next()).await.unwrap().unwrap().unwrap(), Message::Close(Some(f)) if u16::from(f.code)==1008)
    );
    drop(ws);
    shutdown.send(()).unwrap();
    server.await.unwrap();
    h.close().await;
}
