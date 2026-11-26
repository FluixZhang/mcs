use super::*;
use crate::api_bridge_validation::auto_match::{Job, Request as MatchRequest};

async fn environment() -> (tempfile::TempDir, Arc<Application>, journal::Journal) {
    let dir = tempfile::tempdir().unwrap();
    let config = ApplicationConfig::from_data_root(dir.path()).unwrap();
    let db = journal::Journal::new(
        config
            .database_path
            .with_file_name("bridge-validation.sqlite3"),
    );
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let app = Application::initialize(config, store).await.unwrap();
    for n in 1..=3 {
        let manifest = json!({"schema":1,"protocol":1,"artifact_id":format!("bridge-{n}"),"file":format!("bridge-{n}.jar"),"loader":"forge","mc_versions":["1.20.4"],"loader_versions":[">=49.0.0"],"size":100,"java_major":17,"sha256":n.to_string().repeat(64),"bridge_version":format!("1.{n}.0")});
        std::fs::write(
            dir.path()
                .join(format!("bridge-artifacts/manifests/bridge-{n}.json")),
            manifest.to_string(),
        )
        .unwrap();
    }
    // Fail seed preparation locally, before any installer or network work.
    std::fs::create_dir_all(dir.path().join("bridge-validation")).unwrap();
    std::fs::write(
        dir.path().join("bridge-validation/seeds"),
        "not a directory",
    )
    .unwrap();
    db.sync(
        "1.20.4".into(),
        "forge".into(),
        ["49.0.2", "49.0.10", "49.0.22", "49.0.9-alpha", "49.0.8+build.2"]
            .map(str::to_owned)
            .into(),
    )
    .await
    .unwrap();
    (dir, app, db)
}
#[tokio::test]
async fn explicit_wildcard_trial_does_not_require_catalog_membership() {
    let (dir, app, _db) = environment().await;
    let manifest = json!({"schema":4,"protocol":1,"artifact_id":"trial","file":"bridge.jar","loader":"forge","mc_versions":["1.20.4"],"loader_versions":["*"],"size":100,"java_major":17,"sha256":"4".repeat(64),"bridge_version":"1.0"});
    std::fs::write(dir.path().join("bridge-artifacts/manifests/trial.json"), manifest.to_string()).unwrap();
    let api = router(app, Arc::new(Admin), "http://localhost:3000".into());
    let target = json!({"mc_version":"1.20.4","loader":"forge","loader_version":"1.0.0"});
    let (code, job) = request(&api, "/auto-match", Some(target.clone()), true, true).await;
    assert_eq!(code, 202, "{job}");
    let detail = finished(&api, job["id"].as_str().unwrap()).await;
    assert_eq!(detail["total_runs"], 1);
    let run = &detail["runs"][0];
    assert_eq!(run["artifact_id"], "trial");
    assert_eq!(run["status"], "not_tested"); // fixture has no usable seeds directory
    let mut manual = target;
    manual["artifact_id"] = json!("trial");
    let mut wrong_mc = manual.clone();
    wrong_mc["mc_version"] = json!("26.3");
    assert_eq!(request(&api, "/verify", Some(wrong_mc), true, true).await.0, 400);
    assert_eq!(request(&api, "/verify", Some(manual), true, true).await.0, 202);
}

async fn finished(api: &Router, id: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let (code, detail) =
                request(api, &format!("/auto-match/{id}"), None, true, false).await;
            assert_eq!(code, 200, "{detail}");
            if detail["job"]["status"] == "failed" {
                panic!("{detail}")
            }
            if matches!(detail["job"]["status"].as_str(), Some("completed" | "stopped")) {
                break detail;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn directory_runs_highest_first_at_most_two_and_preserves_paged_logs() {
    let (_dir, app, _db) = environment().await;
    // A third stable release has a current, exact, production verification.
    app.bridge_store().record_evidence(
        "bridge-2",
        &"2".repeat(64),
        &crate::bridge::artifact::VerifiedTarget::direct("1.20.4", "forge", "49.0.22"),
        true,
    ).unwrap();
    let api = router(app, Arc::new(Admin), "http://localhost:3000".into());
    let q = json!({"mc_version":"1.20.4","loader":"forge","stop_on_unmatched":false,"optimistic_minor_match":false});
    assert_eq!(
        request(&api, "/auto-match", Some(q.clone()), false, true)
            .await
            .0,
        401
    );
    assert_eq!(
        request(&api, "/auto-match", Some(q.clone()), true, false)
            .await
            .0,
        403
    );
    let (code, job) = request(&api, "/auto-match", Some(q), true, true).await;
    assert_eq!(code, 202, "{job}");
    let id = job["id"].as_str().unwrap();
    let detail = finished(&api, id).await;
    assert_eq!(detail["job"]["processed"], 5);
    assert_eq!(detail["job"]["skipped"], 3);
    assert_eq!(detail["job"]["matched"], 0);
    let rows = detail["runs"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "{detail}");
    let pairs: Vec<_> = rows
        .iter()
        .rev()
        .map(|r| {
            (
                r["loader_version"].as_str().unwrap(),
                r["artifact_id"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        pairs,
        [
            ("49.0.10", "bridge-3"),
            ("49.0.10", "bridge-2"),
            ("49.0.2", "bridge-3"),
            ("49.0.2", "bridge-2")
        ]
    );
    assert!(rows
        .iter()
        .all(|r| !r["stage_logs"].as_array().unwrap().is_empty()));
    let (_, page) = request(
        &api,
        &format!("/auto-match/{id}?limit=1&offset=2"),
        None,
        true,
        false,
    )
    .await;
    assert_eq!(page["runs"], json!([rows[2]]));
    assert_eq!(page["total_runs"], 4);
}
#[tokio::test]
async fn directory_defaults_to_stop_at_first_exhausted_build() {
    let (_dir, app, _) = environment().await;
    let api = router(app, Arc::new(Admin), "http://localhost:3000".into());
    let (code, job) = request(
        &api,
        "/auto-match",
        Some(json!({"loader":"forge","mc_version":"1.20.4"})),
        true,
        true,
    )
    .await;
    assert_eq!(code, 202);
    assert_eq!(job["stop_on_unmatched"], true);
    let detail = finished(&api, job["id"].as_str().unwrap()).await;
    assert_eq!(detail["job"]["status"], "stopped");
    assert_eq!(detail["job"]["stop_reason"], "unmatched");
    assert_eq!(detail["job"]["stopped_version"], "49.0.22");
    assert_eq!(detail["total_runs"], 2);
    let path = format!("/auto-match/{}/cancel", job["id"].as_str().unwrap());
    for (auth, csrf, expected) in [(false, true, 401), (true, false, 403), (true, true, 409)] {
        assert_eq!(
            request(&api, &path, Some(json!({})), auth, csrf).await.0,
            expected
        );
    }
}

#[tokio::test]
async fn legacy_directory_without_stop_policy_continues_after_restart() {
    let (_dir, app, db) = environment().await;
    let job = db.enqueue(req(false), false).await.unwrap();
    db.with(|tx| {
        tx.execute(
            "UPDATE auto_jobs SET state=json_remove(state,'$.stop_on_unmatched')",
            [],
        )
        .map_err(journal::db)?;
        Ok(())
    })
    .await
    .unwrap();
    drop(db);
    let api = router(app, Arc::new(Admin), "http://localhost:3000".into());
    let detail = finished(&api, &job.id).await;
    assert_eq!(detail["job"]["status"], "completed");
    assert_eq!(detail["total_runs"], 6);
}

fn req(exact: bool) -> MatchRequest {
    MatchRequest {
        mc_version: Some("1.20.4".into()),
        loader: Some("forge".into()),
        loader_version: exact.then(|| "49.0.22".into()),
        stop_on_unmatched: None,
        ..Default::default()
    }
}

fn prior_run() -> Run {
    serde_json::from_value(json!({"id":"prior","mc_version":"1.20.4","loader":"forge","loader_version":"49.0.22","artifact_id":"bridge-1","file":"bridge-1.jar","sha256":"1".repeat(64),"source":"production","status":"running","summary":"attempt","checks":[]})).unwrap()
}

#[tokio::test]
async fn cancellation_serializes_with_probe_reservation_and_survives_restart() {
    // Exercise both transaction orderings deterministically (directory and exact).
    for started in [false, true] {
        for exact in [false, true] {
            let (_dir, app, db) = environment().await;
            let mut job = db.enqueue(req(exact), false).await.unwrap();
            job.current_run_id = Some("prior".into());
            if started {
                db.start(prior_run(), Some(job.clone()), false).await.unwrap();
            }
            let cancelled = db.cancel_job(job.id.clone()).await.unwrap();
            assert_eq!(
                cancelled.status,
                if started { "cancelling" } else { "cancelled" }
            );
            assert_eq!(
                db.cancel_job(job.id.clone()).await.unwrap().status,
                cancelled.status
            );
            assert!(db.checkpoint(&job).await.is_err());
            let mut next = prior_run();
            next.id = "stale".into();
            assert!(db.start(next, Some(job.clone()), false).await.is_err());
            if started {
                assert_eq!(db.cancel_run("prior".into()).await.unwrap_err().0, 409);
                assert_eq!(db.enqueue(req(exact), false).await.unwrap_err().0, 409);
            }
            drop(db);
            let restarted = journal::Journal::new(
                app.config()
                    .database_path
                    .with_file_name("bridge-validation.sqlite3"),
            );
            assert!(restarted.active_job().await.unwrap().is_none());
            let (job, runs, count) = restarted.job_detail(job.id, 0, 32).await.unwrap();
            assert_eq!(job.status, "cancelled");
            assert_eq!(count, usize::from(started));
            if started {
                assert_eq!(runs[0].status, "cancelled");
            }
        }
    }
}

#[tokio::test]
async fn in_flight_auto_cancel_drains_one_attempt_and_releases_slot() {
    let (_dir, app, journal) = environment().await;
    let (gate, cache_ready) = tokio::sync::watch::channel(false);
    let s = Arc::new(Lab {
        catalog: ModpackApiState::new(app.config_store()),
        app,
        cache_ready,
        journal,
        sync: Arc::new(Semaphore::new(1)),
        latest_sync: Default::default(),
        active: Arc::new(Semaphore::new(1)),
    });
    let job = s.journal.enqueue(req(false), false).await.unwrap();
    auto_match::wake(s.clone());
    tokio::time::timeout(Duration::from_secs(5), async {
        while s.journal.latest_run().await.unwrap().is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        s.journal.cancel_job(job.id.clone()).await.unwrap().status,
        "cancelling"
    );
    assert!(s.active.try_acquire().is_err());
    gate.send_replace(true);
    let _slot = tokio::time::timeout(Duration::from_secs(5), s.active.acquire())
        .await
        .unwrap()
        .unwrap();
    let (job, runs, count) = s.journal.job_detail(job.id, 0, 32).await.unwrap();
    assert_eq!(job.status, "cancelled");
    assert_eq!(count, 1);
    assert_eq!(runs[0].status, "cancelled");
}

#[tokio::test]
async fn manual_cancel_while_waiting_skips_probe_and_preserves_verified_target() {
    let (_dir, app, journal) = environment().await;
    let (gate, cache_ready) = tokio::sync::watch::channel(false);
    let target = crate::bridge::artifact::VerifiedTarget::direct("1.20.4", "forge", "49.0.22");
    app.bridge_store()
        .record_evidence("bridge-1", &"1".repeat(64), &target, true)
        .unwrap();
    let s = Arc::new(Lab {
        catalog: ModpackApiState::new(app.config_store()),
        app,
        cache_ready,
        journal,
        sync: Arc::new(Semaphore::new(1)),
        latest_sync: Default::default(),
        active: Arc::new(Semaphore::new(1)),
    });
    let q: VerifyRequest = serde_json::from_value(json!({"mc_version":"1.20.4","loader":"forge","loader_version":"49.0.22","artifact_id":"bridge-1"})).unwrap();
    let (_, Json(run)) = verify(State(s.clone()), Json(q)).await.unwrap();
    assert_eq!(
        cancel_run(State(s.clone()), axum::extract::Path(run.id.clone()))
            .await
            .unwrap()
            .status,
        "cancelling"
    );
    gate.send_replace(true);
    let _slot = tokio::time::timeout(Duration::from_secs(5), s.active.acquire())
        .await
        .unwrap()
        .unwrap();
    let final_run = s.journal.job_run(run.id).await.unwrap();
    assert_eq!(final_run.status, "cancelled");
    assert!(final_run.elapsed_ms.is_none());
    assert!(final_run.checks.is_empty());
    let artifact = s
        .inventory()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.manifest.artifact_id == "bridge-1")
        .unwrap();
    assert!(s
        .app
        .bridge_store()
        .verified_targets(&artifact.manifest)
        .unwrap()
        .contains(&target));
}

#[tokio::test]
async fn manual_cancel_wins_against_stale_diagnostics_but_not_publication() {
    let (_dir, app, db) = environment().await;
    for wins in [false, true] {
        let mut run = prior_run();
        run.id = format!("manual-{wins}");
        db.start(run.clone(), None, false).await.unwrap();
        if wins {
            assert_eq!(
                db.cancel_run(run.id.clone()).await.unwrap().status,
                "cancelling"
            );
            db.finish(run.clone()).await.unwrap(); // stale running log checkpoint
            assert!(!db.claim_publication(&run.id).await.unwrap());
        } else {
            assert!(db.claim_publication(&run.id).await.unwrap());
            assert_eq!(db.cancel_run(run.id).await.unwrap_err().0, 409);
        }
    }
    drop(db);
    let restarted = journal::Journal::new(
        app.config()
            .database_path
            .with_file_name("bridge-validation.sqlite3"),
    );
    assert_eq!(
        restarted
            .job_run("manual-true".into())
            .await
            .unwrap()
            .status,
        "cancelled"
    );
    assert_eq!(
        restarted
            .job_run("manual-false".into())
            .await
            .unwrap()
            .status,
        "interrupted"
    );
}

#[tokio::test]
async fn startup_recovers_pinned_attempt_and_reuses_terminal_success_without_launch() {
    for passed in [false, true] {
        let (_dir, app, db) = environment().await;
        let build = "49.0.2";
        let req = MatchRequest {
            mc_version: Some("1.20.4".into()),
            loader: Some("forge".into()),
            loader_version: Some(build.into()),
            stop_on_unmatched: None,
            ..Default::default()
        };
        let job = db.enqueue(req.clone(), false).await.unwrap();
        assert_eq!(db.enqueue(req, false).await.unwrap_err().0, 409);
        let mut state = serde_json::to_value(&job).unwrap();
        state["status"] = json!("running");
        state["current_target"] = json!(build);
        state["current_run_id"] = json!("prior");
        // A newer recommended release exists now; recovery must keep the original plan.
        state["plan"] = json!([{"id":"bridge-1","sha256":"1".repeat(64)},{"id":"bridge-2","sha256":"2".repeat(64)}]);
        let job: Job = serde_json::from_value(state).unwrap();
        let mut run:Run=serde_json::from_value(json!({"id":"prior","mc_version":"1.20.4","loader":"forge","loader_version":build,"artifact_id":"bridge-1","file":"bridge-1.jar","sha256":"1".repeat(64),"source":"production","status":"running","summary":"prior attempt","checks":[],"log_tail":"pre-restart log"})).unwrap();
        db.start(run.clone(), Some(job.clone()), false).await.unwrap();
        if passed {
            run.status = "completed".into();
            run.exit_code = Some(0); run.elapsed_ms = Some(1);
            run.checks = catalog()
                .iter()
                .map(|c| Check {
                    capability: c.id.into(),
                    revision: c.revision,
                    status: "passed".into(),
                    detail: "fixture".into(),
                })
                .collect();
            db.finish(run).await.unwrap();
        }
        drop(db);
        let api = router(app, Arc::new(Admin), "http://localhost:3000".into());
        let detail = finished(&api, &job.id).await;
        let rows = detail["runs"].as_array().unwrap();
        assert_eq!(rows.last().unwrap()["log_tail"], "pre-restart log");
        if passed {
            assert_eq!(rows.len(), 1);
            assert_eq!(detail["job"]["matched"], 1);
        } else {
            assert_eq!(rows.len(), 3);
            assert_eq!(rows[2]["status"], "interrupted");
            assert_eq!(rows[1]["artifact_id"], "bridge-1");
            assert_eq!(rows[0]["artifact_id"], "bridge-2");
        }
    }
}

#[tokio::test]
async fn optimistic_boundary_agreement_associates_intermediates_and_preserves_direct_evidence() {
    let (_dir, app, db) = environment().await;
    db.sync(
        "1.21.9".into(),
        "forge".into(),
        [
            "59.0.1", "59.0.2", "59.0.4", "59.0.5", "59.0.6", "59.0.9",
        ]
        .map(str::to_owned)
        .into(),
    )
    .await
    .unwrap();
    let manifest = json!({
        "schema": 1, "protocol": 1, "artifact_id": "bridge-59",
        "file": "bridge-59.jar", "loader": "forge",
        "mc_versions": ["1.21.9"], "loader_versions": [">=59.0.0"],
        "size": 100, "java_major": 21, "sha256": "9".repeat(64), "bridge_version": "2.0.0"
    });
    std::fs::write(
        app.config()
            .data_root()
            .join("bridge-artifacts/manifests/bridge-59.json"),
        manifest.to_string(),
    )
    .unwrap();

    // Direct pass on both boundaries (59.0.1 and 59.0.9) and direct fail on 59.0.4.
    let store = app.bridge_store();
    store
        .record_evidence(
            "bridge-59",
            &"9".repeat(64),
            &crate::bridge::artifact::VerifiedTarget::direct("1.21.9", "forge", "59.0.9"),
            true,
        )
        .unwrap();
    store
        .record_evidence(
            "bridge-59",
            &"9".repeat(64),
            &crate::bridge::artifact::VerifiedTarget::direct("1.21.9", "forge", "59.0.1"),
            true,
        )
        .unwrap();
    store
        .record_evidence(
            "bridge-59",
            &"9".repeat(64),
            &crate::bridge::artifact::VerifiedTarget::direct("1.21.9", "forge", "59.0.4"),
            false,
        )
        .unwrap();

    let api = router(app, Arc::new(Admin), "http://localhost:3000".into());
    let (code, job) = request(
        &api,
        "/auto-match",
        Some(json!({
            "mc_version": "1.21.9",
            "loader": "forge",
            "optimistic_minor_match": true,
            "stop_on_unmatched": true
        })),
        true,
        true,
    )
    .await;
    assert_eq!(code, 202, "{job}");
    assert_eq!(job["optimistic_minor_match"], true);

    let detail = finished(&api, job["id"].as_str().unwrap()).await;
    assert_eq!(detail["job"]["status"], "completed");
    assert_eq!(detail["total_runs"], 0);
    // 59.0.2 and 59.0.6 get optimistic compatibility; 59.0.4 (direct fail) and 59.0.5 (known-bad) are skipped!
    assert_eq!(detail["job"]["optimistic_matched"], 2, "{detail}");

    let (_, view) = request(&api, "", None, true, false).await;
    let targets = view["targets"].as_array().unwrap();
    let find = |build: &str| {
        targets
            .iter()
            .find(|t| t["mc_version"] == "1.21.9" && t["loader_version"] == build)
            .unwrap()
    };
    for boundary in ["59.0.1", "59.0.9"] {
        assert_eq!(find(boundary)["verified_artifact_ids"], json!(["bridge-59"]));
        assert_eq!(find(boundary)["optimistic_artifact_ids"], json!([]));
    }
    for opt in ["59.0.2", "59.0.6"] {
        assert_eq!(find(opt)["verified_artifact_ids"], json!([]));
        assert_eq!(find(opt)["optimistic_artifact_ids"], json!(["bridge-59"]));
        assert_eq!(
            find(opt)["optimistic_evidence"],
            json!([{"artifact_id": "bridge-59", "low": "59.0.1", "high": "59.0.9"}])
        );
    }
    for excluded in ["59.0.4", "59.0.5"] {
        assert_eq!(find(excluded)["verified_artifact_ids"], json!([]));
        assert_eq!(find(excluded)["optimistic_artifact_ids"], json!([]));
    }
}

#[tokio::test]
async fn optimistic_boundary_mismatch_falls_back_to_direct_without_optimistic_links() {
    let (_dir, app, db) = environment().await;
    db.sync(
        "1.20.4".into(),
        "forge".into(),
        ["49.1.0", "49.1.1", "49.1.2"].map(str::to_owned).into(),
    )
    .await
    .unwrap();
    // High boundary verified with bridge-3, low boundary verified with bridge-2 (mismatch!)
    let store = app.bridge_store();
    store
        .record_evidence(
            "bridge-3",
            &"3".repeat(64),
            &crate::bridge::artifact::VerifiedTarget::direct("1.20.4", "forge", "49.1.2"),
            true,
        )
        .unwrap();
    store
        .record_evidence(
            "bridge-2",
            &"2".repeat(64),
            &crate::bridge::artifact::VerifiedTarget::direct("1.20.4", "forge", "49.1.0"),
            true,
        )
        .unwrap();

    let api = router(app, Arc::new(Admin), "http://localhost:3000".into());
    let (code, job) = request(
        &api,
        "/auto-match",
        Some(json!({
            "mc_version": "1.20.4",
            "loader": "forge",
            "optimistic_minor_match": true,
            "stop_on_unmatched": false
        })),
        true,
        true,
    )
    .await;
    assert_eq!(code, 202, "{job}");
    let detail = finished(&api, job["id"].as_str().unwrap()).await;
    assert_eq!(detail["job"]["status"], "completed");
    assert_eq!(detail["job"]["optimistic_matched"], 0);
    // Intermediate 49.1.1 must have been probed directly (2 candidates tried)
    let runs = detail["runs"].as_array().unwrap();
    assert!(
        runs.iter().any(|r| r["loader_version"] == "49.1.1"),
        "expected direct fallback probe for 49.1.1: {detail}"
    );
}

#[tokio::test]
async fn reverify_optimistic_with_optimistic_minor_match_directly_probes_intermediates() {
    let (_dir, app, db) = environment().await;
    db.sync(
        "1.20.4".into(),
        "forge".into(),
        ["49.2.0", "49.2.1", "49.2.2", "49.2.3"]
            .map(str::to_owned)
            .into(),
    )
    .await
    .unwrap();
    let store = app.bridge_store();
    let sha3 = "3".repeat(64);
    // Boundaries 49.2.3 (high) and 49.2.0 (low) are directly verified with the same artifact.
    for boundary in ["49.2.3", "49.2.0"] {
        store
            .record_evidence(
                "bridge-3",
                &sha3,
                &crate::bridge::artifact::VerifiedTarget::direct("1.20.4", "forge", boundary),
                true,
            )
            .unwrap();
    }
    // Intermediates 49.2.2 and 49.2.1 already carry optimistic evidence from those boundaries.
    let recorded = store
        .record_optimistic_evidence(
            "bridge-3",
            &sha3,
            &[
                crate::bridge::artifact::VerifiedTarget::direct("1.20.4", "forge", "49.2.2"),
                crate::bridge::artifact::VerifiedTarget::direct("1.20.4", "forge", "49.2.1"),
            ],
            "49.2.0",
            "49.2.3",
        )
        .unwrap();
    assert_eq!(recorded, 2);

    let api = router(app.clone(), Arc::new(Admin), "http://localhost:3000".into());
    let (code, job) = request(
        &api,
        "/auto-match",
        Some(json!({
            "mc_version": "1.20.4",
            "loader": "forge",
            "optimistic_minor_match": true,
            "reverify_optimistic": true,
            "stop_on_unmatched": false
        })),
        true,
        true,
    )
    .await;
    assert_eq!(code, 202, "{job}");
    assert_eq!(job["effective_options"]["optimistic_minor_match"], true);
    assert_eq!(job["effective_options"]["reverify_optimistic"], true);

    let detail = finished(&api, job["id"].as_str().unwrap()).await;
    assert_eq!(detail["job"]["status"], "completed");
    assert_eq!(detail["job"]["optimistic_matched"], 0, "{detail}");

    // Both optimistic intermediates must be probed directly (with boundary pin bridge-3 tried first),
    // while the already-direct boundaries must not be re-probed.
    let runs = detail["runs"].as_array().unwrap();
    let probed_builds: Vec<&str> = runs
        .iter()
        .rev()
        .map(|r| r["loader_version"].as_str().unwrap())
        .collect();
    assert!(
        probed_builds.contains(&"49.2.2") && probed_builds.contains(&"49.2.1"),
        "expected direct fallback probes for optimistic intermediates: {detail}"
    );
    assert!(
        !probed_builds.contains(&"49.2.3") && !probed_builds.contains(&"49.2.0"),
        "already-direct boundaries must be skipped: {detail}"
    );
    let first_4922 = runs
        .iter()
        .rev()
        .find(|r| r["loader_version"] == "49.2.2")
        .unwrap();
    assert_eq!(first_4922["artifact_id"], "bridge-3");

    // Once direct verification passes, the intermediate upgrades from Optimistic to Direct.
    store
        .record_evidence(
            "bridge-3",
            &sha3,
            &crate::bridge::artifact::VerifiedTarget::direct("1.20.4", "forge", "49.2.2"),
            true,
        )
        .unwrap();
    let (_, view) = request(&api, "", None, true, false).await;
    let targets = view["targets"].as_array().unwrap();
    let t_upgraded = targets
        .iter()
        .find(|t| t["mc_version"] == "1.20.4" && t["loader_version"] == "49.2.2")
        .unwrap();
    assert_eq!(t_upgraded["verified_artifact_ids"], json!(["bridge-3"]));
    assert_eq!(t_upgraded["optimistic_artifact_ids"], json!([]));
    let t_still_opt = targets
        .iter()
        .find(|t| t["mc_version"] == "1.20.4" && t["loader_version"] == "49.2.1")
        .unwrap();
    assert_eq!(t_still_opt["verified_artifact_ids"], json!([]));
    assert_eq!(t_still_opt["optimistic_artifact_ids"], json!(["bridge-3"]));
}

#[tokio::test]
async fn full_mc_auto_match_runs_across_multiple_mc_versions_and_stops_only_failing_line() {
    let (_dir, app, db) = environment().await;
    // Seed a second MC version (26.1) with fabric
    db.sync("26.1".into(), "fabric".into(), vec!["0.20.1".into()])
        .await
        .unwrap();
    let fab_manifest = json!({
        "schema": 1, "protocol": 1, "artifact_id": "bridge-fab",
        "file": "bridge-fab.jar", "loader": "fabric",
        "mc_versions": ["26.1"], "loader_versions": [">=0.19.0"],
        "size": 100, "java_major": 25, "sha256": "8".repeat(64), "bridge_version": "2.0.0"
    });
    std::fs::write(
        app.config()
            .data_root()
            .join("bridge-artifacts/manifests/bridge-fab.json"),
        fab_manifest.to_string(),
    )
    .unwrap();
    // Mark 26.1 fabric 0.20.1 directly verified so it succeeds/skips while 1.20.4 forge stops its line.
    app.bridge_store()
        .record_evidence(
            "bridge-fab",
            &"8".repeat(64),
            &crate::bridge::artifact::VerifiedTarget::direct("26.1", "fabric", "0.20.1"),
            true,
        )
        .unwrap();

    let api = router(app, Arc::new(Admin), "http://localhost:3000".into());
    let (code, job) = request(
        &api,
        "/auto-match",
        Some(json!({
            "scope": "all",
            "stop_on_unmatched": true,
            "optimistic_minor_match": true
        })),
        true,
        true,
    )
    .await;
    assert_eq!(code, 202, "{job}");
    assert_eq!(job["scope"], "all");
    let detail = finished(&api, job["id"].as_str().unwrap()).await;
    assert_eq!(detail["job"]["status"], "completed");
    let stopped_lines = detail["job"]["stopped_lines"].as_array().unwrap();
    assert_eq!(stopped_lines.len(), 1, "{detail}");
    assert_eq!(stopped_lines[0]["mc_version"], "1.20.4");
    assert_eq!(stopped_lines[0]["loader"], "forge");
    assert_eq!(stopped_lines[0]["loader_version"], "49.0.22");
}

#[tokio::test]
async fn optimistic_bisection_skips_matching_subrange_when_low_or_high_boundary_fails() {
    let (_dir, app, db) = environment().await;
    // Series 49.3.10 .. 49.3.1:
    // - 49.3.10 (high) fails (no direct evidence in offline fixture)
    // - 49.3.9 and 49.3.6 are directly verified with bridge-3
    // - 49.3.1 (low) and 49.3.2 (lo - 1) both fail
    // With stop_on_unmatched=false, after 49.3.10 fails, 49.3.9 succeeds,
    // 49.3.1 & 49.3.2 fail -> bisection probes midpoint 49.3.6 (idx 4), which
    // matches 49.3.9 and optimistically skips 49.3.8 and 49.3.7!
    db.sync(
        "1.20.4".into(),
        "forge".into(),
        (1..=10).map(|i| format!("49.3.{i}")).collect(),
    )
    .await
    .unwrap();
    let store = app.bridge_store();
    let sha3 = "3".repeat(64);
    for b in ["49.3.9", "49.3.6"] {
        store
            .record_evidence(
                "bridge-3",
                &sha3,
                &crate::bridge::artifact::VerifiedTarget::direct("1.20.4", "forge", b),
                true,
            )
            .unwrap();
    }

    let api = router(app, Arc::new(Admin), "http://localhost:3000".into());
    let (code, job) = request(
        &api,
        "/auto-match",
        Some(json!({
            "mc_version": "1.20.4",
            "loader": "forge",
            "optimistic_minor_match": true,
            "stop_on_unmatched": false
        })),
        true,
        true,
    )
    .await;
    assert_eq!(code, 202, "{job}");
    let detail = finished(&api, job["id"].as_str().unwrap()).await;
    assert_eq!(detail["job"]["status"], "completed");
    // 49.3.8 and 49.3.7 MUST be optimistically matched without being probed!
    assert_eq!(detail["job"]["optimistic_matched"], 2, "{detail}");
    let runs = detail["runs"].as_array().unwrap();
    for skipped in ["49.3.8", "49.3.7"] {
        assert!(
            !runs.iter().any(|r| r["loader_version"] == skipped),
            "{skipped} should have been optimistically skipped: {detail}"
        );
    }
    let (_, view) = request(&api, "", None, true, false).await;
    let targets = view["targets"].as_array().unwrap();
    for opt in ["49.3.8", "49.3.7"] {
        let row = targets
            .iter()
            .find(|t| t["mc_version"] == "1.20.4" && t["loader_version"] == opt)
            .unwrap();
        assert_eq!(row["optimistic_artifact_ids"], json!(["bridge-3"]));
        assert_eq!(
            row["optimistic_evidence"],
            json!([{"artifact_id": "bridge-3", "low": "49.3.6", "high": "49.3.9"}])
        );
    }
}

#[tokio::test]
async fn optimistic_low_boundary_failure_steps_up_to_next_build_before_bisecting() {
    let (_dir, app, db) = environment().await;
    // Series 49.4.10 .. 49.4.1:
    // - 49.4.10 (high) and 49.4.2 (lo - 1) are directly verified with bridge-3
    // - 49.4.1 (lo) fails
    // Stepping up from 49.4.1 to 49.4.2 must immediately match 49.4.10 and
    // optimistically associate ALL 7 builds 49.4.9..49.4.3 with ZERO probes on them!
    db.sync(
        "1.20.4".into(),
        "forge".into(),
        (1..=10).map(|i| format!("49.4.{i}")).collect(),
    )
    .await
    .unwrap();
    let store = app.bridge_store();
    let sha3 = "3".repeat(64);
    for b in ["49.4.10", "49.4.2"] {
        store
            .record_evidence(
                "bridge-3",
                &sha3,
                &crate::bridge::artifact::VerifiedTarget::direct("1.20.4", "forge", b),
                true,
            )
            .unwrap();
    }

    let api = router(app, Arc::new(Admin), "http://localhost:3000".into());
    let (code, job) = request(
        &api,
        "/auto-match",
        Some(json!({
            "mc_version": "1.20.4",
            "loader": "forge",
            "optimistic_minor_match": true,
            "stop_on_unmatched": false
        })),
        true,
        true,
    )
    .await;
    assert_eq!(code, 202, "{job}");
    let detail = finished(&api, job["id"].as_str().unwrap()).await;
    assert_eq!(detail["job"]["status"], "completed");
    assert_eq!(detail["job"]["optimistic_matched"], 7, "{detail}");
    let runs = detail["runs"].as_array().unwrap();
    // Only 49.4.1 should have been probed (2 candidate attempts); 49.4.3..49.4.9 must not be probed.
    assert_eq!(runs.len(), 2, "{detail}");
    assert!(runs.iter().all(|r| r["loader_version"] == "49.4.1"));
}
