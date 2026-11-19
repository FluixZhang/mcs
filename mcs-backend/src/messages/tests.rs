use super::*;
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
async fn realtime_stays_available_when_archive_writer_is_closed() {
    let root = tempfile::tempdir().unwrap();
    let capture = MessageCapture::new(MessageWriter::create(root.path(), "1").unwrap());
    capture.finish().await;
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
