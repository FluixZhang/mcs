use super::*;
use crate::application::RestartSettings;

pub(super) fn migrate(tx: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS daily_restart_settings (
        instance_id TEXT PRIMARY KEY NOT NULL REFERENCES instances(id) ON DELETE CASCADE,
        enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),
        time TEXT NOT NULL,
        delay_seconds INTEGER NOT NULL CHECK(delay_seconds >= 0),
        edited_minute INTEGER NOT NULL,
        last_claimed_day INTEGER
    ); CREATE INDEX IF NOT EXISTS enabled_restart_times ON daily_restart_settings(time) WHERE enabled=1;")
    .map_err(database_error)
}

impl SqliteStore {
    pub(super) async fn read_restart_settings(
        &self,
        id: String,
    ) -> Result<RestartSettings, StoreError> {
        self.execute(move |db| {
            db.query_row(
                "SELECT s.enabled, s.time, s.delay_seconds FROM instances i
                LEFT JOIN daily_restart_settings s ON i.id=s.instance_id WHERE i.id=?1",
                [&id],
                |r| {
                    let mut view = RestartSettings::default();
                    if let Some(enabled) = r.get::<_, Option<bool>>(0)? {
                        view.enabled = enabled;
                        view.time = r.get(1)?;
                        view.delay_seconds = r.get(2)?;
                    }
                    Ok(view)
                },
            )
            .optional()
            .map_err(database_error)?
            .ok_or(StoreError::NotFound(id))
        })
        .await
    }

    pub(super) async fn write_restart_settings(
        &self,
        id: String,
        s: RestartSettings,
        minute: i64,
    ) -> Result<(), StoreError> {
        self.execute(move |db| {
            // INSERT ... SELECT gives 404 for missing instances and preserves the durable
            // day watermark across edits (including disable/enable cycles).
            let count = db.execute("INSERT INTO daily_restart_settings(instance_id, enabled, time, delay_seconds, edited_minute)
                SELECT id, ?2, ?3, ?4, ?5 FROM instances WHERE id=?1
                ON CONFLICT(instance_id) DO UPDATE SET enabled=excluded.enabled,time=excluded.time,
                delay_seconds=excluded.delay_seconds,edited_minute=excluded.edited_minute",
                params![id, s.enabled, s.time, s.delay_seconds, minute]).map_err(database_error)?;
            if count == 0 { Err(StoreError::NotFound(id)) } else { Ok(()) }
        }).await
    }

    pub(super) async fn claim_due_restarts(
        &self,
        minute: i64,
    ) -> Result<Vec<(String, u64)>, StoreError> {
        // Shanghai uses UTC+08:00, independent of the host/container timezone.
        let local = minute + 8 * 60;
        let day = local.div_euclid(1440);
        let hhmm = format!(
            "{:02}:{:02}",
            local.rem_euclid(1440) / 60,
            local.rem_euclid(60)
        );
        self.execute(move |db| {
            let mut stmt = db.prepare("UPDATE daily_restart_settings SET last_claimed_day=?1
                WHERE enabled=1 AND time=?2 AND edited_minute<?3 AND (last_claimed_day IS NULL OR last_claimed_day<?1)
                RETURNING instance_id, delay_seconds").map_err(database_error)?;
            let due = stmt.query_map(params![day, hhmm, minute], |r| Ok((r.get(0)?, r.get(1)?))).map_err(database_error)?;
            due.collect::<Result<Vec<_>, _>>().map_err(database_error)
        }).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::sqlite::tests::instance;

    #[tokio::test]
    async fn shanghai_midnight_claim_survives_restart_and_edits() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("db.sqlite");
        let db = SqliteStore::open(&path).await.unwrap();
        db.insert_instance(instance(temp.path(), "one"))
            .await
            .unwrap();
        let settings = RestartSettings::validated(true, "00:00".into(), 30).unwrap();
        let due = 100 * 1440 + 16 * 60; // 16:00 UTC is midnight the following local day.
        assert_eq!(
            db.restart_settings("one").await.unwrap(),
            RestartSettings::default()
        );
        assert!(db.claim_restarts(due - 1440).await.unwrap().is_empty());
        assert!(matches!(
            db.restart_settings("none").await,
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            db.set_restart_settings("none", settings.clone(), due - 1)
                .await,
            Err(StoreError::NotFound(_))
        ));
        db.set_restart_settings("one", settings.clone(), due - 1)
            .await
            .unwrap();
        assert!(db.claim_restarts(due - 1).await.unwrap().is_empty());
        // Even independent connections racing on the same minute admit it only once.
        let other = SqliteStore::open(&path).await.unwrap();
        let (first, second) = tokio::join!(db.claim_restarts(due), other.claim_restarts(due));
        let mut claimed = first.unwrap();
        claimed.extend(second.unwrap());
        assert_eq!(claimed, vec![("one".into(), 30)]);
        drop(other);
        drop(db);
        let db = SqliteStore::open(&path).await.unwrap();
        assert_eq!(db.restart_settings("one").await.unwrap(), settings);
        assert!(db.claim_restarts(due).await.unwrap().is_empty());
        db.set_restart_settings("one", RestartSettings::default(), due)
            .await
            .unwrap();
        let changed = RestartSettings::validated(true, "00:01".into(), 10).unwrap();
        db.set_restart_settings("one", changed.clone(), due)
            .await
            .unwrap();
        assert!(db.claim_restarts(due + 1).await.unwrap().is_empty());
        // No missed-minute replay; following days can still fire.
        assert!(db.claim_restarts(due + 1440 + 2).await.unwrap().is_empty());
        assert_eq!(
            db.claim_restarts(due + 2 * 1440 + 1).await.unwrap(),
            vec![("one".into(), 10)]
        );
        assert!(db.claim_restarts(due + 1440 + 1).await.unwrap().is_empty()); // clock rollback
        db.delete_instance("one").await.unwrap();
        db.insert_instance(instance(temp.path(), "one"))
            .await
            .unwrap();
        assert_eq!(
            db.restart_settings("one").await.unwrap(),
            RestartSettings::default()
        );
    }

    #[tokio::test]
    async fn editing_during_the_scheduled_minute_does_not_fire_immediately() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteStore::open(":memory:").await.unwrap();
        db.insert_instance(instance(temp.path(), "one"))
            .await
            .unwrap();
        let settings = RestartSettings::validated(true, "08:00".into(), 0).unwrap();
        db.set_restart_settings("one", settings, 0).await.unwrap();
        assert!(db.claim_restarts(0).await.unwrap().is_empty());
        assert_eq!(
            db.claim_restarts(1440).await.unwrap(),
            vec![("one".into(), 0)]
        );
    }
}
