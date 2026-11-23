use super::*;
use crate::application::BackupSettings;

pub(super) fn migrate(tx: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
    tx.execute_batch(
        "CREATE TABLE backup_settings (
        instance_id TEXT PRIMARY KEY NOT NULL REFERENCES instances(id) ON DELETE CASCADE,
        enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),
        interval_minutes INTEGER NOT NULL CHECK(interval_minutes IN (30,60,120,180,300,480)),
        max_storage_gb INTEGER NOT NULL CHECK(max_storage_gb BETWEEN 1 AND 1048576),
        max_count INTEGER NOT NULL CHECK(max_count BETWEEN 1 AND 1000000),
        next_due INTEGER,
        last_claim INTEGER,
        CHECK((enabled=1) = (next_due IS NOT NULL))
    ); CREATE INDEX backup_deadlines ON backup_settings(next_due) WHERE enabled=1;",
    )
    .map_err(database_error)
}

impl SqliteStore {
    pub(super) async fn read_backup_settings(
        &self,
        id: String,
    ) -> Result<BackupSettings, StoreError> {
        self.execute(move |db| {
            db.query_row(
                "SELECT b.enabled,b.interval_minutes,b.max_storage_gb,b.max_count FROM instances i
                LEFT JOIN backup_settings b ON b.instance_id=i.id WHERE i.id=?1",
                [&id],
                |row| {
                    Ok(match row.get::<_, Option<bool>>(0)? {
                        Some(enabled) => BackupSettings {
                            enabled,
                            interval_minutes: row.get(1)?,
                            max_storage_gb: row.get(2)?,
                            max_count: row.get(3)?,
                        },
                        None => BackupSettings::default(),
                    })
                },
            )
            .optional()
            .map_err(database_error)?
            .ok_or(StoreError::NotFound(id))
        })
        .await
    }

    pub(super) async fn write_backup_settings(
        &self,
        id: String,
        s: BackupSettings,
        now: i64,
    ) -> Result<(), StoreError> {
        self.execute(move |db| {
            // Changing just the retention policy must not postpone the pending attempt.
            let count = db.execute("INSERT INTO backup_settings(instance_id,enabled,interval_minutes,max_storage_gb,max_count,next_due)
                SELECT id,?2,?3,?4,?5,CASE WHEN ?2 THEN ?6 + ?3 * 60 END FROM instances WHERE id=?1
                ON CONFLICT(instance_id) DO UPDATE SET enabled=excluded.enabled,interval_minutes=excluded.interval_minutes,
                max_storage_gb=excluded.max_storage_gb,max_count=excluded.max_count,
                last_claim=CASE WHEN enabled=excluded.enabled AND interval_minutes=excluded.interval_minutes THEN last_claim END,
                next_due=CASE WHEN enabled=excluded.enabled AND interval_minutes=excluded.interval_minutes THEN next_due ELSE excluded.next_due END",
                params![id,s.enabled,s.interval_minutes,s.max_storage_gb,s.max_count,now]).map_err(database_error)?;
            if count == 0 { Err(StoreError::NotFound(id)) } else { Ok(()) }
        }).await
    }

    pub(super) async fn defer_claimed_backup(
        &self,
        id: String,
        claim: i64,
    ) -> Result<(), StoreError> {
        self.execute(move |db| {
            db.execute(
                "UPDATE backup_settings SET next_due=?2+60,last_claim=NULL
                WHERE instance_id=?1 AND enabled=1 AND last_claim=?2",
                params![id, claim],
            )
            .map_err(database_error)?;
            Ok(())
        })
        .await
    }

    pub(super) async fn claim_due_backups(&self, now: i64) -> Result<Vec<String>, StoreError> {
        self.execute(move |db| {
            // Coalesce downtime into a single attempt and never accumulate retries for busy instances.
            let mut stmt = db
                .prepare(
                    "UPDATE backup_settings SET next_due=?1+interval_minutes*60,last_claim=?1
                WHERE instance_id=(SELECT instance_id FROM backup_settings WHERE enabled=1 AND next_due<=?1
                    ORDER BY next_due, instance_id LIMIT 1) RETURNING instance_id",
                )
                .map_err(database_error)?;
            let rows = stmt
                .query_map([now], |r| r.get(0))
                .map_err(database_error)?;
            rows.collect::<Result<_, _>>().map_err(database_error)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::sqlite::tests::instance;

    #[tokio::test]
    async fn oldest_due_first_and_conflicts_do_not_override_schedule_edits() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteStore::open(":memory:").await.unwrap();
        let s = BackupSettings {
            enabled: true,
            interval_minutes: 30,
            ..Default::default()
        };
        for id in ["a", "b", "c"] {
            db.insert_instance(instance(temp.path(), id)).await.unwrap();
            db.set_backup_settings(id, s, 0).await.unwrap();
        }
        assert_eq!(db.claim_backups(1800).await.unwrap(), ["a"]);
        db.retry_backup_claim("a", 1800).await.unwrap();
        assert_eq!(db.claim_backups(1815).await.unwrap(), ["b"]);
        db.set_backup_settings(
            "b",
            BackupSettings {
                interval_minutes: 60,
                ..s
            },
            1815,
        )
        .await
        .unwrap();
        db.retry_backup_claim("b", 1815).await.unwrap(); // stale: user already edited
        assert_eq!(db.claim_backups(1830).await.unwrap(), ["c"]);
        assert!(db.claim_backups(1859).await.unwrap().is_empty());
        assert_eq!(db.claim_backups(1860).await.unwrap(), ["a"]);
        assert!(db.claim_backups(1875).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn upgrades_v5_without_changing_restart_policy() {
        use crate::application::RestartSettings;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("db.sqlite");
        let db = SqliteStore::open(&path).await.unwrap();
        db.insert_instance(instance(temp.path(), "one"))
            .await
            .unwrap();
        let restart = RestartSettings::validated(true, "17:30".into(), 30).unwrap();
        db.set_restart_settings("one", restart.clone(), 123)
            .await
            .unwrap();
        db.execute(|conn| {
            conn.execute_batch("DROP TABLE login_sessions; DROP TABLE users; DROP TABLE backup_settings; PRAGMA user_version=5;")
                .map_err(database_error)
        })
        .await
        .unwrap();
        drop(db);
        let db = SqliteStore::open(&path).await.unwrap();
        assert_eq!(
            db.backup_settings("one").await.unwrap(),
            BackupSettings::default()
        );
        assert_eq!(db.restart_settings("one").await.unwrap(), restart);
        assert!(db.claim_backups(100_000).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn deadline_survives_restart_and_retention_edits_and_claims_once() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("db.sqlite");
        let db = SqliteStore::open(&path).await.unwrap();
        db.insert_instance(instance(temp.path(), "one"))
            .await
            .unwrap();
        db.insert_instance(instance(temp.path(), "two"))
            .await
            .unwrap();
        let default = BackupSettings::default();
        assert_eq!(db.backup_settings("one").await.unwrap(), default);
        assert!(matches!(
            db.backup_settings("unknown").await,
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            db.set_backup_settings("unknown", default, 10).await,
            Err(StoreError::NotFound(_))
        ));
        let mut s = BackupSettings {
            enabled: true,
            interval_minutes: 30,
            ..default
        };
        db.set_backup_settings("one", s, 100).await.unwrap();
        assert!(db.claim_backups(1899).await.unwrap().is_empty());
        s.max_count = 1;
        db.set_backup_settings("one", s, 1899).await.unwrap();
        drop(db);
        let db = SqliteStore::open(&path).await.unwrap();
        assert_eq!(db.backup_settings("one").await.unwrap(), s);
        assert_eq!(db.backup_settings("two").await.unwrap(), default);
        let other = SqliteStore::open(&path).await.unwrap();
        let (x, y) = tokio::join!(db.claim_backups(1900), other.claim_backups(1900));
        let mut ids = x.unwrap();
        ids.extend(y.unwrap());
        assert_eq!(ids, ["one"]);
        // Coalesce downtime; a busy instance does not accumulate attempts.
        assert_eq!(db.claim_backups(10000).await.unwrap(), ["one"]);
        assert!(db.claim_backups(11799).await.unwrap().is_empty());
        assert_eq!(db.claim_backups(11800).await.unwrap(), ["one"]);
        s.interval_minutes = 60;
        db.set_backup_settings("one", s, 12000).await.unwrap();
        assert!(db.claim_backups(15599).await.unwrap().is_empty());
        s.enabled = false;
        db.set_backup_settings("one", s, 15599).await.unwrap();
        assert!(db.claim_backups(20000).await.unwrap().is_empty());
        s.enabled = true;
        db.set_backup_settings("one", s, 20000).await.unwrap();
        assert!(db.claim_backups(23599).await.unwrap().is_empty());
        assert_eq!(db.claim_backups(23600).await.unwrap(), ["one"]);
        db.delete_instance("one").await.unwrap();
        db.insert_instance(instance(temp.path(), "one"))
            .await
            .unwrap();
        assert_eq!(db.backup_settings("one").await.unwrap(), default);
        assert!(db.claim_backups(50000).await.unwrap().is_empty());
    }
}
