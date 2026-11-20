use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

fn epoch_seconds() -> Result<u64, AppError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|t| t.as_secs())
        .map_err(|_| AppError::Unavailable)
}

impl Application {
    pub async fn restart_settings(&self, id: &str) -> Result<RestartSettings, AppError> {
        Ok(self.store.restart_settings(id).await?)
    }

    pub async fn update_restart_settings(
        &self,
        id: &str,
        enabled: bool,
        time: String,
        delay_seconds: u64,
    ) -> Result<RestartSettings, AppError> {
        let settings = RestartSettings::validated(enabled, time, delay_seconds)?;
        self.store
            .set_restart_settings(id, settings.clone(), (epoch_seconds()? / 60) as i64)
            .await?;
        Ok(settings)
    }

    pub fn spawn_restart_scheduler(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Ok(now) = epoch_seconds() else {
                    break;
                };
                // Start at the next wall-clock boundary, never replay a missed minute.
                tokio::time::sleep(Duration::from_secs(60 - now % 60)).await;
                let Some(app) = weak.upgrade() else {
                    break;
                };
                if app.closing.load(Ordering::Acquire) {
                    break;
                }
                if let Err(error) = app
                    .dispatch_daily_restarts(|| epoch_seconds().map(|s| s / 60))
                    .await
                {
                    tracing::error!(%error, "Daily restart schedule check failed");
                }
            }
        })
    }

    async fn dispatch_daily_restarts(
        self: &Arc<Self>,
        current_minute: impl Fn() -> Result<u64, AppError>,
    ) -> Result<(), AppError> {
        let minute = current_minute()?;
        // Consume even stopped/busy occurrences. A failed admission, database restart,
        // or process crash must not leave work queued for later in the day.
        for (id, delay) in self.store.claim_restarts(minute as i64).await? {
            if self.closing.load(Ordering::Acquire) || current_minute()? != minute {
                break;
            }
            if let Err(error) = self
                .submit_lifecycle_action(&id, "restart", delay, "scheduler", true)
                .await
            {
                tracing::info!(instance_id = %id, %error, "Daily restart was not admitted");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stopped_instance_is_skipped_and_its_daily_attempt_consumed() {
        let (app, _temp) = super::super::tests::application_with_bridge_instance().await;
        let id = "forge-one";
        let minute = 17 * 60; // 01:00 Asia/Shanghai
        let settings = RestartSettings::validated(true, "01:00".into(), 10).unwrap();
        app.store
            .set_restart_settings(id, settings, minute - 1)
            .await
            .unwrap();
        app.dispatch_daily_restarts(|| Ok(minute as u64))
            .await
            .unwrap();
        assert!(app.store.claim_restarts(minute).await.unwrap().is_empty());
        assert!(app
            .store
            .list_operations(OperationQuery::default())
            .await
            .unwrap()
            .items
            .is_empty());
        assert_eq!(
            app.get(id).await.unwrap().metadata.state,
            InstanceState::Stopped
        );
    }
}
