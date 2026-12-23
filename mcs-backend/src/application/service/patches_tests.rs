use super::super::tests::application_with_bridge_instance;
use super::*;

async fn terminal(app: &Application, id: &str) -> Operation {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let op = app
                .operation_snapshot("forge-one", id)
                .await
                .unwrap()
                .operation;
            if op.status == OperationStatus::Finished {
                return op;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn patch_mod_reanalysis_has_one_identity_and_all_owned_logs_cleanup() {
    use std::io::{Cursor, Write};
    let (app, _temp) = application_with_bridge_instance().await;
    let dir = app.get("forge-one").await.unwrap().metadata.instance_dir;
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        "mods/resources/lang.json",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(b"{}").unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let id = app
        .create_patch(
            "forge-one".into(),
            "owner".into(),
            "mods.zip".into(),
            bytes.len() as u64,
        )
        .await
        .unwrap();
    app.upload_patch("forge-one", "owner", &id, Body::from(bytes))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let task = app.patch_task("forge-one", "owner", &id).await.unwrap();
            if task["phase"] == "awaiting_confirmation" {
                break;
            }
            assert_ne!(task["phase"], "failed");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    app.confirm_patch("forge-one", "owner", &id, Vec::new())
        .await
        .unwrap();
    let op = terminal(&app, &id).await;
    assert_eq!(op.result.as_ref().unwrap().code, "succeeded");
    assert_eq!(
        op.result.as_ref().unwrap().payload["dependency_reanalysis_succeeded"],
        true
    );
    assert_eq!(op.logs.len(), 3);
    let page = app
        .store
        .list_operations(OperationQuery {
            instance_id: Some("forge-one".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        page.items.len(),
        1,
        "native follow-ups must remain internal steps"
    );
    tokio::time::sleep(Duration::from_millis(10)).await;
    app.delete_operation("forge-one", &id).await.unwrap();
    for log in &op.logs {
        assert!(!dir
            .join(".mcs/operations")
            .join(crate::application::model::operation_log_subdir(&log.id))
            .join(format!("{}.log", log.id))
            .exists());
    }
    assert!(
        dir.join("mods/resources/lang.json").exists(),
        "installed files are not owned logs"
    );
    assert_eq!(
        std::fs::read_dir(patch_workspace_root(app.config()).unwrap())
            .unwrap()
            .count(),
        0
    );
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn patch_created_before_upload_excludes_other_mutations_and_cancel_drains() {
    let (app, _temp) = application_with_bridge_instance().await;
    let id = app
        .create_patch("forge-one".into(), "owner".into(), "test.zip".into(), 100)
        .await
        .unwrap();
    let op = app
        .operation_snapshot("forge-one", &id)
        .await
        .unwrap()
        .operation;
    assert_eq!(op.phase, "uploading");
    assert_eq!(op.logs.len(), 1);
    assert_eq!(op.owner_sub.as_deref(), Some("owner"));
    assert!(app.mutation_lease("forge-one").is_err());
    assert!(matches!(
        app.start("forge-one", "owner").await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        app.create_patch("forge-one".into(), "owner".into(), "two.zip".into(), 10)
            .await,
        Err(Error::App(AppError::Conflict(_)))
    ));
    assert!(matches!(
        app.cancel_patch("forge-one", "different", &id).await,
        Err(Error::Missing)
    ));
    app.cancel_patch("forge-one", "owner", &id).await.unwrap();
    let op = terminal(&app, &id).await;
    assert_eq!(op.result.unwrap().code, "cancelled");
    app.shutdown().await.unwrap();
    assert!(app.mutation_lease("forge-one").is_ok());
    assert!(op.context["task"].get("items").is_none());
}
#[tokio::test]
async fn patch_short_upload_fails_releases_workspace_and_shutdown_cancels_idle() {
    let (app, _temp) = application_with_bridge_instance().await;
    let id = app
        .create_patch("forge-one".into(), "owner".into(), "test.zip".into(), 100)
        .await
        .unwrap();
    assert!(app
        .upload_patch("forge-one", "owner", &id, Body::from("too short"))
        .await
        .is_err());
    assert_eq!(terminal(&app, &id).await.result.unwrap().code, "failed");
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(
        std::fs::read_dir(patch_workspace_root(app.config()).unwrap())
            .unwrap()
            .count(),
        0
    );
    let next = app
        .create_patch("forge-one".into(), "owner".into(), "next.zip".into(), 100)
        .await
        .unwrap();
    app.shutdown().await.unwrap();
    assert_eq!(
        terminal(&app, &next).await.result.unwrap().code,
        "cancelled"
    );
}
#[tokio::test]
async fn patch_restart_recovery_is_terminal_and_stale_cleanup_does_not_follow_links() {
    let (app, temp) = application_with_bridge_instance().await;
    let mut op = Operation::new("forge-one", "patch", "patch-old", "patch_apply", &now());
    op.phase = "copying".into();
    app.persist_operation(op.clone()).await.unwrap();
    app.store.recover_operations().await.unwrap();
    let recovered = app
        .operation_snapshot("forge-one", &op.id)
        .await
        .unwrap()
        .operation;
    assert_eq!(recovered.status, OperationStatus::Finished);
    assert_eq!(recovered.result.unwrap().code, "outcome_unknown");
    let workspace = patch_workspace_root(app.config()).unwrap();
    std::fs::create_dir(workspace.join("patch-old")).unwrap();
    std::fs::write(workspace.join("patch-old/content"), b"stale").unwrap();
    let outside = temp.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("keep"), b"keep").unwrap();
    std::os::unix::fs::symlink(&outside, workspace.join("patch-link")).unwrap();
    cleanup_stale_workspaces(app.config()).unwrap();
    assert!(outside.join("keep").is_file());
    assert_eq!(std::fs::read_dir(workspace).unwrap().count(), 0);
    app.shutdown().await.unwrap();
}
#[tokio::test(start_paused = true)]
async fn patch_abandoned_upload_and_confirmation_have_bounded_wait() {
    let (_tx, mut rx) = mpsc::channel(1);
    let (_cancel, mut cancel) = watch::channel(false);
    let (_shutdown, mut shutdown) = watch::channel(false);
    assert!(next_command(&mut rx, &mut cancel, &mut shutdown)
        .await
        .is_none());
}
#[tokio::test]
async fn patch_disconnected_upload_drains_and_releases_lifecycle_lease() {
    let (app, _temp) = application_with_bridge_instance().await;
    let id = app
        .create_patch("forge-one".into(), "owner".into(), "test.zip".into(), 100)
        .await
        .unwrap();
    let upload_app = app.clone();
    let operation = id.clone();
    let upload = tokio::spawn(async move {
        let body = Body::from_stream(futures_util::stream::pending::<
            Result<axum::body::Bytes, std::io::Error>,
        >());
        upload_app
            .upload_patch("forge-one", "owner", &operation, body)
            .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    upload.abort();
    let _ = upload.await;
    assert_eq!(terminal(&app, &id).await.result.unwrap().code, "failed");
    app.shutdown().await.unwrap();
    assert!(app.mutation_lease("forge-one").is_ok());
}
#[test]
fn patch_decisions_require_exact_conflicts_and_summary_does_not_embed_plan() {
    let item = PatchItem {
        path: "config/a".into(),
        size: 1,
        conflict: true,
    };
    assert!(validate_decisions(std::slice::from_ref(&item), &[]).is_err());
    assert!(validate_decisions(
        std::slice::from_ref(&item),
        &[Decision {
            path: "config/a".into(),
            resolution: "overwrite".into()
        }]
    )
    .is_ok());
    assert!(validate_decisions(
        &[item],
        &[Decision {
            path: "config/a".into(),
            resolution: "invalid".into()
        }]
    )
    .is_err());
    let view = PatchTask {
        operation_id: "op".into(),
        filename: "a.zip".into(),
        phase: "awaiting_confirmation".into(),
        completed: 0,
        total: Some(4096),
        items: (0..4096)
            .map(|i| PatchItem {
                path: format!("config/very-long-resource-name-{i}"),
                size: 2,
                conflict: true,
            })
            .collect(),
        error: None,
    };
    assert!(serde_json::to_vec(&task_summary(&view)).unwrap().len() < 1024);
}
