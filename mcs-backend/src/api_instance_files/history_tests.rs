use super::*;
use crate::application::{Operation, OperationQuery};

async fn operations(f: &Fixture) -> Vec<Operation> {
    f.store.list_operations(OperationQuery { instance_id: Some("test".into()), ..Default::default() })
        .await.unwrap().items
}
async fn revision(f: &Fixture, path: &str) -> Value {
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    directory(f, parent).await["entries"].as_array().unwrap().iter()
        .find(|entry| entry["name"] == name).unwrap()["revision"].clone()
}
async fn prepared(f: &Fixture, mode: &str, path: &str, destination: &str) -> Value {
    let mut body = json!({"mode": mode, "destination": destination, "confirmed": true,
        "items": [{"path": path, "expected_revision": revision(f, path).await}]});
    let plan = ok(f, "POST", "/transfer/preflight", Some(body.clone())).await;
    body["token"] = plan["token"].clone();
    body
}

#[tokio::test]
async fn recursive_delete_requires_confirmation_and_current_revision_and_records_one_operation() {
    let f = fixture().await;
    std::fs::create_dir_all(f.dir.join("config/remove/sub/empty")).unwrap();
    std::fs::write(f.dir.join("config/remove/sub/.hidden"), "content").unwrap();
    std::fs::write(f.dir.join("config/keep"), "keep").unwrap();
    let mut body = json!({"path":"config/remove", "expected_revision":revision(&f, "config/remove").await});
    assert_eq!(request(&f, "POST", "/delete", Some(body.clone())).await.0, StatusCode::BAD_REQUEST);
    std::fs::write(f.dir.join("config/remove/new"), "new").unwrap();
    body["confirmed"] = json!(true);
    assert_eq!(request(&f, "POST", "/delete", Some(body.clone())).await.0, StatusCode::CONFLICT);
    assert!(f.dir.join("config/remove/sub/.hidden").is_file());
    body["expected_revision"] = revision(&f, "config/remove").await;
    ok(&f, "POST", "/delete", Some(body)).await;
    assert!(!f.dir.join("config/remove").exists());
    assert!(f.dir.join("config/keep").is_file());
    let rows = operations(&f).await;
    let completed: Vec<_> = rows.iter().filter(|row| row.result.as_ref().unwrap().code == "succeeded").collect();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].kind, "file_delete");
    let summary = &completed[0].result.as_ref().unwrap().payload["summary"];
    assert_eq!(summary["label"], "删除文件或目录");
    assert_eq!(summary["path"], "config/remove");
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn file_history_edit_has_safe_paths_chinese_summary_and_exact_events() {
    let f = fixture().await;
    std::fs::create_dir(f.dir.join("config")).unwrap();
    std::fs::write(f.dir.join("config/a.txt"), "before").unwrap();
    let text = ok(&f, "GET", "/text?path=config/a.txt", None).await;
    ok(&f, "PUT", "/text", Some(json!({"path":"config/a.txt", "expected_revision":text["revision"],
        "content":"PRIVATE_FILE_CONTENT"}))).await;
    let rows = operations(&f).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.kind, "file_edit");
    let result = row.result.as_ref().unwrap();
    assert_eq!(result.code, "succeeded");
    assert_eq!(result.payload["summary"]["path"], "config/a.txt");
    assert_eq!(result.payload["summary"]["label"], "编辑文件");
    assert_eq!(result.payload["summary"]["message"], "编辑文件：已完成");
    assert!(!serde_json::to_string(row).unwrap().contains("PRIVATE_FILE_CONTENT"));
    let events = f.app.events("test", 100).await.unwrap();
    let linked: Vec<_> = events.iter().filter(|e| e.details["unified_operation_id"] == row.id).collect();
    assert_eq!(linked.len(), 2);
    assert!(linked.iter().any(|e| e.kind == "file_result" && e.message == "编辑文件：已完成"));
    assert!(!serde_json::to_string(&events).unwrap().contains("PRIVATE_FILE_CONTENT"));
    // A stale write retains its safe target and executor's Chinese reason, not its body.
    assert_eq!(request(&f, "PUT", "/text", Some(json!({"path":"config/a.txt", "expected_revision":text["revision"],
        "content":"PRIVATE_REJECTED_CONTENT"}))).await.0, StatusCode::CONFLICT);
    let rows = operations(&f).await;
    let failed = rows.iter().find(|o| o.result.as_ref().unwrap().code == "failed").unwrap();
    let summary = &failed.result.as_ref().unwrap().payload["summary"];
    assert_eq!(summary["path"], "config/a.txt");
    assert_eq!(summary["message"], "编辑文件：未完成");
    assert!(summary["reason"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(!serde_json::to_string(&rows).unwrap().contains("PRIVATE_REJECTED_CONTENT"));
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn file_history_copy_and_cut_preserve_structured_paths_and_token_privacy() {
    let f = fixture().await;
    std::fs::create_dir(f.dir.join("source")).unwrap();
    std::fs::create_dir(f.dir.join("target")).unwrap();
    std::fs::create_dir(f.dir.join("final")).unwrap();
    std::fs::write(f.dir.join("source/a.txt"), "PRIVATE_BYTES").unwrap();
    let mut tokens = Vec::new();
    for (mode, source, destination, kind) in [
        ("copy", "source/a.txt", "target", "file_copy_batch"),
        ("move", "target/a.txt", "final", "file_move_batch"),
    ] {
        let body = prepared(&f, mode, source, destination).await;
        tokens.push(body["token"].as_str().unwrap().to_owned());
        let response = ok(&f, "POST", "/transfer", Some(body)).await;
        assert_eq!(response["completed"], 1);
        let rows = operations(&f).await;
        let row = rows.iter().find(|o| o.kind == kind).unwrap();
        let result = row.result.as_ref().unwrap();
        assert_eq!(result.code, "succeeded");
        assert_eq!(result.payload["summary"]["action"], mode);
        assert_eq!(result.payload["summary"]["destination"], destination);
        assert_eq!(result.payload["summary"]["item_count"], 1);
        assert_eq!(result.item_results, vec![json!({"source":source, "destination":format!("{destination}/a.txt"),
            "kind":"file", "status":"completed"})]);
        let events = f.app.events("test", 100).await.unwrap();
        assert_eq!(events.iter().filter(|e| e.details["unified_operation_id"] == row.id).count(), 2);
        let serialized = serde_json::to_string(&(rows, events)).unwrap();
        for token in &tokens { assert!(!serialized.contains(token)); }
        assert!(!serialized.contains("PRIVATE_BYTES"));
    }
    assert_eq!(operations(&f).await.len(), 2);
    assert!(f.dir.join("source/a.txt").exists());
    assert!(!f.dir.join("target/a.txt").exists());
    assert_eq!(std::fs::read_to_string(f.dir.join("final/a.txt")).unwrap(), "PRIVATE_BYTES");
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn file_history_recursive_items_are_bounded_with_exact_counts() {
    let f = fixture().await;
    std::fs::create_dir(f.dir.join("source")).unwrap();
    std::fs::create_dir(f.dir.join("target")).unwrap();
    for i in 0..65 { std::fs::write(f.dir.join(format!("source/{i}.txt")), "x").unwrap(); }
    let body = prepared(&f, "copy", "source", "target").await;
    assert!(operations(&f).await.is_empty(), "preflight is not a user mutation");
    let response = ok(&f, "POST", "/transfer", Some(body)).await;
    assert_eq!(response["items"].as_array().unwrap().len(), 66);
    let rows = operations(&f).await;
    let result = rows[0].result.as_ref().unwrap();
    assert_eq!(result.item_results.len(), 64);
    assert_eq!(result.payload["completed"], 66);
    assert_eq!(result.payload["summary"]["item_count"], 1);
    assert_eq!(result.payload["summary"]["item_result_count"], 66);
    assert_eq!(result.payload["summary"]["items_truncated"], true);
    assert_eq!(result.payload["summary"]["item_result_limit"], 64);
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn file_history_directory_rename_and_rejections_preserve_disk() {
    let f = fixture().await;
    std::fs::create_dir(f.dir.join("config")).unwrap();
    std::fs::create_dir(f.dir.join("target")).unwrap();
    for (source, destination, nonempty) in [("empty", "empty-new", false), ("full", "full-new", true)] {
        std::fs::create_dir(f.dir.join(format!("config/{source}"))).unwrap();
        if nonempty { std::fs::write(f.dir.join(format!("config/{source}/keep")), "keep").unwrap(); }
        let path = format!("config/{source}");
        ok(&f, "POST", "/move", Some(json!({"path":path, "destination":format!("config/{destination}"),
            "expected_revision":revision(&f, &path).await, "destination_revision":directory(&f,"config").await["revision"], "confirmed":true}))).await;
        assert!(!f.dir.join(path).exists());
        assert!(f.dir.join(format!("config/{destination}")).is_dir());
    }
    let full_revision = revision(&f, "config/full-new").await;
    let parent_revision = directory(&f, "config").await["revision"].clone();
    for (destination, expected_status) in [("config/full-new", StatusCode::BAD_REQUEST), ("target/full", StatusCode::CONFLICT)] {
        assert_eq!(request(&f, "POST", "/move", Some(json!({"path":"config/full-new", "destination":destination,
            "expected_revision":full_revision, "destination_revision":parent_revision, "confirmed":true}))).await.0, expected_status);
    }
    assert_eq!(std::fs::read_to_string(f.dir.join("config/full-new/keep")).unwrap(), "keep");
    assert!(!f.dir.join("target/full").exists());
    std::fs::create_dir(f.dir.join("mods")).unwrap();
    let body = json!({"mode":"copy", "destination":"target", "confirmed":true,
        "items":[{"path":"mods", "expected_revision":revision(&f,"mods").await}]});
    let plan = ok(&f, "POST", "/transfer/preflight", Some(body.clone())).await;
    assert_eq!(plan["items"][0]["status"], "skip_only");
    let mut execute = body.clone();
    execute["token"] = plan["token"].clone();
    assert_eq!(request(&f, "POST", "/transfer", Some(execute)).await.0, StatusCode::CONFLICT);
    assert!(!f.dir.join("target/mods").exists());
    assert_eq!(request(&f, "POST", "/move", Some(json!({"path":"mods", "destination":"mods-new",
        "expected_revision":revision(&f,"mods").await, "destination_revision":directory(&f,"").await["revision"], "confirmed":true}))).await.0, StatusCode::FORBIDDEN);
    assert!(f.dir.join("mods").is_dir());
    assert!(!f.dir.join("mods-new").exists());
    let in_place = json!({"mode":"copy", "destination":"config", "confirmed":true,
        "items":[{"path":"config/full-new", "expected_revision":revision(&f,"config/full-new").await}],
        "decisions":[{"destination":"config/full-new", "resolution":"skip"}]});
    let (status, error) = request(&f,"POST","/transfer/preflight",Some(in_place)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["message"].as_str().unwrap().contains("原地"));
    let rows = operations(&f).await;
    let rejected = rows.iter().find(|o| o.kind == "file_copy_batch").unwrap().result.as_ref().unwrap();
    assert_eq!(rejected.code, "failed");
    assert_eq!(rejected.payload["summary"]["destination"], "target");
    assert!(rejected.payload["summary"]["reason"].as_str().unwrap().contains("跳过"));
    assert_eq!(rejected.item_results[0]["source"], "mods");
    assert_eq!(rejected.item_results[0]["status"], "not_attempted");
    let mut into_protected = body;
    into_protected["destination"] = json!("mods");
    into_protected["items"] = json!([{"path":"config/empty-new", "expected_revision":revision(&f,"config/empty-new").await}]);
    assert_eq!(request(&f,"POST","/transfer/preflight",Some(into_protected)).await.0, StatusCode::FORBIDDEN);
    f.app.shutdown().await.unwrap();
}
