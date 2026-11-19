use super::*;
use std::collections::BTreeMap;

fn paths(value: &Value) -> BTreeMap<String, String> {
    value["hits"].as_array().unwrap().iter().map(|hit| {
        (hit["path"].as_str().unwrap().into(), hit["kind"].as_str().unwrap().into())
    }).collect()
}

#[tokio::test]
async fn instance_root_include_search_contract() {
    let f = fixture().await;
    for dir in ["config/nested", "browse", "logs", "crash-reports", "world", "mods"] {
        std::fs::create_dir_all(f.dir.join(dir)).unwrap();
    }
    for (path, data) in [
        ("root.json", "Needle root\nsecond line\n"),
        ("config/root.toml", "Needle config\n"),
        ("config/nested/deep.toml", "prefix NEEDLE nested\n"),
        ("config/nested/skip.txt", "Needle not included\n"),
        ("browse/local.json", "unrelated\n"),
        ("logs/latest.log", "Needle log\n"),
        ("crash-reports/crash.txt", "Needle crash\n"),
        ("world/secret.json", "Needle protected\n"),
        ("mods/secret.json", "Needle protected\n"),
        ("server.properties", "Needle protected\n"),
    ] {
        std::fs::write(f.dir.join(path), data).unwrap();
    }
    let outside = f.dir.parent().unwrap().join("sibling");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("outside.json"), "Needle outside\n").unwrap();
    std::os::unix::fs::symlink(&outside, f.dir.join("config/escape")).unwrap();
    std::os::unix::fs::symlink(outside.join("outside.json"), f.dir.join("config/link.json")).unwrap();
    std::fs::hard_link(outside.join("outside.json"), f.dir.join("config/hard.json")).unwrap();

    // Large excluded trees must not spend the search budget. Also include an
    // ordinary unprotected sibling to distinguish glob pruning from policy.
    for dir in ["libraries", "world", "logs", "crash-reports", "unrelated"] {
        std::fs::create_dir_all(f.dir.join(dir)).unwrap();
        for i in 0..128 { std::fs::write(f.dir.join(format!("{dir}/irrelevant-{i}.txt")), "not a match").unwrap(); }
    }
    for mode in ["name", "content"] {
        let result = ok(&f, "POST", "/search", Some(json!({
            "query": if mode == "content" { "needle" } else { "" }, "mode":mode, "include":"config/**"
        }))).await;
        assert_eq!(result["partial"], false);
        assert!(result["scanned"].as_u64().unwrap() < 40, "prefix must prune unrelated trees: {result}");
    }
    let result = ok(&f, "POST", "/search", Some(json!({
        "query":"needle", "mode":"content"
    }))).await;
    assert_eq!(result["partial"], false);
    assert!(result["scanned"].as_u64().unwrap() < 200, "content policy must prune whole protected and log trees: {result}");

    // Current browser path (including a stale/protected/unsafe legacy path)
    // never narrows or redirects the search, and all returned paths are root-relative.
    for path in ["browse", "does-not-exist", "world", "../sibling"] {
        let result = ok(&f, "POST", "/search", Some(json!({
            "path":path, "query":"root", "mode":"name", "include":"*.json"
        }))).await;
        assert_eq!(paths(&result), BTreeMap::from([("root.json".into(), "file".into())]));
        assert_eq!(result["partial"], false);
    }

    // Query is optional for include-only requests. Comma alternatives are OR,
    // matching directories does not prevent descent into unmatched parents.
    for mode in ["name", "content"] {
        let result = ok(&f, "POST", "/search", Some(json!({
            "mode":mode, "include":" config/**, root.json "
        }))).await;
        assert_eq!(paths(&result), BTreeMap::from([
            ("config".into(), "directory".into()),
            ("config/nested".into(), "directory".into()),
            ("config/nested/deep.toml".into(), "file".into()),
            ("config/nested/skip.txt".into(), "file".into()),
            ("config/root.toml".into(), "file".into()),
            ("root.json".into(), "file".into()),
        ]));
        assert!(result["hits"].as_array().unwrap().iter().all(|h| h.get("line").is_none() && h.get("snippet").is_none()));
        assert_eq!(result["partial"], false);
    }
    let result = ok(&f, "POST", "/search", Some(json!({
        "query":"DEEP", "mode":"name", "include":"*.toml, *.json"
    }))).await;
    assert_eq!(paths(&result), BTreeMap::from([("config/nested/deep.toml".into(), "file".into())]));
    let result = ok(&f, "POST", "/search", Some(json!({
        "query":"nested", "mode":"name", "include":"nested"
    }))).await;
    assert_eq!(paths(&result), BTreeMap::from([("config/nested".into(), "directory".into())]));

    let result = ok(&f, "POST", "/search", Some(json!({
        "path":"browse", "query":"needle", "mode":"content", "include":"config/**/*.toml, *.json"
    }))).await;
    assert_eq!(paths(&result), BTreeMap::from([
        ("config/nested/deep.toml".into(), "file".into()),
        ("config/root.toml".into(), "file".into()),
        ("root.json".into(), "file".into()),
    ]));
    assert!(result["hits"].as_array().unwrap().iter().all(|h| h["line"] == 1 && h["snippet"].is_string()));
    for include_logs in [false, true] {
        let result = ok(&f, "POST", "/search", Some(json!({
            "query":"needle", "mode":"content", "include":"*.log,crash-reports/**,world/**,mods/**,server.properties", "include_logs":include_logs
        }))).await;
        let expected = if include_logs { BTreeMap::from([
            ("logs/latest.log".into(), "file".into()),
            ("crash-reports/crash.txt".into(), "file".into()),
        ]) } else { BTreeMap::new() };
        assert_eq!(paths(&result), expected);
    }
    // Existing non-empty name searches still work without an include filter.
    let result = ok(&f, "POST", "/search", Some(json!({"query":"deep.toml", "mode":"name"}))).await;
    assert_eq!(result["hits"][0]["path"], "config/nested/deep.toml");

    for payload in [
        json!({"query":"", "mode":"name"}),
        json!({"mode":"content", "include":" , "}),
        json!({"mode":"name", "include":"../*"}),
        json!({"mode":"name", "include":"/etc/*"}),
        json!({"mode":"name", "include":"[broken"}),
        json!({"query":"x".repeat(257), "mode":"name"}),
        json!({"query":"x", "mode":"regex"}),
    ] {
        assert_eq!(request(&f, "POST", "/search", Some(payload.clone())).await.0, StatusCode::BAD_REQUEST, "{payload}");
    }
    // Busy searches still reject instead of queueing unbounded work.
    let permit = SEARCH.acquire_many(2).await.unwrap();
    assert_eq!(request(&f, "POST", "/search", Some(json!({"mode":"name", "include":"*.json"}))).await.0, StatusCode::TOO_MANY_REQUESTS);
    drop(permit);

    // Include-only scans retain the 500-result cap and explicit partial marker.
    std::fs::create_dir(f.dir.join("budget")).unwrap();
    for i in 0..510 { std::fs::write(f.dir.join(format!("budget/{i}.txt")), "").unwrap(); }
    let result = ok(&f, "POST", "/search", Some(json!({"mode":"name", "include":"budget/**"}))).await;
    assert_eq!(result["hits"].as_array().unwrap().len(), 500);
    assert_eq!(result["partial"], true);
    assert_eq!(result["stop_reason"], "budget");
    f.app.shutdown().await.unwrap();
}
