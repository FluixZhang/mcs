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
                f.act(&reviewed, Action::Confirm(reviewed.analysis.as_ref().unwrap().required_acceptances.clone()))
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

/// Homestead's local Expanded Delight is not byte-identical to the CF release.
/// Even the same filename and version cannot bind the local bytes automatically.
#[tokio::test]
async fn unassociated_expanded_delight_can_upgrade_from_manually_confirmed_curseforge_project() {
    let file = "expandeddelight-0.3.2.jar";
    let f = Fixture::with_root(file, jar("expandeddelight", "0.3.2", json!({}))).await;
    let next = jar("expandeddelight", "0.3.2", json!({"minecraft": "1.20.1"}));
    assert_ne!(next, f.old);
    let catalog = BTreeMap::from([
        (("cf".into(), "620770".into(), "5708081".into()), (file, next.clone())),
        (("cf".into(), "123".into(), "901".into()), (file, jar("expandeddelights", "0.3.3", json!({})))),
    ]);
    CATALOG.scope(catalog, async {
        for (project, version, manual, allowed) in [("620770", "5708081", false, false), ("123", "901", true, false), ("620770", "5708081", true, true)] {
            let mut c = choice(file, project, version);
            c.target.provider = "cf".into();
            c.target.manual_project = manual;
            let view = workflow::create(&f.app, INSTANCE, ACTOR, Create { sha512: digest(&f.old), choice: c }).await.unwrap();
            if !allowed {
                assert_eq!(view.phase, "failed");
                assert!(view.message.as_deref().unwrap().contains("项目未与原文件匹配"));
                f.assert_initial();
                continue;
            }
            assert_eq!(view.target.provider, "cf");
            let done = if view.phase == "review" {
                f.act(&view, Action::Confirm(view.analysis.as_ref().unwrap().required_acceptances.clone())).await.unwrap()
            } else { view };
            assert_eq!(done.phase, "completed", "{:?}", done.message);
            assert_eq!(fs::read(f.mods.join(file)).unwrap(), next);
        }
    }).await;
    f.app.shutdown().await.unwrap();
}
