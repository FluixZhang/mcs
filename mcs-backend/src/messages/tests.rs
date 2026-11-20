use super::*;
#[test]
fn delete_archive_refuses_links_and_special_entries() {
    use std::{fs, os::unix::fs::symlink};
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let sentinel = outside.path().join("1000.jsonl");
    fs::write(&sentinel, b"untouched").unwrap();
    let parent = root.path().join(".mcs/messages");
    fs::create_dir_all(&parent).unwrap();
    let runs = parent.join("runs");
    symlink(outside.path(), &runs).unwrap();
    assert!(delete_run(root.path(), "1000").is_err());
    fs::remove_file(&runs).unwrap();
    fs::create_dir(&runs).unwrap();
    let entry = runs.join("1000.jsonl");
    symlink(&sentinel, &entry).unwrap();
    assert!(delete_run(root.path(), "1000").is_err());
    assert!(entry.is_symlink());
    fs::remove_file(&entry).unwrap();
    fs::hard_link(&sentinel, &entry).unwrap();
    assert!(delete_run(root.path(), "1000").is_err());
    assert!(entry.is_file());
    fs::remove_file(&entry).unwrap();
    fs::create_dir(&entry).unwrap();
    assert!(delete_run(root.path(), "1000").is_err());
    assert!(entry.is_dir());
    assert_eq!(fs::read(&sentinel).unwrap(), b"untouched");
}

#[test]
fn manual_deletion_releases_quota_for_running_writer() {
    let root = tempfile::tempdir().unwrap();
    let config = MessageConfig { max_total_bytes: 1024 * 1024, ..MessageConfig::default() };
    save_config(root.path(), &config).unwrap();
    for (id, bytes) in [("1000", 400_000), ("2000", 648_576)] {
        drop(MessageWriter::create(root.path(), id).unwrap());
        File::options().write(true).open(root.path().join(format!(".mcs/messages/runs/{id}.jsonl")))
            .unwrap().set_len(bytes).unwrap();
    }
    let mut writer = MessageWriter::create(root.path(), "3000").unwrap();
    delete_run(root.path(), "2000").unwrap();
    writer.append(batch("still capturing")).unwrap();
    assert!(root.path().join(".mcs/messages/runs/1000.jsonl").exists());
}

fn event(kind: &str) -> serde_json::Value {
    serde_json::json!({"type":"event","event":kind,"timestamp":1700000000000u64,"player":{"uuid":"u","name":"Alex","dimension":"minecraft:overworld","x":1.25,"y":64,"z":3},"message":"hello","advancement_id":"minecraft:story/root","title":"Minecraft"})
}
fn batch(text: &str) -> MessageBatch {
    let mut message = from_event(event("chat")).unwrap();
    message.text = text.into();
    MessageBatch {
        messages: vec![message],
        dropped: 0,
    }
}
#[test]
fn wire_preserves_all_event_types_and_maximum_multibyte_text() {
    for (wire, normalized) in [
        ("chat", "chat"),
        ("player_join", "join"),
        ("player_leave", "leave"),
        ("player_death", "death"),
        ("player_advancement", "advancement"),
    ] {
        let message = from_event(event(wire)).unwrap();
        assert_eq!(message.kind, normalized);
        assert_eq!(
            message.details.as_ref().unwrap()["player"]["dimension"],
            "minecraft:overworld"
        );
    }
    let mut unicode = event("chat");
    unicode["message"] = serde_json::json!("中".repeat(4096));
    assert_eq!(from_event(unicode).unwrap().text.len(), 12288);
    assert!(from_event(event("unknown")).is_err());
    let mut missing = event("chat");
    missing["player"] = serde_json::Value::Null;
    assert!(from_event(missing).is_err());
}
#[test]
fn server_chat_has_no_player_and_rejects_conflicting_frames() {
    let wire = serde_json::json!({"type":"event","event":"chat","source":"server","message":"hello","timestamp":1});
    let message = from_event(wire.clone()).unwrap();
    assert_eq!(message.source, "server");
    assert_eq!(message.player_name, None);
    assert_eq!(message.player_uuid, None);
    for (field, value) in [("source", serde_json::json!("panel_accepted")), ("player", event("chat")["player"].clone()),
                           ("player", serde_json::Value::Null), ("event", serde_json::json!("player_join"))] {
        let mut invalid = wire.clone();
        invalid[field] = value;
        assert!(from_event(invalid).is_err());
    }
}

#[test]
fn archived_submissions_are_hidden_without_breaking_batch_cursors() {
    let root = tempfile::tempdir().unwrap();
    let mut writer = MessageWriter::create(root.path(), "1000").unwrap();
    let mut old = batch("historical stdin submission");
    old.messages[0].source = "panel_accepted".into();
    old.messages[0].kind = "system".into();
    writer.append(old.clone()).unwrap();
    old.messages.extend(batch("from player").messages);
    writer.append(old).unwrap();
    drop(writer);
    let first = read_run(root.path(), "1000", 0, 1).unwrap();
    assert_eq!(first[0].sequence, 1);
    assert!(first[0].batch.messages.is_empty());
    let next = read_run(root.path(), "1000", first[0].sequence, 1).unwrap();
    assert_eq!(next[0].batch.messages.len(), 1);
    assert_eq!(next[0].batch.messages[0].text, "from player");
    let tail = read_tail(root.path(), "1000", 2).unwrap();
    assert!(tail[0].batch.messages.is_empty());
    assert_eq!(tail[1].batch.messages.len(), 1);
}
#[test]
fn aggregate_budget_and_single_huge_run_keep_capturing_latest() {
    let root = tempfile::tempdir().unwrap();
    let config = MessageConfig {
        retention_runs: 10,
        max_total_bytes: 1024 * 1024,
        batch_interval_ms: 250,
    };
    save_config(root.path(), &config).unwrap();
    for id in ["1000", "2000", "3000"] {
        let mut writer = MessageWriter::create(root.path(), id).unwrap();
        for _ in 0..60 {
            writer.append(batch(&"x".repeat(12000))).unwrap();
        }
    }
    let history = history(root.path()).unwrap();
    assert!(history.iter().map(|r| r.size_bytes).sum::<u64>() <= config.max_total_bytes);
    assert!(history.iter().any(|r| r.run_id == "3000"));
    assert!(history.len() < 3);
    let mut writer = MessageWriter::create(root.path(), "4000").unwrap();
    for _ in 0..200 {
        writer.append(batch(&"x".repeat(12000))).unwrap();
    }
    writer
        .append(batch("latest after several rollovers"))
        .unwrap();
    let rows = read_run(root.path(), "4000", 0, 100).unwrap();
    assert_eq!(
        rows.last().unwrap().batch.messages[0].text,
        "latest after several rollovers"
    );
    assert_eq!(rows.last().unwrap().sequence, 201);
    assert!(
        super::history(root.path())
            .unwrap()
            .iter()
            .map(|r| r.size_bytes)
            .sum::<u64>()
            <= config.max_total_bytes
    );
}
#[tokio::test]
async fn realtime_batches_are_bounded_idle_is_quiet_and_finish_drains_disk() {
    let root = tempfile::tempdir().unwrap();
    let capture = MessageCapture::new(MessageWriter::create(root.path(), "1000").unwrap());
    let mut changed = capture.subscribe();
    capture.ingest(from_event(event("chat")).unwrap());
    capture.ingest(from_event(event("player_join")).unwrap());
    assert!(capture.snapshot(0, 100).is_empty());
    capture.flush();
    changed.changed().await.unwrap();
    let snapshot = capture.snapshot(0, 100);
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot[0].batch.messages.len(), 2);
    // Small batches remain buffered on disk until timed flush/end, but realtime is ready.
    assert!(read_run(root.path(), "1000", 0, 100).unwrap().is_empty());
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!changed.has_changed().unwrap());
    capture.finish().await;
    assert_eq!(read_run(root.path(), "1000", 0, 100).unwrap().len(), 1);
    assert!(!capture
        .storage_failed
        .load(std::sync::atomic::Ordering::Relaxed));
}
#[tokio::test]
async fn realtime_stays_available_when_archive_writer_is_unavailable() {
    let capture = MessageCapture::unavailable("1".into());
    for _ in 0..150 {
        capture.ingest(from_event(event("chat")).unwrap());
        capture.flush();
    }
    let batches = capture.snapshot(0, 100);
    assert!(!batches.is_empty());
    assert!(batches[0].sequence > 1);
    assert!(capture
        .storage_failed
        .load(std::sync::atomic::Ordering::Relaxed));
    assert_eq!(
        capture.dropped.load(std::sync::atomic::Ordering::Relaxed),
        150
    );
}

#[test]
fn final_batch_survives_full_queue_and_cancelled_finish_waiter() {
    tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).max_blocking_threads(1)
        .build().unwrap().block_on(async {
            let root = tempfile::tempdir().unwrap();
            // Stall the disk worker before its first recv, without relying on disk speed.
            let (release, blocked) = std::sync::mpsc::channel::<()>();
            let blocker = tokio::task::spawn_blocking(move || { let _ = blocked.recv(); });
            let capture = MessageCapture::new(MessageWriter::create(root.path(), "1").unwrap());
            for _ in 0..16 {
                capture.ingest(from_event(event("chat")).unwrap());
                capture.flush();
            }
            capture.ingest(from_event(event("player_leave")).unwrap());
            {
                let mut first = Box::pin(capture.finish());
                assert!(futures_util::poll!(&mut first).is_pending());
                tokio::time::advance(std::time::Duration::from_secs(6)).await;
                assert!(futures_util::poll!(&mut first).is_pending(), "slow sync is not completion");
            }
            let mut second = Box::pin(capture.finish());
            assert!(futures_util::poll!(&mut second).is_pending(), "finish must join even after cancellation");
            drop(release);
            blocker.await.unwrap();
            second.await;
            let disk = read_run(root.path(), "1", 0, 100).unwrap();
            assert_eq!(disk.len(), 17);
            assert_eq!(disk[16].sequence, 17);
            assert_eq!(disk[16].batch.messages[0].kind, "leave");
            assert!(!capture.storage_failed.load(std::sync::atomic::Ordering::Relaxed));
            capture.ingest(from_event(event("chat")).unwrap());
            capture.flush();
            assert!(capture.snapshot(17, 1).is_empty(), "closed capture cannot publish phantom tail");
        });
}
