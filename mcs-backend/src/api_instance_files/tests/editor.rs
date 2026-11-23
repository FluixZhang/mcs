use super::*;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

#[tokio::test]
async fn world_text_is_a_scoped_stopped_only_replacement() {
    let f = fixture().await;
    std::fs::create_dir(f.dir.join("world")).unwrap();
    let target = f.dir.join("world/data.txt");
    std::fs::write(&target, "before\r\n").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
    let (_, view) = scoped_request(&f, "GET", "/world/text?path=world/data.txt", None).await;
    assert_eq!(view["editable"], true);
    let change = json!({"path":"world/data.txt", "expected_revision":view["revision"], "content":"after\r\n"});
    assert_eq!(
        request(&f, "PUT", "/text", Some(change.clone())).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        ok(&f, "GET", "/text?path=world/data.txt", None).await["editable"],
        false
    );
    for (path, status) in [("data.txt", 403), ("world/../data.txt", 400)] {
        let mut other = change.clone();
        other["path"] = json!(path);
        assert_eq!(
            scoped_request(&f, "PUT", "/world/text", Some(other))
                .await
                .0
                .as_u16(),
            status
        );
    }
    std::fs::create_dir(f.dir.join("world/DIM-1")).unwrap();
    for lock in ["world/session.lock", "world/DIM-1/session.lock"] {
        std::fs::write(f.dir.join(lock), "☃").unwrap();
        let (s, view) = scoped_request(&f, "GET", &format!("/world/text?path={lock}"), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(view["editable"], false);
        let write = json!({"path":lock,"content":"broken","expected_revision":view["revision"]});
        assert_eq!(
            scoped_request(&f, "PUT", "/world/text", Some(write))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(std::fs::read_to_string(f.dir.join(lock)).unwrap(), "☃");
    }
    let mut i = f.store.get_instance("test").await.unwrap();
    for state in [InstanceState::Running, InstanceState::Crashed] {
        i.metadata.state = state;
        f.store.save_instance(i.clone()).await.unwrap();
        assert_eq!(
            scoped_request(&f, "PUT", "/world/text", Some(change.clone()))
                .await
                .0,
            StatusCode::CONFLICT
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "before\r\n");
    }
    i.metadata.state = InstanceState::Stopped;
    f.store.save_instance(i).await.unwrap();
    let save = || scoped_request(&f, "PUT", "/world/text", Some(change.clone()));
    let (one, two) = tokio::join!(save(), save());
    let mut statuses = [one.0.as_u16(), two.0.as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 409], "one revision cannot commit twice");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "after\r\n");
    assert_eq!(target.metadata().unwrap().mode() & 0o777, 0o640);
    symlink(&target, f.dir.join("world/link")).unwrap();
    assert_eq!(
        scoped_request(&f, "GET", "/world/text?path=world/link", None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o444)).unwrap();
    let (_, view) = scoped_request(&f, "GET", "/world/text?path=world/data.txt", None).await;
    assert_eq!(view["editable"], false);
    let mut denied = change;
    denied["expected_revision"] = view["revision"].clone();
    assert_eq!(
        scoped_request(&f, "PUT", "/world/text", Some(denied))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn nbt_edit_scopes_and_stale_snapshot_through_http() {
    let _isolate = NBT_HTTP_TEST.lock().await;
    let f = fixture().await;
    let original = [10, 0, 0, 1, 0, 1, b'x', 7, 0]; // named Byte inside root Compound
    for (dir, editor, other) in [("world", "world", "files"), ("data", "files", "world")] {
        let path = format!("{dir}/test.dat");
        std::fs::create_dir(f.dir.join(dir)).unwrap();
        std::fs::write(f.dir.join(&path), original).unwrap();
        let rev = directory(&f, dir).await["entries"][0]["revision"].clone();
        let query = format!(
            "nbt?path={path}&expected_revision={}",
            rev.as_str().unwrap()
        );
        let (status, snap) = scoped_request(&f, "GET", &format!("/{editor}/{query}"), None).await;
        assert_eq!(status, StatusCode::OK, "{snap}");
        assert_eq!(snap["editable"], true);
        if dir == "world" {
            assert_eq!(
                scoped_request(&f, "GET", &format!("/files/{query}"), None)
                    .await
                    .1["editable"],
                false
            );
        }
        let payload = json!({"path":path,"expected_revision":rev,"snapshot":snap["snapshot"],"node":snap["page"]["children"][0]["id"],"value":"9"});
        assert_eq!(
            scoped_request(&f, "PUT", &format!("/{other}/nbt"), Some(payload.clone()))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let route = format!("/{editor}/nbt");
        let (s, v) = scoped_request(&f, "PUT", &route, Some(payload.clone())).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_ne!(v["revision"], rev);
        assert_eq!(
            std::fs::read(f.dir.join(path)).unwrap(),
            [10, 0, 0, 1, 0, 1, b'x', 9, 0]
        );
        assert_eq!(
            scoped_request(&f, "PUT", &route, Some(payload)).await.0,
            StatusCode::CONFLICT
        );
    }
    let backups = std::fs::read_dir(f.dir.join(".mcs/file-editor")).unwrap();
    for backup in backups {
        assert!(std::fs::read(backup.unwrap().path())
            .unwrap()
            .ends_with(&original));
    }
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn world_structure_edits_use_the_same_stop_scope_and_revision_guards() {
    let _isolate = NBT_HTTP_TEST.lock().await;
    let f = fixture().await;
    std::fs::create_dir(f.dir.join("world")).unwrap();
    let target = f.dir.join("world/t.dat");
    let empty = [10, 0, 0, 0]; // named root compound, no children
    std::fs::write(&target, empty).unwrap();
    let rev = directory(&f, "world").await["entries"][0]["revision"].clone();
    let url = format!("/world/nbt?path=world/t.dat&expected_revision={}", rev.as_str().unwrap());
    let (status, view) = scoped_request(&f, "GET", &url, None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let insert = json!({"op":"insert", "path":"world/t.dat", "expected_revision":rev, "snapshot":view["snapshot"], "node":0, "tag":"String", "name":"x", "value":"v"});
    assert_eq!(scoped_request(&f, "PUT", "/files/nbt", Some(insert.clone())).await.0, StatusCode::FORBIDDEN);
    let mut instance = f.store.get_instance("test").await.unwrap();
    instance.metadata.state = InstanceState::Running;
    f.store.save_instance(instance.clone()).await.unwrap();
    assert_eq!(scoped_request(&f, "PUT", "/world/nbt", Some(insert.clone())).await.0, StatusCode::CONFLICT);
    assert_eq!(std::fs::read(&target).unwrap(), empty);
    instance.metadata.state = InstanceState::Stopped;
    f.store.save_instance(instance).await.unwrap();
    let (status, result) = scoped_request(&f, "PUT", "/world/nbt", Some(insert.clone())).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let saved = [10, 0, 0, 8, 0, 1, b'x', 0, 1, b'v', 0];
    assert_eq!(std::fs::read(&target).unwrap(), saved);
    assert_eq!(scoped_request(&f, "PUT", "/world/nbt", Some(insert)).await.0, StatusCode::CONFLICT);
    assert_eq!(std::fs::read(&target).unwrap(), saved);
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn stopped_file_operation_excludes_start_until_work_finishes() {
    let f = fixture().await;
    let pin = f.app.pin_mod_write_instance("test").await.unwrap();
    f.app
        .mod_files_write("test", &pin, |_| async {
            let start =
                tokio::time::timeout(Duration::from_secs(2), f.app.start("test", "test")).await;
            assert!(matches!(start, Ok(Err(AppError::Conflict(_)))));
            Ok::<_, Error>(())
        })
        .await
        .unwrap();
    f.app.shutdown().await.unwrap();
}
