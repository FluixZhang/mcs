use super::*;

#[tokio::test]
async fn retarget_requires_explicit_mapping_and_matching_primary_id_and_preserves_old_plan_on_failure(
) {
    let f = Fixture::new(ROOT).await;
    let needs_lib = jar("rootmod", "2.0", json!({"support":">=2.0.0"}));
    let independent = jar("rootmod", "3.0", json!({}));
    let wrong = jar("different", "3.0", json!({}));
    let mut rows = catalog(&needs_lib, &[]);
    for (project, bytes) in [("Other", wrong), ("NewRoot", independent.clone())] {
        rows.insert(
            ("mr".into(), project.into(), "v3".into()),
            ("new-3.jar", bytes),
        );
    }
    CATALOG
        .scope(rows, async {
            let v = f.create().await;
            assert_eq!(v.phase, "review");
            let mut unconfirmed = choice(ROOT, "NewRoot", "v3");
            unconfirmed.target.manual_project = false;
            for invalid in [unconfirmed, choice(ROOT, "Other", "v3")] {
                assert!(matches!(
                    f.act(&v, Action::Plan(vec![invalid])).await,
                    Err(AppError::Conflict(_))
                ));
                assert_eq!(
                    read_view(&f.app, ACTOR, INSTANCE, Some(&v.id))
                        .await
                        .unwrap()
                        .unwrap()
                        .revision,
                    v.revision
                );
                f.assert_initial();
            }
            let reviewed = f
                .act(&v, Action::Plan(vec![choice(ROOT, "NewRoot", "v3")]))
                .await
                .unwrap();
            assert_eq!(reviewed.target.project_id, "NewRoot");
            assert!(reviewed.accepted.is_empty());
            assert_eq!(
                reviewed.phase, "review",
                "retargeting is not a confirmation"
            );
            f.assert_initial();
            assert_eq!(
                f.act(&reviewed, Action::Confirm(vec![]))
                    .await
                    .unwrap()
                    .phase,
                "completed"
            );
            assert_eq!(fs::read(f.mods.join("new-3.jar")).unwrap(), independent);
        })
        .await;
    f.app.shutdown().await.unwrap();
}
