use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

fn epoch_seconds() -> Result<i64, AppError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .ok_or(AppError::Unavailable)
}

impl Application {
    pub async fn backup_settings(&self, id: &str) -> Result<BackupSettings, AppError> {
        Ok(self.store.backup_settings(id).await?)
    }

    pub async fn update_backup_settings(
        &self,
        id: &str,
        settings: BackupSettings,
    ) -> Result<BackupSettings, AppError> {
        settings.validate()?;
        self.store
            .set_backup_settings(id, settings, epoch_seconds()?)
            .await?;
        Ok(settings)
    }

    pub fn spawn_backup_scheduler(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(app) = weak.upgrade() else {
                    break;
                };
                if app.closing.load(Ordering::Acquire) {
                    break;
                }
                if let Err(error) = app.dispatch_due_backups(epoch_seconds()).await {
                    tracing::error!(%error, "Automatic backup schedule check failed");
                }
                drop(app);
                tokio::time::sleep(Duration::from_secs(15)).await;
            }
        })
    }

    async fn dispatch_due_backups(
        self: &Arc<Self>,
        now: Result<i64, AppError>,
    ) -> Result<(), AppError> {
        // Workers retain this slot through publication/audit. While any manual or
        // automatic archive is active, leave ALL other deadlines untouched.
        if self.archive_slot.try_lock().is_err() {
            return Ok(());
        }
        let claim = now?;
        for id in self.store.claim_backups(claim).await? {
            if self.closing.load(Ordering::Acquire) {
                break;
            }
            if let Err(error) = self.submit_backup(&id, "scheduler", true).await {
                if matches!(error, AppError::Conflict(_)) {
                    // A manual submission can win the slot between our check and
                    // admission. Retry later, behind instances that are already due.
                    self.store.retry_backup_claim(&id, claim).await?;
                }
                tracing::info!(instance_id=%id, %error, "Automatic backup not admitted");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn overdue_instances_make_progress_after_global_slot_releases() {
        let (app, _temp) = super::super::tests::application_with_bridge_instance().await;
        let ids = ["forge-one", "forge-two"];
        let mut other = app.get(ids[0]).await.unwrap();
        other.metadata.id = ids[1].into();
        other.metadata.instance_dir = app.config.instances_root.join(ids[1]);
        other.metadata.launch_spec.working_dir = other.metadata.instance_dir.clone();
        std::fs::create_dir(&other.metadata.instance_dir).unwrap();
        app.commit_registration(other.metadata).await.unwrap();
        let mut dat = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        // NBT root containing a Data compound with a LevelName string.
        dat.write_all(b"\x0a\0\0\x0a\0\x04Data\x08\0\x09LevelName\0\x04Demo\0\0")
            .unwrap();
        let dat = dat.finish().unwrap();
        for id in ids {
            let world = app.config.instances_root.join(id).join("world");
            std::fs::create_dir(&world).unwrap();
            std::fs::write(world.join("level.dat"), &dat).unwrap();
            app.store
                .set_backup_settings(
                    id,
                    BackupSettings {
                        enabled: true,
                        ..Default::default()
                    },
                    0,
                )
                .await
                .unwrap();
        }
        // Simulate a manual archive already in flight when both schedules become due.
        let manual = app.archive_slot.lock().await;
        app.dispatch_due_backups(Ok(20_000)).await.unwrap();
        assert!(app
            .store
            .list_operations(OperationQuery::default())
            .await
            .unwrap()
            .items
            .is_empty());
        drop(manual);
        let mut clock = 20_000;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                clock += 15;
                app.dispatch_due_backups(Ok(clock)).await.unwrap();
                let items = app
                    .store
                    .list_operations(OperationQuery::default())
                    .await
                    .unwrap()
                    .items;
                assert!(items.len() <= 2);
                if items.len() == 2
                    && items
                        .iter()
                        .all(|op| op.status == OperationStatus::Finished)
                {
                    for id in ids {
                        let op = items.iter().find(|op| op.instance_id == id).unwrap();
                        assert_eq!(op.kind, "backup_create");
                        assert_eq!(op.context["trigger"], "interval");
                        assert_eq!(op.result.as_ref().unwrap().code, "succeeded", "{op:?}");
                        assert!(app
                            .config
                            .instances_root
                            .join(id)
                            .join(".mcs/backup")
                            .read_dir()
                            .unwrap()
                            .filter_map(Result::ok)
                            .any(|e| e.path().extension() == Some(OsStr::new("zip"))));
                    }
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();
        app.shutdown().await.unwrap();
    }
}
