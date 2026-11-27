//! Persistent time-series runtime metrics samples stored in the application SQLite database.

use super::{database_error, SqliteStore};
use crate::application::StoreError;
use crate::metrics_history::MetricsSample;
use rusqlite::{params, Transaction, TransactionBehavior};

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS instance_metrics_samples (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            instance_id TEXT NOT NULL,
            sampled_at_ms INTEGER NOT NULL,
            state TEXT NOT NULL,
            bridge_connected INTEGER NOT NULL CHECK (bridge_connected IN (0, 1)),
            tps REAL,
            mspt REAL,
            online_players INTEGER,
            heap_used_bytes INTEGER,
            heap_max_bytes INTEGER,
            rss_bytes INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_instance_metrics_samples_instance_time
            ON instance_metrics_samples(instance_id, sampled_at_ms);",
    )
    .map_err(database_error)
}

fn read_sample(row: &rusqlite::Row<'_>) -> rusqlite::Result<MetricsSample> {
    let bridge_connected: i64 = row.get(3)?;
    Ok(MetricsSample {
        instance_id: row.get(0)?,
        sampled_at_ms: row.get(1)?,
        state: row.get(2)?,
        bridge_connected: bridge_connected != 0,
        tps: row.get(4)?,
        mspt: row.get(5)?,
        online_players: row.get(6)?,
        heap_used_bytes: row.get(7)?,
        heap_max_bytes: row.get(8)?,
        rss_bytes: row.get(9)?,
    })
}

impl SqliteStore {
    pub async fn insert_metrics_samples(
        &self,
        samples: Vec<MetricsSample>,
    ) -> Result<(), StoreError> {
        if samples.is_empty() {
            return Ok(());
        }
        self.execute(move |connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(database_error)?;
            {
                let mut stmt = tx
                    .prepare(
                        "INSERT INTO instance_metrics_samples (
                            instance_id, sampled_at_ms, state, bridge_connected,
                            tps, mspt, online_players, heap_used_bytes, heap_max_bytes, rss_bytes
                        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    )
                    .map_err(database_error)?;
                for sample in samples {
                    stmt.execute(params![
                        sample.instance_id,
                        sample.sampled_at_ms,
                        sample.state,
                        if sample.bridge_connected { 1i64 } else { 0i64 },
                        sample.tps,
                        sample.mspt,
                        sample.online_players,
                        sample.heap_used_bytes,
                        sample.heap_max_bytes,
                        sample.rss_bytes,
                    ])
                    .map_err(database_error)?;
                }
            }
            tx.commit().map_err(database_error)
        })
        .await
    }

    pub async fn query_metrics_samples(
        &self,
        instance_id: &str,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<Vec<MetricsSample>, StoreError> {
        let instance_id = instance_id.to_owned();
        self.execute(move |connection| {
            let mut stmt = connection
                .prepare(
                    "SELECT instance_id, sampled_at_ms, state, bridge_connected,
                            tps, mspt, online_players, heap_used_bytes, heap_max_bytes, rss_bytes
                     FROM instance_metrics_samples
                     WHERE instance_id = ?1 AND sampled_at_ms >= ?2 AND sampled_at_ms <= ?3
                     ORDER BY sampled_at_ms ASC, id ASC",
                )
                .map_err(database_error)?;
            let rows = stmt
                .query_map(params![instance_id, from_ms, to_ms], read_sample)
                .map_err(database_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(database_error)
        })
        .await
    }

    /// Delete samples older than `cutoff_ms` and enforce a per-instance row ceiling
    /// so the SQLite database stays bounded even under clock skew or rapid sampling.
    pub async fn prune_metrics_samples(
        &self,
        cutoff_ms: i64,
        max_rows_per_instance: usize,
    ) -> Result<usize, StoreError> {
        let max_rows = i64::try_from(max_rows_per_instance).unwrap_or(i64::MAX);
        self.execute(move |connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(database_error)?;
            let mut deleted = tx
                .execute(
                    "DELETE FROM instance_metrics_samples WHERE sampled_at_ms < ?1",
                    params![cutoff_ms],
                )
                .map_err(database_error)?;
            if max_rows > 0 {
                deleted += tx
                    .execute(
                        "DELETE FROM instance_metrics_samples
                         WHERE id IN (
                             SELECT id FROM (
                                 SELECT id,
                                        ROW_NUMBER() OVER (
                                            PARTITION BY instance_id
                                            ORDER BY sampled_at_ms DESC, id DESC
                                        ) AS rn
                                 FROM instance_metrics_samples
                             )
                             WHERE rn > ?1
                         )",
                        params![max_rows],
                    )
                    .map_err(database_error)?;
            }
            tx.commit().map_err(database_error)?;
            Ok(deleted)
        })
        .await
    }
}
