use super::game::command_answer;
use super::*;

#[test]
fn backup_notice_uses_readable_units() {
    assert_eq!(backup_notice(&json!({"name":"world.zip", "size_bytes":252343, "count":2, "total_bytes":504684})), "备份完成：world.zip（246.43 KB），共 2 份，占用 492.86 KB");
    for (bytes, expected) in [(0,"0 KB"), (1,"<0.01 KB"), (1024,"1 KB"), (1 << 20,"1 MB"), (3 << 29,"1.5 GB")] {
        assert_eq!(backup_size(bytes),expected);
    }
}
#[test]
fn only_server_ack_not_chat_or_commands() {
    for prefix in [
        "[12:30:01] [Server thread/INFO]: ",
        "[12:30:01] [Server thread/INFO] [minecraft/MinecraftServer]: ",
        "[12:31:41] [Server thread/INFO]: System chat: ",
    ] {
        let ok = format!("{prefix}Saved the game\r");
        assert!(command_answer(ok.as_bytes(), &["Saved the game"]));
        for spoof in [
            "<player> Saved the game",
            "[Server] Saved the game",
            "command: Saved the game",
            "<player> System chat: Saved the game",
            "System chat: <player> Saved the game",
            "System chat: [Server] Saved the game",
            "System chat: System chat: Saved the game",
            "System chat: Saved the game (not really)",
        ] {
            assert!(!command_answer(
                format!("{prefix}{spoof}").as_bytes(),
                &["Saved the game"]
            ));
        }
    }
}
#[tokio::test]
async fn live_archive_waits_for_new_ack_excludes_conflicts_and_resumes_on_failure() {
    let (app, temp) = super::super::tests::lifecycle_application().await;
    let java = temp.path().join("java/java");
    let script=std::fs::read_to_string(&java).unwrap().replace("  if [ \"$line\"", r#"  echo "$line" >> commands
  case "$line" in
    save-off) echo '[Server thread/INFO]: System chat: Saved the game'; echo '[Server thread/INFO]: System chat: Automatic saving is now disabled';;
    'save-all flush') echo '[Server thread/INFO]: System chat: <user> Saved the game'; while [ ! -e allow ]; do sleep .02; done; echo '[Server thread/INFO]: System chat: Saved the game';;
    save-on) echo '[Server thread/INFO]: System chat: Automatic saving is now enabled';;
  esac
  if [ "$line""#);
    std::fs::write(java, script).unwrap();
    app.start("life", "test").await.unwrap();
    assert!(matches!(
        app.submit_restore("life", "test", None, Some("mod.zip".into()))
            .await,
        Err(AppError::Conflict(_))
    ));
    let op = app.submit_backup("life", "test", false).await.unwrap();
    assert!(matches!(
        app.submit_backup("other-instance", "scheduler", true).await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        app.submit_backup("life", "scheduler", true).await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(app.stop("life").await, Err(AppError::Conflict(_))));
    let dir = temp.path().join("instances/life");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !std::fs::read_to_string(dir.join("commands"))
            .unwrap_or_default()
            .contains("save-all flush")
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    let detail = app.operation_snapshot("life", &op).await.unwrap();
    assert_eq!(detail.operation.phase, "saving");
    assert!(!std::fs::read_to_string(dir.join("commands"))
        .unwrap()
        .contains("save-on"));
    std::fs::write(dir.join("allow"), b"").unwrap(); // missing world -> archiving error
    let detail = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let d = app.operation_snapshot("life", &op).await.unwrap();
            if d.operation.status == OperationStatus::Finished {
                break d;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(detail.operation.result.unwrap().code, "failed");
    assert_eq!(detail.operation.logs.len(), 1);
    assert!(detail.events.iter().any(|e| e.kind == "backup"));
    assert!(std::fs::read_to_string(dir.join("commands"))
        .unwrap()
        .contains("save-on"));
    app.shutdown().await.unwrap();
    assert!(app.submit_backup("life", "test", false).await.is_err());
}

/// Exercise the same persisted operation/log path as HTTP for all three jobs.
#[tokio::test]
async fn cold_backup_and_both_restore_sources_round_trip() {
    let (app, temp) = super::super::tests::lifecycle_application().await;
    let dir = temp.path().join("instances/life");
    let world = dir.join("world");
    std::fs::create_dir(&world).unwrap();
    let mut dat = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    dat.write_all(b"\x0a\0\0\x0a\0\x04Data\x08\0\x09LevelName\0\x04Demo\0\0")
        .unwrap();
    std::fs::write(world.join("level.dat"), dat.finish().unwrap()).unwrap();
    let marker = world.join("marker.txt");
    std::fs::write(&marker, "before").unwrap();
    let submitted = app.submit_backup("life", "test", false).await.unwrap();
    let result = finished(&app, &submitted).await;
    assert_eq!(result.operation.result.unwrap().code, "succeeded");
    let list = app.list_backups("life").await.unwrap();
    let name = list["items"][0]["name"].as_str().unwrap();
    let archive = dir.join(".mcs/backup").join(name);
    assert_eq!(
        std::fs::metadata(&archive).unwrap().len(),
        list["total_bytes"].as_u64().unwrap()
    );
    std::fs::copy(archive, dir.join("third-party.zip")).unwrap();
    for invalid in [".mcs/other.zip", ".mcs/backup/../other.zip", ".mcs/backup/"] {
        assert!(matches!(app.submit_restore("life", "test", None, Some(invalid.into())).await, Err(AppError::Invalid(_))));
    }
    for (name, path) in [
        (Some(name.to_owned()), None),
        (None, Some(format!(".mcs/backup/{name}"))),
        (None, Some("third-party.zip".into())),
    ] {
        std::fs::write(&marker, "after").unwrap();
        let op = app
            .submit_restore("life", "test", name, path)
            .await
            .unwrap();
        let done = finished(&app, &op).await;
        assert_eq!(done.operation.result.unwrap().code, "succeeded");
        assert!(done.events.iter().any(|e| e.kind == "rollback"));
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "before");
    }
    std::fs::write(dir.join("invalid.zip"), b"invalid").unwrap();
    let op = app
        .submit_restore("life", "test", None, Some("invalid.zip".into()))
        .await
        .unwrap();
    assert_eq!(
        finished(&app, &op).await.operation.result.unwrap().code,
        "failed"
    );
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "before");
    app.delete_backup("life", name.into()).await.unwrap();
    assert_eq!(app.list_backups("life").await.unwrap()["items"], json!([]));
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn peer_restore_requires_same_project_and_reads_only_the_source_archive() {
    let (app, temp) = super::super::tests::lifecycle_application().await;
    let mut target = app.store.get_instance("life").await.unwrap();
    target.metadata.modpack_info = Some(serde_json::from_value(json!({
        "provider":"modrinth", "project_id":"pack", "project_name":"Pack",
        "version_id":"v2", "version_name":"2", "file_hashes":{}
    })).unwrap());
    app.store.save_instance(target.clone()).await.unwrap();
    let mut source = target.clone();
    source.metadata.id = "old".into();
    source.metadata.instance_dir = temp.path().join("instances/old");
    let world = source.metadata.instance_dir.join("world");
    std::fs::create_dir_all(&world).unwrap();
    let mut dat = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    dat.write_all(b"\x0a\0\0\x0a\0\x04Data\x08\0\x09LevelName\0\x04Demo\0\0").unwrap();
    std::fs::write(world.join("level.dat"), dat.finish().unwrap()).unwrap();
    let marker = world.join("marker");
    std::fs::write(&marker, "snapshot").unwrap();
    let archive = crate::backup_archive::BackupArchiveStore::new(source.metadata.instance_dir.join(".mcs/backup")).pack(&source.metadata.instance_dir).unwrap();
    std::fs::write(&marker, "source live data").unwrap();
    let origin = source.metadata.modpack_info.as_mut().unwrap();
    origin.project_id = "unrelated".into();
    origin.version_id = "v1".into();
    app.store.insert_instance(source.clone()).await.unwrap();
    let restore = || app.submit_peer_restore("life", "test", "old".into(), archive.name.clone());
    assert!(matches!(restore().await, Err(AppError::Invalid(_))));
    source.metadata.modpack_info.as_mut().unwrap().project_id = "pack".into();
    app.store.save_instance(source).await.unwrap();
    let op = restore().await.unwrap();
    assert_eq!(finished(&app, &op).await.operation.result.unwrap().code, "succeeded");
    assert_eq!(std::fs::read_to_string(target.metadata.instance_dir.join("world/marker")).unwrap(), "snapshot");
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "source live data");
    app.shutdown().await.unwrap();
}
async fn finished(app: &Application, id: &str) -> OperationDetail {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let detail = app.operation_snapshot("life", id).await.unwrap();
            if detail.operation.status == OperationStatus::Finished {
                // The terminal record becomes visible just before the worker releases its leases.
                drop(app.archive_slot.lock().await);
                return detail;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}
