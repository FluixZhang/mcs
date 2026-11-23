use super::*;

#[tokio::test]
async fn identical_bytes_repair_filename_preserving_platform_disable_suffix() {
    let f = Fixture::new("renamed.jar.client-only-disabled").await;
    CATALOG
        .scope(catalog(&f.old, &[]), async {
            let v = f.create().await;
            assert_eq!(v.phase, "completed", "{:?}", v.message);
            let destination = format!("{ROOT_NEW}.client-only-disabled");
            assert_eq!(v.changed_files, [destination.as_str()]);
            assert!(!f.mods.join(&f.root_name).exists());
            assert_eq!(fs::read(f.mods.join(destination)).unwrap(), f.old);
        })
        .await;
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn identical_name_and_bytes_remain_untouched() {
    let f = Fixture::new(ROOT_NEW).await;
    CATALOG
        .scope(catalog(&f.old, &[]), async {
            let v = f.create().await;
            assert_eq!(v.phase, "failed");
            assert!(v.changed_files.is_empty());
            f.assert_initial();
        })
        .await;
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn duplicate_provider_filename_rejects_replan_and_preserves_review() {
    let f = Fixture::new(ROOT).await;
    let mut rows = catalog(
        &jar("rootmod", "2", json!({"support":">=2"})),
        &jar("support", "2", json!({})),
    );
    rows.get_mut(&("mr".into(), "Lib".into(), "LibV2".into()))
        .unwrap()
        .0 = ROOT_NEW;
    CATALOG
        .scope(rows, async {
            let v = f.create().await;
            assert_eq!(v.phase, "review");
            assert!(matches!(
                f.act(&v, Action::Plan(vec![choice(LIB, "Lib", "LibV2")]))
                    .await,
                Err(AppError::Conflict(_))
            ));
            f.assert_initial();
            let loaded = read_view(&f.app, ACTOR, INSTANCE, Some(&v.id))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(loaded.revision, v.revision);
            assert_eq!(loaded.edits.len(), 1);
            f.act(&v, Action::Cancel).await.unwrap();
        })
        .await;
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn recovery_distinguishes_incomplete_rename_from_legacy_in_place_publish() {
    for legacy in [false, true] {
        let f = Fixture::new(ROOT).await;
        let bytes = jar("rootmod", "2", json!({"support":">=2"}));
        CATALOG
            .scope(catalog(&bytes, &[]), async {
                let v = f.create().await;
                let root = File::open(f.mods.parent().unwrap()).unwrap();
                let mut r = storage::load(&root, INSTANCE).unwrap().unwrap();
                if legacy {
                    r.view.edits[0].destination.clear();
                    audit::transition(&f.app, &root, &mut r, "review", "legacy review")
                        .await
                        .unwrap();
                    let accepted = r
                        .view
                        .analysis
                        .as_ref()
                        .unwrap()
                        .required_acceptances
                        .clone();
                    assert!(matches!(
                        f.act(&r.view, Action::Confirm(accepted)).await,
                        Err(AppError::Conflict(_))
                    ));
                    f.assert_initial();
                }
                audit::transition(
                    &f.app,
                    &root,
                    &mut r,
                    "executing",
                    "fixture worker entered publish",
                )
                .await
                .unwrap();
                fs::write(f.mods.join(ROOT), &bytes).unwrap();
                let recovered = f.act(&r.view, Action::Recover).await.unwrap();
                assert_eq!(recovered.phase, if legacy { "completed" } else { "failed" });
                assert_eq!(recovered.changed_files, [ROOT]);
                assert!(!f.mods.join(ROOT_NEW).exists());
                assert_eq!(fs::read(f.mods.join(ROOT)).unwrap(), bytes);
                assert_eq!(recovered.id, v.id);
            })
            .await;
        f.app.shutdown().await.unwrap();
    }
}
