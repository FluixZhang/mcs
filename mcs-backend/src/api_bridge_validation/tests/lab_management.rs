//! Integration tests for Validation Lab config, `(dev, ino)`-deduplicated storage accounting,
//! manual & automatic cleanup, startup orphan sweep, and strict `< 1.20.2` rejection.

use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;

async fn send_put(app: &Router, endpoint: &str, payload: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("PUT")
        .uri(format!("/api/admin/bridge-validation{endpoint}"))
        .header("cookie", "mcs_session=fixture")
        .header("origin", "http://localhost:3000")
        .header("x-mcs-request", "1")
        .header("content-type", "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = app.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or_default())
}

#[tokio::test]
async fn lab_config_defaults_update_validation_and_embedding() {
    let temp = tempfile::tempdir().unwrap();
    let cfg = ApplicationConfig::from_data_root(temp.path()).unwrap();
    let store = Arc::new(SqliteStore::open(&cfg.database_path).await.unwrap());
    let app = Application::initialize(cfg, store).await.unwrap();
    let api = router(app, Arc::new(Admin), "http://localhost:3000".into());

    // 1. Default config via GET /config and embedded in GET /api/admin/bridge-validation
    let (status, got) = request(&api, "/config", None, true, false).await;
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["optimistic_minor_match_default"], true);
    assert_eq!(got["stop_on_unmatched_default"], true);
    assert_eq!(got["seed_cleanup_policy"], "after_target");
    assert_eq!(got["retain_failed_work_dir"], false);
    assert_eq!(got["max_retained_work_dirs"], 5);
    assert_eq!(got["max_retained_seeds"], 0);
    assert_eq!(got["default_max_candidates"], 2);

    let (status, overview) = request(&api, "", None, true, false).await;
    assert_eq!(status, 200, "{overview}");
    assert_eq!(overview["lab_config"], got);
    assert_eq!(overview["mc_policy"]["min_mc_version"], "1.20");
    assert!(overview["storage_summary"].is_object());

    // 2. Invalid bounds rejected with 400
    assert_eq!(
        send_put(&api, "/config", json!({"max_retained_work_dirs": 51}))
            .await
            .0,
        400
    );
    assert_eq!(
        send_put(&api, "/config", json!({"max_retained_seeds": 501}))
            .await
            .0,
        400
    );
    assert_eq!(
        send_put(&api, "/config", json!({"default_max_candidates": 0}))
            .await
            .0,
        400
    );
    assert_eq!(
        send_put(&api, "/config", json!({"default_max_candidates": 11}))
            .await
            .0,
        400
    );

    // 3. Valid partial update persists
    let (status, updated) = send_put(
        &api,
        "/config",
        json!({
            "optimistic_minor_match_default": false,
            "seed_cleanup_policy": "after_job",
            "retain_failed_work_dir": true,
            "max_retained_work_dirs": 12,
            "default_max_candidates": 4
        }),
    )
    .await;
    assert_eq!(status, 200, "{updated}");
    assert_eq!(updated["optimistic_minor_match_default"], false);
    assert_eq!(updated["stop_on_unmatched_default"], true);
    assert_eq!(updated["seed_cleanup_policy"], "after_job");
    assert_eq!(updated["retain_failed_work_dir"], true);
    assert_eq!(updated["max_retained_work_dirs"], 12);
    assert_eq!(updated["default_max_candidates"], 4);

    let (_, reloaded) = request(&api, "/config", None, true, false).await;
    assert_eq!(reloaded, updated);
}

#[tokio::test]
async fn storage_deduplicates_hardlinked_cache_and_cleanup_updates_seed_refs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let cfg = ApplicationConfig::from_data_root(root).unwrap();
    let store = Arc::new(SqliteStore::open(&cfg.database_path).await.unwrap());
    let app = Application::initialize(cfg, store).await.unwrap();

    // Prepare global foundation cache + one seed hardlinked to CAS + one seed-unique file.
    let lab = root.join("bridge-validation");
    let foundation = root.join("server-foundation");
    let cache = foundation.join("library-cache");
    fs::create_dir_all(&lab).unwrap();
    fs::set_permissions(&lab, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir_all(&foundation).unwrap();
    fs::set_permissions(&foundation, fs::Permissions::from_mode(0o700)).unwrap();

    let seed = lab.join("seeds/neoforge/1.20.4/20.4.237");
    let src = root.join("installer-libs");
    fs::create_dir_all(&seed).unwrap();
    fs::create_dir_all(&src).unwrap();
    let shared_payload = vec![b'A'; 4096];
    fs::write(src.join("shared.jar"), &shared_payload).unwrap();
    seed_cache::materialize_libraries(&src, &cache, &seed.join("libraries")).unwrap();
    // Unique non-CAS file in the seed (e.g., eula.txt / unique metadata)
    let unique_payload = vec![b'U'; 512];
    fs::write(seed.join("unique.bin"), &unique_payload).unwrap();

    let idx = library_index::LibraryIndex::open(&foundation).unwrap();
    idx.reconcile(&lab).unwrap();
    assert_eq!(idx.stats().unwrap().reference_count, 1);

    // Create one retained work dir (with .mcs-retained.json) and one orphaned work dir
    let retained_work = lab.join("work/mcs-validation-retained1");
    let orphan_work = lab.join("work/mcs-validation-orphan1");
    fs::create_dir_all(&retained_work).unwrap();
    fs::create_dir_all(&orphan_work).unwrap();
    fs::write(
        retained_work.join(".mcs-retained.json"),
        json!({
            "mc_version": "1.20.4",
            "loader": "neoforge",
            "loader_version": "20.4.237",
            "run_id": "run-123",
            "retained_at_ms": 1700000000000i64
        })
        .to_string(),
    )
    .unwrap();
    fs::write(retained_work.join("crash.log"), vec![b'L'; 1024]).unwrap();
    fs::write(orphan_work.join("leftover.dat"), vec![b'O'; 2048]).unwrap();

    // Create a lab runtime dir
    let runtime_dir = lab.join("runtimes/temurin-21-x86_64");
    fs::create_dir_all(&runtime_dir).unwrap();
    fs::write(runtime_dir.join("release"), vec![b'J'; 256]).unwrap();

    // Direct scan before router startup sweep to inspect orphaned work dir detection
    let journal_path = app
        .config()
        .database_path
        .with_file_name("bridge-validation.sqlite3");
    let scanned = storage::scan_storage(root, &journal_path, false);
    assert_eq!(scanned.seeds.count, 1);
    assert_eq!(scanned.seeds.logical_bytes, 4096 + 512);
    assert_eq!(scanned.seeds.shared_bytes, 4096);
    assert_eq!(scanned.seeds.unique_bytes, 512);
    assert_eq!(scanned.work_dirs.count, 2);
    assert_eq!(scanned.work_dirs.retained_count, 1);
    assert_eq!(scanned.work_dirs.orphaned_count, 1);
    assert_eq!(scanned.runtimes.count, 1);
    assert_eq!(scanned.runtimes.total_bytes, 256);

    // Startup sweep removes orphan_work while keeping retained_work
    let (_staging, swept_work) = storage::sweep_orphans_sync(root);
    assert_eq!(swept_work, 1);
    assert!(!orphan_work.exists());
    assert!(retained_work.exists());

    // Now test HTTP GET /storage and POST /storage/cleanup
    let api = router(app, Arc::new(Admin), "http://localhost:3000".into());
    let (status, st) = request(&api, "/storage", None, true, false).await;
    assert_eq!(status, 200, "{st}");
    assert_eq!(st["seeds"]["count"], 1);
    assert_eq!(st["seeds"]["unique_bytes"], 512);
    assert_eq!(st["seeds"]["shared_bytes"], 4096);
    assert_eq!(st["work_dirs"]["retained_count"], 1);
    assert_eq!(st["work_dirs"]["items"][0]["run_id"], "run-123");

    // Cleanup selected seed -> updates LibraryIndex::remove_seed_refs while preserving CAS object
    let (status, cleaned) = request(
        &api,
        "/storage/cleanup",
        Some(json!({
            "scope": "selected_seeds",
            "targets": [{"mc_version": "1.20.4", "loader": "neoforge", "loader_version": "20.4.237"}]
        })),
        true,
        true,
    )
    .await;
    assert_eq!(status, 200, "{cleaned}");
    assert_eq!(cleaned["removed_seeds"], 1);
    assert_eq!(cleaned["freed_bytes"], 512);
    assert_eq!(cleaned["storage"]["seeds"]["count"], 0);
    assert!(!seed.exists());
    assert_eq!(idx.stats().unwrap().reference_count, 0);
    assert_eq!(idx.stats().unwrap().object_count, 1);

    // Cleanup retained work dir by name
    let (status, cleaned_work) = request(
        &api,
        "/storage/cleanup",
        Some(json!({
            "scope": "selected_work_dirs",
            "work_dir_names": ["mcs-validation-retained1"]
        })),
        true,
        true,
    )
    .await;
    assert_eq!(status, 200, "{cleaned_work}");
    assert_eq!(cleaned_work["removed_work_dirs"], 1);
    assert_eq!(cleaned_work["storage"]["work_dirs"]["count"], 0);

    // Path traversal work dir name rejected with 400
    assert_eq!(
        request(
            &api,
            "/storage/cleanup",
            Some(json!({"scope": "selected_work_dirs", "work_dir_names": ["../seeds"]})),
            true,
            true,
        )
        .await
        .0,
        400
    );

    // Cleanup runtimes
    let (status, cleaned_rt) = request(
        &api,
        "/storage/cleanup",
        Some(json!({"scope": "runtimes"})),
        true,
        true,
    )
    .await;
    assert_eq!(status, 200, "{cleaned_rt}");
    assert_eq!(cleaned_rt["removed_runtimes"], 1);
    assert_eq!(cleaned_rt["storage"]["runtimes"]["count"], 0);
}

#[tokio::test]
async fn strict_mc_floor_rejects_below_1_20_across_all_lab_endpoints_and_hides_legacy_rows() {
    let temp = tempfile::tempdir().unwrap();
    let cfg = ApplicationConfig::from_data_root(temp.path()).unwrap();
    let store = Arc::new(SqliteStore::open(&cfg.database_path).await.unwrap());
    let app = Application::initialize(cfg, store).await.unwrap();

    // Directly inject a legacy 1.19.4 row into SQLite (simulating pre-policy DB) alongside 1.20.1.
    let db_path = app
        .config()
        .database_path
        .with_file_name("bridge-validation.sqlite3");
    let journal = journal::Journal::new(db_path.clone());
    journal
        .sync("1.20.1".into(), "forge".into(), vec!["47.3.0".into()])
        .await
        .unwrap();
    rusqlite::Connection::open(&db_path)
        .unwrap()
        .execute(
            "INSERT INTO targets VALUES('1.19.4','forge','45.2.0',1)",
            [],
        )
        .unwrap();

    let api = router(app, Arc::new(Admin), "http://localhost:3000".into());

    // GET /api/admin/bridge-validation MUST NEVER return < 1.20 targets.
    let (status, list) = request(&api, "", None, true, false).await;
    assert_eq!(status, 200);
    let targets = list["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0]["mc_version"], "1.20.1");

    // POST /sync, /verify, /auto-match all reject 1.19.4 with 400 unsupported_mc_version.
    for (endpoint, body) in [
        ("/sync", json!({"mc_version": "1.19.4", "loader": "forge"})),
        ("/sync", json!({"mc_version": "1.19.4"})),
        (
            "/verify",
            json!({"mc_version": "1.19.4", "loader": "forge", "loader_version": "45.2.0", "artifact_id": "a"}),
        ),
        (
            "/auto-match",
            json!({"mc_version": "1.19.4", "loader": "forge"}),
        ),
    ] {
        let (code, err) = request(&api, endpoint, Some(body), true, true).await;
        assert_eq!(code, 400, "{endpoint}: {err}");
        assert_eq!(err["error"], "unsupported_mc_version", "{endpoint}: {err}");
    }
}
