use super::super::tests::lifecycle_application;
use super::*;

async fn terminal(app: &Application, op: &str) -> OperationDetail {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let detail = app.operation_snapshot("life", op).await.unwrap();
            if detail.operation.status == OperationStatus::Finished {
                return detail;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

async fn wait_file(path: &Path) {
    tokio::time::timeout(Duration::from_secs(4), async {
        while !path.is_file() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn countdown_excludes_competing_work_broadcasts_without_bridge_and_shutdown_drains() {
    let (app, temp) = lifecycle_application().await;
    let java = temp.path().join("java/java");
    let script = std::fs::read_to_string(&java).unwrap().replace(
        "  if [ \"$line\"",
        "  echo \"$line\" >> commands\n  if [ \"$line\"",
    );
    std::fs::write(java, script).unwrap();
    assert!(matches!(
        app.submit_lifecycle_action("life", "restart", 0, "a", false)
            .await,
        Err(AppError::Conflict(_))
    ));
    app.start("life", "test").await.unwrap();
    let (a, b) = tokio::join!(
        app.submit_lifecycle_action("life", "restart", 30, "manual", false),
        app.submit_lifecycle_action("life", "stop", 30, "scheduler", true)
    );
    let op = match (a, b) {
        (Ok(op), Err(AppError::Conflict(_))) | (Err(AppError::Conflict(_)), Ok(op)) => op,
        other => panic!("{other:?}"),
    };
    assert!(matches!(app.stop("life").await, Err(AppError::Conflict(_))));
    assert!(matches!(
        app.start("life", "test").await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        app.manager.create_instance_backup("life", None).await,
        Err(InstanceError::LifecycleBusy)
    ));
    assert!(matches!(
        app.manager.restore_instance_backup("life", "old").await,
        Err(InstanceError::LifecycleBusy)
    ));
    assert!(matches!(
        crate::short_operation::ShortOperation::begin(&app, "life", "file_edit").await,
        Err(AppError::Conflict(_))
    ));
    for command in ["stop", "minecraft:stop", "say test"] {
        assert!(matches!(
            app.send_console_command("life", command).await,
            Err(AppError::Conflict(_))
        ));
    }
    let commands = temp.path().join("instances/life/commands");
    wait_file(&commands).await;
    assert!(std::fs::read_to_string(commands)
        .unwrap()
        .starts_with("say "));
    app.shutdown().await.unwrap();
    let detail = terminal(&app, &op).await;
    assert_eq!(detail.operation.result.unwrap().code, "interrupted");
    assert!(detail
        .events
        .iter()
        .any(|e| e.kind == "lifecycle_announcement" && e.details["remaining_seconds"] == 30));
    assert_eq!(app.runs("life").await.unwrap().len(), 1);
}

#[tokio::test]
async fn original_run_crash_during_countdown_never_restarts_and_next_run_survives() {
    let (app, _temp) = lifecycle_application().await;
    let pid = app
        .start("life", "test")
        .await
        .unwrap()
        .metadata
        .pid
        .unwrap();
    let op = app
        .submit_lifecycle_action("life", "restart", 10, "test", false)
        .await
        .unwrap();
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
    assert_eq!(
        terminal(&app, &op).await.operation.result.unwrap().code,
        "failed"
    );
    assert_eq!(app.runs("life").await.unwrap().len(), 1);
    app.recover("life").await.unwrap();
    app.start("life", "other").await.unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_during_graceful_stop_forbids_spawn_and_conflicts_do_not_queue() {
    let (app, temp) = lifecycle_application().await;
    let java = temp.path().join("java/java");
    let stop_received = temp.path().join("instances/life/stopping");
    let release = temp.path().join("instances/life/release");
    let script = std::fs::read_to_string(&java).unwrap().replace(
        "then exit 0; fi\ndone",
        "then touch stopping; while [ ! -f release ]; do sleep .02; done; exit 0; fi\ndone",
    );
    std::fs::write(java, script).unwrap();
    app.start("life", "test").await.unwrap();
    let op = app
        .submit_lifecycle_action("life", "restart", 0, "manual", false)
        .await
        .unwrap();
    wait_file(&stop_received).await;
    assert!(matches!(
        tokio::time::timeout(Duration::from_millis(300), app.stop("life"))
            .await
            .unwrap(),
        Err(AppError::Conflict(_))
    ));
    let clone = app.clone();
    let shutdown = tokio::spawn(async move { clone.shutdown().await });
    while !app.is_closing() {
        tokio::task::yield_now().await;
    }
    std::fs::write(release, "").unwrap();
    shutdown.await.unwrap().unwrap();
    assert_eq!(
        terminal(&app, &op).await.operation.result.unwrap().code,
        "interrupted"
    );
    assert_eq!(app.runs("life").await.unwrap().len(), 1);
}

#[tokio::test]
async fn immediate_restart_then_stop_uses_distinct_run_and_no_announcement() {
    let (app, _temp) = lifecycle_application().await;
    app.start("life", "test").await.unwrap();
    let shared = app.manager.mutation_lease("life").unwrap();
    assert!(matches!(
        app.submit_lifecycle_action("life", "restart", 0, "test", false)
            .await,
        Err(AppError::Conflict(_))
    ));
    drop(shared);
    for action in ["restart", "stop"] {
        let op = app
            .submit_lifecycle_action("life", action, 0, "caller", false)
            .await
            .unwrap();
        let detail = terminal(&app, &op).await;
        assert_eq!(detail.operation.result.unwrap().code, "succeeded");
        assert!(detail.events.is_empty());
    }
    let runs = app.runs("life").await.unwrap();
    assert_eq!(runs.len(), 2);
    assert_ne!(runs[0].id, runs[1].id);
    assert_eq!(runs[0].actor_sub, "caller");
    assert_eq!(
        app.get("life").await.unwrap().metadata.state,
        InstanceState::Stopped
    );
}

#[tokio::test]
async fn legacy_stop_and_start_exclude_world_mutations_and_each_other_before_global_gate() {
    let (app, _temp) = lifecycle_application().await;
    let gate = app.gate.lock().await;
    let start = app.start("life", "first");
    tokio::pin!(start);
    assert!(futures_util::poll!(&mut start).is_pending());
    assert!(matches!(app.stop("life").await, Err(AppError::Conflict(_))));
    assert!(matches!(
        app.manager.create_instance_backup("life", None).await,
        Err(InstanceError::LifecycleBusy)
    ));
    assert!(matches!(
        app.manager.restore_instance_backup("life", "a").await,
        Err(InstanceError::LifecycleBusy)
    ));
    assert!(matches!(
        app.manager.reset_instance_dimension("life", "DIM1").await,
        Err(InstanceError::LifecycleBusy)
    ));
    drop(gate);
    start.await.unwrap();
    let gate = app.gate.lock().await;
    let stop = app.stop("life");
    tokio::pin!(stop);
    assert!(futures_util::poll!(&mut stop).is_pending());
    assert!(matches!(
        app.manager.start_instance("life").await,
        Err(InstanceError::LifecycleBusy)
    ));
    assert!(matches!(
        app.manager.create_instance_backup("life", None).await,
        Err(InstanceError::LifecycleBusy)
    ));
    drop(gate);
    stop.await.unwrap();
}

#[test]
fn countdown_notices_report_whole_minutes_and_skip_expired_thresholds() {
    for (remaining, expected) in [
        (600, "10 分钟"),
        (300, "5 分钟"),
        (60, "1 分钟"),
        (30, "30 秒"),
        (10, "10 秒"),
    ] {
        assert!(announcement(remaining, Duration::ZERO, "重启")
            .unwrap()
            .contains(expected));
        assert!(announcement(remaining, Duration::from_secs(4), "关闭").is_none());
    }
    assert!(announcement(0, Duration::ZERO, "关闭").is_none());
}
