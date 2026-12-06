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

#[tokio::test]
async fn external_mcc_chunk_is_editable_through_region_slot_and_directly() {
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write;
    let _isolate = NBT_HTTP_TEST.lock().await;
    let f = fixture().await;
    let region_dir = f.dir.join("world/DIM-1/region");
    std::fs::create_dir_all(&region_dir).unwrap();

    let zlib = |raw: &[u8]| {
        let mut w = ZlibEncoder::new(Vec::new(), Compression::fast());
        w.write_all(raw).unwrap();
        w.finish().unwrap()
    };
    let slot0_raw = [10, 0, 0, 3, 0, 1, b'x', 0, 0, 0, 42, 0];
    let slot1_raw = [
        10, 0, 0,
        9, 0, 8, b'E', b'n', b't', b'i', b't', b'i', b'e', b's',
        10, 0, 0, 0, 2,
        3, 0, 2, b'i', b'd', 0, 0, 0, 1, 0,
        3, 0, 2, b'i', b'd', 0, 0, 0, 2, 0,
        0,
    ];
    let slot0_z = zlib(&slot0_raw);
    let slot1_z = zlib(&slot1_raw);

    // Region with 2 slots: slot 0 inline (sector 2), slot 1 external .mcc (sector 3 -> c.1.0.mcc).
    let mut mca = vec![0u8; 16384];
    mca[0..4].copy_from_slice(&((2u32 << 8) | 1).to_be_bytes());
    mca[4..8].copy_from_slice(&((3u32 << 8) | 1).to_be_bytes());
    mca[8192..8196].copy_from_slice(&(1 + slot0_z.len() as u32).to_be_bytes());
    mca[8196] = 2;
    mca[8197..8197 + slot0_z.len()].copy_from_slice(&slot0_z);
    mca[12288..12292].copy_from_slice(&1u32.to_be_bytes());
    mca[12292] = 130; // external zlib

    let mca_path = "world/DIM-1/region/r.0.0.mca";
    let mcc_path = "world/DIM-1/region/c.1.0.mcc";
    std::fs::write(f.dir.join(mca_path), &mca).unwrap();
    std::fs::write(f.dir.join(mcc_path), &slot1_z).unwrap();

    let dir_entries = directory(&f, "world/DIM-1/region").await["entries"]
        .as_array()
        .unwrap()
        .clone();
    let mca_rev = dir_entries
        .iter()
        .find(|e| e["name"] == "r.0.0.mca")
        .unwrap()["revision"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, index) = scoped_request(
        &f,
        "GET",
        &format!("/world/nbt?path={mca_path}&expected_revision={mca_rev}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{index}");
    let idx_snap = index["snapshot"].as_str().unwrap().to_string();

    let (status, slot0) = scoped_request(
        &f,
        "GET",
        &format!("/world/nbt?path={mca_path}&expected_revision={mca_rev}&snapshot={idx_snap}&chunk=0"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{slot0}");
    assert_eq!(slot0["editable"], true);
    assert_eq!(slot0["metadata"]["chunk"]["external"], false);

    let (status, slot1) = scoped_request(
        &f,
        "GET",
        &format!("/world/nbt?path={mca_path}&expected_revision={mca_rev}&snapshot={idx_snap}&chunk=1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{slot1}");
    assert_eq!(slot1["editable"], true);
    assert_eq!(slot1["metadata"]["chunk"]["external"], true);

    // Generic /files/nbt scope must still keep world external chunks read-only.
    let (status, ro_slot1) = scoped_request(
        &f,
        "GET",
        &format!("/files/nbt?path={mca_path}&expected_revision={mca_rev}&snapshot={idx_snap}&chunk=1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ro_slot1}");
    assert_eq!(ro_slot1["editable"], false);

    // Expand Entities list in slot 1 and delete the first Compound.
    let slot1_snap = slot1["snapshot"].as_str().unwrap().to_string();
    let list_id = slot1["page"]["children"][0]["id"].as_u64().unwrap();
    let (status, list_page) = scoped_request(
        &f,
        "GET",
        &format!("/world/nbt?path={mca_path}&expected_revision={mca_rev}&snapshot={slot1_snap}&node={list_id}&offset=0&limit=100"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list_page}");
    assert_eq!(list_page["editable"], true);
    let comp_id = list_page["page"]["children"][0]["id"].as_u64().unwrap();

    let remove = json!({
        "op": "remove",
        "path": mca_path,
        "expected_revision": mca_rev,
        "snapshot": slot1_snap,
        "node": comp_id,
    });
    assert_eq!(
        scoped_request(&f, "PUT", "/files/nbt", Some(remove.clone())).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, saved) = scoped_request(&f, "PUT", "/world/nbt", Some(remove.clone())).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert!(saved["revision"].as_str().is_some_and(|r| !r.is_empty()));
    // Region file itself was not rewritten; companion .mcc was replaced and backed up.
    assert_eq!(std::fs::read(f.dir.join(mca_path)).unwrap(), mca);
    assert_ne!(std::fs::read(f.dir.join(mcc_path)).unwrap(), slot1_z);
    // Stale snapshot must now be rejected because c.1.0.mcc changed.
    assert_eq!(
        scoped_request(&f, "PUT", "/world/nbt", Some(remove)).await.0,
        StatusCode::CONFLICT
    );

    // Re-read slot 1 via fresh index and confirm only 1 Compound remains.
    let (_, index2) = scoped_request(
        &f,
        "GET",
        &format!("/world/nbt?path={mca_path}&expected_revision={mca_rev}"),
        None,
    )
    .await;
    let (_, slot1_after) = scoped_request(
        &f,
        "GET",
        &format!(
            "/world/nbt?path={mca_path}&expected_revision={mca_rev}&snapshot={}&chunk=1",
            index2["snapshot"].as_str().unwrap()
        ),
        None,
    )
    .await;
    assert_eq!(slot1_after["page"]["children"][0]["count"], 1);
    assert_eq!(slot1_after["editable"], true);

    // Opening c.1.0.mcc directly in world editor also defaults to nbt and allows edits.
    let dir_after = directory(&f, "world/DIM-1/region").await["entries"]
        .as_array()
        .unwrap()
        .clone();
    let mcc_entry = dir_after.iter().find(|e| e["name"] == "c.1.0.mcc").unwrap();
    assert_eq!(mcc_entry["default_viewer"], "nbt");
    let mcc_rev = mcc_entry["revision"].as_str().unwrap();
    let (status, direct) = scoped_request(
        &f,
        "GET",
        &format!("/world/nbt?path={mcc_path}&expected_revision={mcc_rev}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct}");
    assert_eq!(direct["editable"], true);
    let direct_snap = direct["snapshot"].as_str().unwrap();
    let direct_list_id = direct["page"]["children"][0]["id"].as_u64().unwrap();
    let (_, direct_list) = scoped_request(
        &f,
        "GET",
        &format!("/world/nbt?path={mcc_path}&expected_revision={mcc_rev}&snapshot={direct_snap}&node={direct_list_id}&offset=0&limit=100"),
        None,
    )
    .await;
    let remaining_comp = direct_list["page"]["children"][0]["id"].as_u64().unwrap();
    let (status, direct_saved) = scoped_request(
        &f,
        "PUT",
        "/world/nbt",
        Some(json!({
            "op": "remove",
            "path": mcc_path,
            "expected_revision": mcc_rev,
            "snapshot": direct_snap,
            "node": remaining_comp,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct_saved}");

    // Delete the external chunk slot (slot 1) via region index: clears header AND unlinks c.1.0.mcc.
    let (status, idx_before_del) = scoped_request(
        &f,
        "GET",
        &format!("/world/nbt?path={mca_path}&expected_revision={mca_rev}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{idx_before_del}");
    assert_eq!(idx_before_del["editable"], true);
    let del_ext = json!({
        "op": "delete_chunk",
        "path": mca_path,
        "expected_revision": mca_rev,
        "snapshot": idx_before_del["snapshot"],
        "chunk": 1,
    });
    assert_eq!(
        scoped_request(&f, "PUT", "/files/nbt", Some(del_ext.clone())).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, del_ext_res) = scoped_request(&f, "PUT", "/world/nbt", Some(del_ext.clone())).await;
    assert_eq!(status, StatusCode::OK, "{del_ext_res}");
    assert!(!f.dir.join(mcc_path).exists(), "external .mcc should be removed with its slot");
    assert_eq!(
        scoped_request(&f, "PUT", "/world/nbt", Some(del_ext)).await.0,
        StatusCode::CONFLICT
    );

    // Re-read region index: only slot 0 remains, then delete slot 0 too.
    let mca_rev2 = del_ext_res["revision"].as_str().unwrap();
    let (status, idx_after_del1) = scoped_request(
        &f,
        "GET",
        &format!("/world/nbt?path={mca_path}&expected_revision={mca_rev2}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{idx_after_del1}");
    let remaining_chunks = idx_after_del1["chunks"].as_array().unwrap();
    assert_eq!(remaining_chunks.len(), 1);
    assert_eq!(remaining_chunks[0]["slot"], 0);

    let (status, del_inline_res) = scoped_request(
        &f,
        "PUT",
        "/world/nbt",
        Some(json!({
            "op": "delete_chunk",
            "path": mca_path,
            "expected_revision": mca_rev2,
            "snapshot": idx_after_del1["snapshot"],
            "chunk": 0,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{del_inline_res}");
    let mca_rev3 = del_inline_res["revision"].as_str().unwrap();
    let (status, idx_empty) = scoped_request(
        &f,
        "GET",
        &format!("/world/nbt?path={mca_path}&expected_revision={mca_rev3}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{idx_empty}");
    assert!(idx_empty["chunks"].as_array().unwrap().is_empty());

    f.app.shutdown().await.unwrap();
}
