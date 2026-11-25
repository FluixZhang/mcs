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
    app.bridge_store().record_evidence("bridge-2", &"2".repeat(64), &crate::bridge::artifact::VerifiedTarget {
        loader: "forge".into(), mc_version: "1.20.4".into(), loader_version: "49.0.22".into(),
    }, true).unwrap();
    let api = router(app, Arc::new(Admin), "http://localhost:3000".into());
    let q = json!({"mc_version":"1.20.4","loader":"forge","stop_on_unmatched":false});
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
        mc_version: "1.20.4".into(),
        loader: "forge".into(),
        loader_version: exact.then(|| "49.0.22".into()),
        stop_on_unmatched: None,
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
    let target = crate::bridge::artifact::VerifiedTarget {
        mc_version: "1.20.4".into(),
        loader: "forge".into(),
        loader_version: "49.0.22".into(),
    };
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
            mc_version: "1.20.4".into(),
            loader: "forge".into(),
            loader_version: Some(build.into()),
            stop_on_unmatched: None,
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
