use super::*;
use crate::application::{operation::Issue, Operation, OperationStatus};
use futures_util::StreamExt;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Error},
};

#[tokio::test]
async fn mods_status_handshake_frames_and_detail_only_change() {
    let (base, app, store, _dir) = crate::api_mods::tests::http_fixture().await;
    let request = |id: &str, origin: Option<&str>, cookie: bool| {
        let mut req = format!(
            "{}/api/instances/{id}/mods/status/stream",
            base.replace("http://", "ws://")
        )
        .into_client_request()
        .unwrap();
        if let Some(o) = origin {
            req.headers_mut().insert("origin", o.parse().unwrap());
        }
        if cookie {
            req.headers_mut()
                .insert("cookie", "mcs_session=test".parse().unwrap());
        }
        req
    };
    let origin = Some("http://localhost:3000");
    for (id, o, cookie, status) in [
        ("inst", origin, false, 401),
        ("inst", None, true, 403),
        ("inst", Some("https://invalid.test"), true, 403),
        ("missing", origin, true, 404),
    ] {
        assert!(
            matches!(connect_async(request(id,o,cookie)).await,Err(Error::Http(r)) if r.status()==status)
        );
    }
    let mut socket = connect_async(request("inst", origin, true))
        .await
        .unwrap()
        .0;
    macro_rules! frame {
        () => {{
            let msg = tokio::time::timeout(Duration::from_secs(5), socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            serde_json::from_str::<serde_json::Value>(msg.to_text().unwrap()).unwrap()
        }};
    }
    let initial = frame!();
    assert_eq!(
        initial,
        json!({"type":"mods_status","revisions":{"sync":0,"tasks":0,"batch":0,"mutations":0,"upgrade":0,"inventory":0}})
    );
    let mut private = Operation::new("inst", "fixture", "private", "mod_delete", "1");
    private.owner_sub = Some("other".into());
    store.save_operation(private).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(1300), socket.next())
            .await
            .is_err()
    );
    let mut op = Operation::new("inst", "fixture", "public", "mod_disable", "1");
    store.save_operation(op.clone()).await.unwrap();
    let first = frame!();
    assert_eq!(first["revisions"]["mutations"], 1);
    op.status = OperationStatus::Blocked;
    op.blockers.push(Issue {
        code: "test".into(),
        payload: json!({}),
    });
    store.save_operation(op.clone()).await.unwrap();
    assert_eq!(frame!()["revisions"]["mutations"], 2);
    app.record_mod_event(
        "inst",
        "fixture_detail",
        "changed file",
        None,
        json!({"unified_operation_id":op.id,"file":"secret.jar"}),
    )
    .await
    .unwrap();
    let detail = frame!();
    assert_eq!(detail["revisions"]["mutations"], 3);
    assert!(!detail.to_string().contains("secret"));
    let dir = app
        .mod_status_instance("inst", "user:test")
        .await
        .unwrap()
        .0
        .metadata
        .instance_dir;
    std::fs::write(dir.join("mods/new.jar"), b"not a jar; never parsed").unwrap();
    assert_eq!(frame!()["revisions"]["inventory"], 1);
    let upgrade_dir = Directory::operation(&dir, operation_dir::UPGRADE, true)
        .unwrap()
        .unwrap();
    upgrade_dir
        .write(
            OPERATION_LATEST,
            &json!({"id":"test-status","analysis":"do not expose"}),
            4096,
        )
        .unwrap();
    let upgrade = frame!();
    assert_eq!(upgrade["revisions"]["upgrade"], 1);
    assert!(!upgrade.to_string().contains("do not expose"));
    let sync_dir = Directory::operation(&dir, operation_dir::SYNC, true)
        .unwrap()
        .unwrap();
    sync_dir
        .write(OPERATION_LATEST, &json!({"phase":"test"}), 4096)
        .unwrap();
    assert_eq!(frame!()["revisions"]["sync"], 1);
    drop(socket);
    app.shutdown().await.unwrap();
}

#[test]
fn mods_status_shares_views_only_for_matching_instance_and_subject() {
    let hub = Hub::default();
    let a = hub.view(("a".into(), "owner".into()));
    let same = hub.view(("a".into(), "owner".into()));
    assert!(Arc::ptr_eq(&a, &same));
    let other = hub.view(("a".into(), "peer".into()));
    assert!(!Arc::ptr_eq(&a, &other));
    let b = hub.view(("b".into(), "owner".into()));
    hub.inventory("a");
    assert_eq!(b.inventory.load(Ordering::Relaxed), 0);
    assert_eq!(other.inventory.load(Ordering::Relaxed), 1);
    let weak = Arc::downgrade(&a);
    drop(a);
    drop(same);
    assert!(weak.upgrade().is_none());
}

#[tokio::test]
async fn mods_status_idle_ping_then_revocation_blocks_next_frame() {
    use std::sync::atomic::AtomicBool;
    struct Revocable(AtomicBool);
    #[async_trait::async_trait]
    impl Authenticator for Revocable {
        async fn authenticate(&self, _: &str) -> Result<auth::Actor, auth::AuthError> {
            if !self.0.load(Ordering::Relaxed) {
                return Err(auth::AuthError::Unauthorized);
            }
            Ok(auth::Actor {
                sub: "test".into(),
                username: "test".into(),
            })
        }
    }
    let (_, app, _, _dir) = crate::api_mods::tests::http_fixture().await;
    let auth = Arc::new(Revocable(AtomicBool::new(true)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = router(app.clone(), auth.clone(), "http://local.test".into());
    let server = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    let mut req = format!("ws://{addr}/api/instances/inst/mods/status/stream")
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("cookie", "mcs_session=test".parse().unwrap());
    req.headers_mut()
        .insert("origin", "http://local.test".parse().unwrap());
    let mut socket = connect_async(req).await.unwrap().0;
    assert!(socket.next().await.unwrap().unwrap().is_text());
    assert!(tokio::time::timeout(Duration::from_secs(24), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .is_ping());
    auth.0.store(false, Ordering::Relaxed);
    app.mod_status.inventory("inst");
    assert!(
        matches!(tokio::time::timeout(Duration::from_secs(4),socket.next()).await.unwrap().unwrap().unwrap(),tokio_tungstenite::tungstenite::Message::Close(Some(f)) if u16::from(f.code)==1008)
    );
    server.abort();
    app.shutdown().await.unwrap();
}
