//! SQLite repository. A shared connection is accessed exclusively on Tokio's
//! blocking pool, including opening, filesystem work, migrations and reads.
use super::model::{InstanceEvent, RunRecord, StoredInstance};
use super::store::{ApplicationStore, StoreError, MAX_EVENT_LIMIT};
use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

mod operations;
mod workspace;
mod restart_scheduler;
mod backup_scheduler;
pub mod installer_experience;
mod metrics_history;
#[cfg(test)]
mod operations_tests;
mod users;
const SCHEMA_VERSION: i64 = 10;

#[derive(Clone)]
pub struct SqliteStore {
    connection: Arc<Mutex<Connection>>,
    revision: Arc<std::sync::atomic::AtomicU64>,
}

impl SqliteStore {
    /// Open a configurable database file, creating its parent directories.
    /// `:memory:` is also supported (the connection stays alive across calls).
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref().to_path_buf();
        tokio::task::spawn_blocking(move || {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent).map_err(unavailable)?;
            }
            let mut connection = Connection::open(path).map_err(database_error)?;
            connection
                .busy_timeout(Duration::from_secs(5))
                .map_err(database_error)?;
            connection
                .pragma_update(None, "foreign_keys", "ON")
                .map_err(database_error)?;
            // Reject future schemas before changing persistent database settings.
            let version: i64 = connection
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .map_err(database_error)?;
            if version > SCHEMA_VERSION {
                return Err(StoreError::Unavailable(format!(
                    "unsupported SQLite schema version {version} (maximum {SCHEMA_VERSION})"
                )));
            }
            connection
                .pragma_update(None, "journal_mode", "WAL")
                .map_err(database_error)?;
            migrate(&mut connection)?;
            // Ephemeral, transactional invalidations. Reconnect always fetches
            // an initial baseline, so no schema migration or persistent cursor.
            connection.execute_batch("CREATE TEMP TABLE mod_mutation_revision(instance TEXT NOT NULL, actor TEXT NOT NULL, revision INTEGER NOT NULL, PRIMARY KEY(instance,actor));
                CREATE TEMP TRIGGER clear_mod_revisions AFTER DELETE ON main.instances BEGIN DELETE FROM mod_mutation_revision WHERE instance=OLD.id; END;").map_err(database_error)?;
            Ok(Self {
                connection: Arc::new(Mutex::new(connection)),
                revision: Default::default(),
            })
        })
        .await
        .map_err(unavailable)?
    }

    async fn write_state(
        &self,
        instance: StoredInstance,
        run: RunRecord,
        upsert: bool,
    ) -> Result<(), StoreError> {
        self.execute(move |connection| {
            if instance.metadata.id != run.instance_id {
                return Err(StoreError::Conflict("instance ID does not match run instance_id".into()));
            }
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(database_error)?;
            validate_registered_directory(&tx, &instance)?;
            let json = serde_json::to_string(&instance.metadata).map_err(unavailable)?;
            let changed = tx.execute("UPDATE instances SET metadata = ?2, last_error = ?3, recovery_required = ?4 WHERE id = ?1",
                params![instance.metadata.id, json, instance.last_error, instance.recovery_required]).map_err(database_error)?;
            if changed != 1 { return Err(StoreError::NotFound(instance.metadata.id)); }
            if upsert {
                let owner: Option<String> = tx.query_row("SELECT instance_id FROM runs WHERE id = ?1", [&run.id], |r| r.get(0)).optional().map_err(database_error)?;
                if owner.as_ref().is_some_and(|owner| owner != &run.instance_id) {
                    return Err(StoreError::Conflict("run instance_id is immutable".into()));
                }
            }
            let sql = if upsert {
                "INSERT INTO runs (id, instance_id, actor_sub, started_at, ended_at, pid, process_identity, outcome, error, exit_code) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET actor_sub = excluded.actor_sub, started_at = excluded.started_at, ended_at = excluded.ended_at, pid = excluded.pid, process_identity = excluded.process_identity, outcome = excluded.outcome, error = excluded.error, exit_code = excluded.exit_code"
            } else {
                "INSERT INTO runs (id, instance_id, actor_sub, started_at, ended_at, pid, process_identity, outcome, error, exit_code) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"
            };
            tx.execute(sql, params![run.id, run.instance_id, run.actor_sub, run.started_at, run.ended_at, run.pid, run.process_identity, run.outcome, run.error, run.exit_code]).map_err(database_error)?;
            operations::save_run(&tx, &run)?;
            tx.commit().map_err(database_error)
        }).await
    }

    async fn execute<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let connection = self.connection.clone();
        let revision = self.revision.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = connection.lock().map_err(unavailable)?;
            let before = guard.total_changes();
            let result = operation(&mut guard);
            if before != guard.total_changes() {
                revision.fetch_add(1, std::sync::atomic::Ordering::Release);
            }
            result
        })
        .await
        .map_err(unavailable)?
    }
}

fn unavailable(error: impl std::fmt::Display) -> StoreError {
    StoreError::Unavailable(error.to_string())
}

fn database_error(error: rusqlite::Error) -> StoreError {
    match &error {
        rusqlite::Error::SqliteFailure(code, _)
            if code.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            StoreError::Conflict(error.to_string())
        }
        _ => unavailable(error),
    }
}

fn migrate(connection: &mut Connection) -> Result<(), StoreError> {
    // Read the version under the write lock so concurrent openers cannot both
    // attempt to apply the same migration. Migrations are forward-only and
    // idempotent: each step is guarded by the version it upgrades from and the
    // recorded version is advanced to `SCHEMA_VERSION` in the same transaction.
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(database_error)?;
    let version: i64 = tx
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(database_error)?;
    if version > SCHEMA_VERSION {
        return Err(StoreError::Unavailable(format!(
            "unsupported SQLite schema version {version} (maximum {SCHEMA_VERSION})"
        )));
    }
    if version < 1 {
        tx.execute_batch(
            "CREATE TABLE instances (
                id TEXT PRIMARY KEY NOT NULL,
                canonical_dir TEXT NOT NULL UNIQUE,
                metadata TEXT NOT NULL,
                last_error TEXT,
                recovery_required INTEGER NOT NULL CHECK (recovery_required IN (0, 1))
             );
             CREATE TABLE runs (
                id TEXT PRIMARY KEY NOT NULL,
                instance_id TEXT NOT NULL REFERENCES instances(id) ON DELETE RESTRICT,
                actor_sub TEXT NOT NULL,
                started_at TEXT NOT NULL,
                ended_at TEXT,
                pid INTEGER CHECK (pid IS NULL OR (pid >= 0 AND pid <= 4294967295)),
                process_identity TEXT,
                outcome TEXT NOT NULL,
                error TEXT,
                exit_code INTEGER
             );
             CREATE INDEX runs_instance_started ON runs(instance_id, started_at DESC, id DESC);",
        )
        .map_err(database_error)?;
    }
    if version < 2 {
        tx.execute_batch(
            "CREATE TABLE instance_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                instance_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                created_at TEXT NOT NULL,
                log_id TEXT,
                message TEXT NOT NULL,
                details TEXT NOT NULL
             );
             CREATE INDEX instance_events_instance_id ON instance_events(instance_id, id DESC);",
        )
        .map_err(database_error)?;
    }
    if version < 4 { operations::migrate_owners(&tx)?; }
    if version < 3 { operations::migrate(&tx)?; }
    if version < 5 { restart_scheduler::migrate(&tx)?; }
    if version < 6 { backup_scheduler::migrate(&tx)?; }
    if version < 7 { users::migrate(&tx)?; }
    if version < 8 {
        // Keep live workspace reads independent of the size of retained history.
        tx.execute_batch("CREATE INDEX IF NOT EXISTS workspace_attention ON operations(instance_id, sequence DESC)
            WHERE status!='finished' OR cleanup!='retained'").map_err(database_error)?;
    }
    if version < 9 {
        installer_experience::migrate(&tx)?;
    }
    if version < 10 {
        metrics_history::migrate(&tx)?;
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)
        .map_err(database_error)?;
    tx.commit().map_err(database_error)
}

/// Canonicalization resolves symlinks and `..`; an instance directory must
/// already exist. Avoid lossy path conversion, which could alias distinct paths.
fn normalize_instance(
    mut instance: StoredInstance,
) -> Result<(StoredInstance, String), StoreError> {
    let path = std::fs::canonicalize(&instance.metadata.instance_dir).map_err(unavailable)?;
    if !path.is_dir() {
        return Err(StoreError::Unavailable(format!(
            "instance path is not a directory: {}",
            path.display()
        )));
    }
    let key = path
        .to_str()
        .ok_or_else(|| StoreError::Unavailable("instance directory is not UTF-8".into()))?
        .to_owned();
    instance.metadata.instance_dir = path;
    Ok((instance, key))
}

/// Registration fixes the canonical directory for the lifetime of an instance.
/// Updates deliberately compare strings, not Path equality (which can normalize
/// separators), and never touch the filesystem: unavailable mounts or deleted
/// directories must not prevent persisting crash/shutdown/recovery information.
fn validate_registered_directory(
    tx: &rusqlite::Transaction<'_>,
    instance: &StoredInstance,
) -> Result<(), StoreError> {
    let canonical_dir: Option<String> = tx
        .query_row(
            "SELECT canonical_dir FROM instances WHERE id = ?1",
            [&instance.metadata.id],
            |row| row.get(0),
        )
        .optional()
        .map_err(database_error)?;
    let canonical_dir =
        canonical_dir.ok_or_else(|| StoreError::NotFound(instance.metadata.id.clone()))?;
    if instance.metadata.instance_dir.to_str() != Some(canonical_dir.as_str()) {
        return Err(StoreError::Conflict(
            "registered instance directory is immutable".into(),
        ));
    }
    Ok(())
}

fn read_instance(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredInstance> {
    let json: String = row.get(0)?;
    let metadata = serde_json::from_str(&json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(StoredInstance {
        metadata,
        last_error: row.get(1)?,
        recovery_required: row.get(2)?,
    })
}

fn read_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunRecord> {
    Ok(RunRecord {
        id: row.get(0)?,
        instance_id: row.get(1)?,
        actor_sub: row.get(2)?,
        started_at: row.get(3)?,
        ended_at: row.get(4)?,
        pid: row.get(5)?,
        process_identity: row.get(6)?,
        outcome: row.get(7)?,
        error: row.get(8)?,
        exit_code: row.get(9)?,
    })
}

fn read_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<InstanceEvent> {
    let details: String = row.get(6)?;
    let details = serde_json::from_str(&details).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            6,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })?;
    Ok(InstanceEvent {
        id: row.get(0)?,
        instance_id: row.get(1)?,
        kind: row.get(2)?,
        created_at: row.get(3)?,
        log_id: row.get(4)?,
        message: row.get(5)?,
        details,
    })
}

#[async_trait]
impl ApplicationStore for SqliteStore {
    fn workspace_revision(&self) -> u64 { self.revision.load(std::sync::atomic::Ordering::Acquire) }
    async fn workspace_rows(&self, actor: String, requested: Option<String>) -> Result<super::store::WorkspaceRows, StoreError> {
        self.execute(move |db| workspace::snapshot(db, actor, requested)).await
    }
    async fn backup_settings(&self, id: &str) -> Result<super::BackupSettings, StoreError> {
        self.read_backup_settings(id.to_owned()).await
    }
    async fn set_backup_settings(&self, id: &str, settings: super::BackupSettings, now: i64) -> Result<(), StoreError> {
        self.write_backup_settings(id.to_owned(), settings, now).await
    }
    async fn claim_backups(&self, now: i64) -> Result<Vec<String>, StoreError> {
        self.claim_due_backups(now).await
    }
    async fn retry_backup_claim(&self, id: &str, claim: i64) -> Result<(), StoreError> {
        self.defer_claimed_backup(id.to_owned(), claim).await
    }
    async fn restart_settings(&self, id: &str) -> Result<super::RestartSettings, StoreError> {
        self.read_restart_settings(id.to_owned()).await
    }
    async fn set_restart_settings(&self, id: &str, settings: super::RestartSettings, minute: i64) -> Result<(), StoreError> {
        self.write_restart_settings(id.to_owned(), settings, minute).await
    }
    async fn claim_restarts(&self, minute: i64) -> Result<Vec<(String, u64)>, StoreError> {
        self.claim_due_restarts(minute).await
    }
    async fn save_operation(&self, operation: super::Operation) -> Result<(), StoreError> { self.operation_save(operation).await }
    async fn operation_detail(&self, instance: &str, id: &str) -> Result<super::OperationDetail, StoreError> { self.operation_get(instance.into(),id.into()).await }
    async fn list_operations(&self, query: super::OperationQuery) -> Result<super::OperationPage, StoreError> { self.operation_list(query).await }
    async fn activity_summary(&self) -> Result<super::ActivitySummary, StoreError> { self.operation_activity(super::operation::ActivityQuery { exclude_run:false, ..Default::default() }).await }
    async fn scoped_activity_summary(&self, query: super::operation::ActivityQuery) -> Result<super::ActivitySummary, StoreError> { self.operation_activity(query).await }
    async fn prepare_operation_delete(&self, instance: &str, id: &str) -> Result<super::Operation, StoreError> { self.operation_prepare_delete(instance.into(),id.into()).await }
    async fn complete_operation_delete(&self, instance: &str, id: &str, success: bool) -> Result<usize, StoreError> { self.operation_complete_delete(instance.into(),id.into(),success).await }
    async fn clear_legacy_events(&self, instance: &str, through: i64, live_log: Option<String>) -> Result<usize, StoreError> {
        let instance = instance.to_owned();
        self.execute(move |db| {
            // Old timelines did not always populate operation_events. Protect exact
            // source/log IDs of surviving (including private or nonterminal) rows.
            // An event is not ownership evidence: never unlink files via this query.
            db.execute("DELETE FROM instance_events WHERE instance_id=?1 AND id<=?2
                AND id NOT IN (SELECT e.event_id FROM operation_events e JOIN operations o ON o.id=e.operation_id WHERE o.instance_id=?1)
                AND (log_id IS NULL OR ((?3 IS NULL OR log_id!=?3)
                  AND log_id NOT IN (SELECT log_id FROM operation_logs WHERE instance_id=?1)
                  AND log_id NOT IN (SELECT json_extract(document,'$.source_id') FROM operations WHERE instance_id=?1)))
                AND COALESCE(json_extract(details,'$.unified_operation_id'),'') NOT IN (SELECT id FROM operations WHERE instance_id=?1)
                AND COALESCE(json_extract(details,'$.run_id'),'') NOT IN (SELECT json_extract(document,'$.source_id') FROM operations WHERE instance_id=?1)
                AND COALESCE(json_extract(details,'$.operation_id'),'') NOT IN (SELECT json_extract(document,'$.source_id') FROM operations WHERE instance_id=?1)",
                params![instance,through,live_log]).map_err(database_error)
        }).await
    }
    async fn recover_operations(&self) -> Result<(), StoreError> { self.operation_recover().await }
    async fn list_instances(&self) -> Result<Vec<StoredInstance>, StoreError> {
        self.execute(|connection| {
            let mut stmt = connection
                .prepare(
                    "SELECT metadata, last_error, recovery_required FROM instances ORDER BY id",
                )
                .map_err(database_error)?;
            let rows = stmt.query_map([], read_instance).map_err(database_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(database_error)
        })
        .await
    }

    async fn mod_status_instance(&self, id: &str, actor: &str) -> Result<(StoredInstance,u64),StoreError> {
        let (id, actor)=(id.to_owned(),actor.to_owned());
        self.execute(move |db| {
            db.query_row("SELECT metadata,last_error,recovery_required,
                (SELECT COALESCE(SUM(revision),0) FROM temp.mod_mutation_revision WHERE instance=?1 AND actor IN ('',?2))
                FROM instances WHERE id=?1", params![id,actor], |row| Ok((read_instance(row)?,row.get(3)?)))
                .optional().map_err(database_error)?.ok_or(StoreError::NotFound(id))
        }).await
    }
    async fn get_instance(&self, id: &str) -> Result<StoredInstance, StoreError> {
        let id = id.to_owned();
        self.execute(move |connection| {
            connection
                .query_row(
                    "SELECT metadata, last_error, recovery_required FROM instances WHERE id = ?1",
                    [&id],
                    read_instance,
                )
                .optional()
                .map_err(database_error)?
                .ok_or(StoreError::NotFound(id))
        })
        .await
    }

    async fn insert_instance(&self, instance: StoredInstance) -> Result<(), StoreError> {
        self.execute(move |connection| {
            let (instance, canonical_dir) = normalize_instance(instance)?;
            let json = serde_json::to_string(&instance.metadata).map_err(unavailable)?;
            let tx = connection.transaction().map_err(database_error)?;
            tx.execute("INSERT INTO instances (id, canonical_dir, metadata, last_error, recovery_required) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![instance.metadata.id, canonical_dir, json, instance.last_error, instance.recovery_required]).map_err(database_error)?;
            tx.commit().map_err(database_error)
        }).await
    }

    async fn save_instance(&self, instance: StoredInstance) -> Result<(), StoreError> {
        self.execute(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(database_error)?;
            validate_registered_directory(&tx, &instance)?;
            let json = serde_json::to_string(&instance.metadata).map_err(unavailable)?;
            let changed = tx.execute("UPDATE instances SET metadata = ?2, last_error = ?3, recovery_required = ?4 WHERE id = ?1",
                params![instance.metadata.id, json, instance.last_error, instance.recovery_required]).map_err(database_error)?;
            if changed != 1 { return Err(StoreError::NotFound(instance.metadata.id)); }
            tx.commit().map_err(database_error)
        }).await
    }

    async fn begin_run(
        &self,
        instance: &StoredInstance,
        run: &RunRecord,
    ) -> Result<(), StoreError> {
        self.write_state(instance.clone(), run.clone(), false).await
    }

    async fn save_state(
        &self,
        instance: &StoredInstance,
        run: &RunRecord,
    ) -> Result<(), StoreError> {
        self.write_state(instance.clone(), run.clone(), true).await
    }

    async fn save_run(&self, run: RunRecord) -> Result<(), StoreError> {
        self.execute(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(database_error)?;
            // A run's identity and ownership are immutable. Updating by both keys
            // prevents accidentally moving audit history to another instance.
            let owner: Option<String> = tx.query_row("SELECT instance_id FROM runs WHERE id = ?1", [&run.id], |r| r.get(0)).optional().map_err(database_error)?;
            match owner {
                None => return Err(StoreError::NotFound(run.id)),
                Some(owner) if owner != run.instance_id => return Err(StoreError::Conflict("run instance_id is immutable".into())),
                _ => {}
            }
            let changed = tx.execute("UPDATE runs SET actor_sub = ?3, started_at = ?4, ended_at = ?5, pid = ?6, process_identity = ?7, outcome = ?8, error = ?9, exit_code = ?10 WHERE id = ?1 AND instance_id = ?2",
                params![run.id, run.instance_id, run.actor_sub, run.started_at, run.ended_at, run.pid, run.process_identity, run.outcome, run.error, run.exit_code]).map_err(database_error)?;
            if changed != 1 { return Err(StoreError::NotFound(run.id)); }
            operations::save_run(&tx, &run)?;
            tx.commit().map_err(database_error)
        }).await
    }

    async fn list_runs(
        &self,
        instance_id: &str,
        limit: usize,
    ) -> Result<Vec<RunRecord>, StoreError> {
        let instance_id = instance_id.to_owned();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.execute(move |connection| {
            let mut stmt = connection.prepare("SELECT id, instance_id, actor_sub, started_at, ended_at, pid, process_identity, outcome, error, exit_code FROM runs WHERE instance_id = ?1 ORDER BY started_at DESC, id DESC LIMIT ?2").map_err(database_error)?;
            let rows = stmt.query_map(params![instance_id, limit], read_run).map_err(database_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(database_error)
        }).await
    }

    async fn delete_instance(&self, id: &str) -> Result<bool, StoreError> {
        let id = id.to_owned();
        self.execute(move |connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(database_error)?;
            // Runs reference instances with ON DELETE RESTRICT and events have no
            // cascade, so both must be removed before the instance itself. All
            // three statements share one transaction: a failure rolls back every
            // orphan-avoiding delete rather than leaving a partial tree.
            tx.execute("DELETE FROM operations WHERE instance_id=?1", [&id]).map_err(database_error)?;
            tx.execute("DELETE FROM operation_tombstones WHERE instance_id=?1", [&id]).map_err(database_error)?;
            tx.execute("DELETE FROM instance_metrics_samples WHERE instance_id = ?1", [&id])
                .map_err(database_error)?;
            tx.execute("DELETE FROM instance_events WHERE instance_id = ?1", [&id])
                .map_err(database_error)?;
            tx.execute("DELETE FROM runs WHERE instance_id = ?1", [&id])
                .map_err(database_error)?;
            let deleted = tx
                .execute("DELETE FROM instances WHERE id = ?1", [&id])
                .map_err(database_error)?;
            tx.commit().map_err(database_error)?;
            Ok(deleted == 1)
        })
        .await
    }

    async fn append_event(&self, event: InstanceEvent) -> Result<InstanceEvent, StoreError> {
        self.execute(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(database_error)?;
            let details = serde_json::to_string(&event.details).map_err(unavailable)?;
            tx.execute("INSERT INTO instance_events (instance_id, kind, created_at, log_id, message, details) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![event.instance_id, event.kind, event.created_at, event.log_id, event.message, details]).map_err(database_error)?;
            let event = InstanceEvent { id:tx.last_insert_rowid(), ..event };
            operations::link_event(&tx, &event)?;
            tx.commit().map_err(database_error)?;
            Ok(event)
        })
        .await
    }

    async fn list_events(
        &self,
        instance_id: &str,
        limit: u32,
    ) -> Result<Vec<InstanceEvent>, StoreError> {
        let instance_id = instance_id.to_owned();
        let limit = i64::from(limit.clamp(1, MAX_EVENT_LIMIT));
        self.execute(move |connection| {
            let mut stmt = connection
                .prepare("SELECT id, instance_id, kind, created_at, log_id, message, details FROM instance_events WHERE instance_id = ?1 ORDER BY id DESC LIMIT ?2")
                .map_err(database_error)?;
            let rows = stmt
                .query_map(params![instance_id, limit], read_event)
                .map_err(database_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(database_error)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::types::LaunchSpec;
    use crate::instance::{InstanceMetadata, InstanceState};
    use std::collections::HashMap;

    pub(super) fn instance(root: &Path, id: &str) -> StoredInstance {
        let directory = root.join(id);
        std::fs::create_dir_all(&directory).unwrap();
        StoredInstance {
            metadata: InstanceMetadata {
                id: id.into(),
                name: id.into(),
                mc_version: "1.21".into(),
                loader: None,
                loader_version: None,
                instance_dir: directory.clone(),
                launch_spec: LaunchSpec {
                    working_dir: directory,
                    java_path: "java".into(),
                    jvm_args: vec![],
                    env: HashMap::new(),
                },
                jvm_options: None,
                state: InstanceState::Stopped,
                pid: None,
                modpack_info: None,
                created_at: "2026-01-01T00:00:00Z".into(),
                updated_at: "2026-01-01T00:00:00Z".into(),
            },
            last_error: None,
            recovery_required: false,
        }
    }

    pub(super) fn run(id: &str, instance_id: &str) -> RunRecord {
        RunRecord {
            id: id.into(),
            instance_id: instance_id.into(),
            actor_sub: "user:alice".into(),
            started_at: "2026-01-01T00:00:00Z".into(),
            ended_at: None,
            pid: Some(u32::MAX),
            process_identity: Some("boot:pid:start".into()),
            outcome: "starting".into(),
            error: None,
            exit_code: None,
        }
    }

    pub(super) fn event(
        instance_id: &str,
        kind: &str,
        log_id: Option<&str>,
        details: serde_json::Value,
    ) -> InstanceEvent {
        InstanceEvent {
            id: 0,
            instance_id: instance_id.into(),
            kind: kind.into(),
            created_at: "2026-11-05T18:48:19Z".into(),
            log_id: log_id.map(str::to_owned),
            message: format!("event {kind}"),
            details,
        }
    }

    #[tokio::test]
    async fn events_round_trip_newest_first_with_limit_and_json() {
        let store = SqliteStore::open(":memory:").await.unwrap();
        let first = store
            .append_event(event("a", "start", Some("1000"), serde_json::json!({"pid": 7})))
            .await
            .unwrap();
        assert!(first.id > 0);
        let second = store
            .append_event(event(
                "a",
                "crash",
                None,
                serde_json::json!({"outcome": "crashed", "error": "boom"}),
            ))
            .await
            .unwrap();
        let other = store
            .append_event(event("b", "install", None, serde_json::json!({})))
            .await
            .unwrap();
        assert!(other.id > second.id);

        let events = store.list_events("a", 100).await.unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].id, second.id);
        assert_eq!(events[0].kind, "crash");
        assert_eq!(events[0].log_id, None);
        assert_eq!(
            events[0].details,
            serde_json::json!({"outcome": "crashed", "error": "boom"})
        );
        assert_eq!(events[1].id, first.id);
        assert_eq!(events[1].kind, "start");
        assert_eq!(events[1].log_id.as_deref(), Some("1000"));
        assert_eq!(events[1].details, serde_json::json!({"pid": 7}));

        // The newest survive the limit, and 0 clamps up to 1 rather than none.
        let newest = store.list_events("a", 1).await.unwrap();
        assert_eq!(newest.len(), 1);
        assert_eq!(newest[0].id, second.id);
        let clamped = store.list_events("a", 0).await.unwrap();
        assert_eq!(clamped.len(), 1);
        assert_eq!(clamped[0].id, second.id);
        assert!(store.list_events("a", u32::MAX).await.unwrap().len() == 2);

        // Instances never see each other's events; unknown IDs are empty.
        assert_eq!(store.list_events("b", 100).await.unwrap(), vec![other]);
        assert!(store.list_events("missing", 100).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn version_one_database_is_upgraded_to_events_schema() {
        let temp = tempfile::tempdir().unwrap();
        let database = temp.path().join("state.sqlite");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE instances (id TEXT PRIMARY KEY NOT NULL, canonical_dir TEXT NOT NULL UNIQUE, metadata TEXT NOT NULL, last_error TEXT, recovery_required INTEGER NOT NULL CHECK (recovery_required IN (0, 1)));
                     CREATE TABLE runs (id TEXT PRIMARY KEY NOT NULL, instance_id TEXT NOT NULL REFERENCES instances(id) ON DELETE RESTRICT, actor_sub TEXT NOT NULL, started_at TEXT NOT NULL, ended_at TEXT, pid INTEGER, process_identity TEXT, outcome TEXT NOT NULL, error TEXT, exit_code INTEGER);
                     CREATE INDEX runs_instance_started ON runs(instance_id, started_at DESC, id DESC);
                     PRAGMA user_version = 1;",
                )
                .unwrap();
        }
        let store = SqliteStore::open(&database).await.unwrap();
        store
            .append_event(event("a", "start", None, serde_json::json!({"pid": 1})))
            .await
            .unwrap();
        assert_eq!(store.list_events("a", 10).await.unwrap().len(), 1);
        store
            .execute(|connection| {
                let version: i64 = connection
                    .pragma_query_value(None, "user_version", |r| r.get(0))
                    .unwrap();
                assert_eq!(version, SCHEMA_VERSION);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn reopen_preserves_instances_and_runs() {
        let temp = tempfile::tempdir().unwrap();
        let database = temp.path().join("nested/state.sqlite");
        let store = SqliteStore::open(&database).await.unwrap();
        let mut expected = instance(temp.path(), "a");
        store.insert_instance(expected.clone()).await.unwrap();
        expected.last_error = Some("recovery pending".into());
        expected.recovery_required = true;
        expected.metadata.state = InstanceState::Crashed;
        store.save_instance(expected.clone()).await.unwrap();
        let record = run("r1", "a");
        store.begin_run(&expected, &record).await.unwrap();
        drop(store);
        let store = SqliteStore::open(&database).await.unwrap();
        assert_eq!(store.get_instance("a").await.unwrap(), expected);
        assert_eq!(store.list_instances().await.unwrap(), vec![expected]);
        assert_eq!(store.list_runs("a", 100).await.unwrap(), vec![record]);
        assert!(matches!(
            store.get_instance("missing").await,
            Err(StoreError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn duplicate_ids_and_canonical_directories_do_not_overwrite() {
        let temp = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(":memory:").await.unwrap();
        let first = instance(temp.path(), "a");
        let second = instance(temp.path(), "b");
        store.insert_instance(first.clone()).await.unwrap();
        let mut duplicate_id = second.clone();
        duplicate_id.metadata.id = "a".into();
        assert!(matches!(
            store.insert_instance(duplicate_id).await,
            Err(StoreError::Conflict(_))
        ));
        let mut duplicate_dir = second.clone();
        duplicate_dir.metadata.instance_dir = first.metadata.instance_dir.join(".");
        assert!(matches!(
            store.insert_instance(duplicate_dir).await,
            Err(StoreError::Conflict(_))
        ));
        store.insert_instance(second.clone()).await.unwrap();
        let mut failed_update = second.clone();
        failed_update.metadata.instance_dir = first.metadata.instance_dir.clone();
        failed_update.last_error = Some("must roll back".into());
        assert!(matches!(
            store.save_instance(failed_update).await,
            Err(StoreError::Conflict(_))
        ));
        assert_eq!(store.get_instance("a").await.unwrap(), first);
        assert_eq!(store.get_instance("b").await.unwrap(), second);
        assert!(matches!(
            store.save_instance(instance(temp.path(), "missing")).await,
            Err(StoreError::NotFound(_))
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_directory_is_duplicate() {
        let temp = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(":memory:").await.unwrap();
        let first = instance(temp.path(), "a");
        std::os::unix::fs::symlink(&first.metadata.instance_dir, temp.path().join("alias"))
            .unwrap();
        let mut alias = first.clone();
        alias.metadata.id = "b".into();
        alias.metadata.instance_dir = temp.path().join("alias");
        store.insert_instance(first).await.unwrap();
        assert!(matches!(
            store.insert_instance(alias).await,
            Err(StoreError::Conflict(_))
        ));
    }

    #[tokio::test]
    async fn runs_enforce_identity_and_support_update_and_limits() {
        let temp = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(":memory:").await.unwrap();
        store
            .insert_instance(instance(temp.path(), "a"))
            .await
            .unwrap();
        let first = run("r1", "a");
        store
            .begin_run(&store.get_instance("a").await.unwrap(), &first)
            .await
            .unwrap();
        assert!(matches!(
            store
                .begin_run(&store.get_instance("a").await.unwrap(), &first)
                .await,
            Err(StoreError::Conflict(_))
        ));
        assert!(matches!(
            store
                .begin_run(&instance(temp.path(), "missing"), &run("orphan", "missing"))
                .await,
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            store.save_run(run("missing", "a")).await,
            Err(StoreError::NotFound(_))
        ));
        let mut moved = first.clone();
        moved.instance_id = "other".into();
        assert!(matches!(
            store.save_run(moved).await,
            Err(StoreError::Conflict(_))
        ));
        let mut ended = first;
        ended.ended_at = Some("2026-01-01T00:10:00Z".into());
        ended.outcome = "exited".into();
        ended.error = Some("test failure".into());
        ended.exit_code = Some(-1);
        store.save_run(ended.clone()).await.unwrap();
        let mut second = run("r2", "a");
        second.started_at = "2026-01-02T00:00:00Z".into();
        store
            .begin_run(&store.get_instance("a").await.unwrap(), &second)
            .await
            .unwrap();
        assert_eq!(store.list_runs("a", 1).await.unwrap(), vec![second.clone()]);
        assert_eq!(store.list_runs("a", 20).await.unwrap(), vec![second, ended]);
        assert!(store.list_runs("a", 0).await.unwrap().is_empty());
        assert!(store.list_runs("unknown", 20).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn lifecycle_state_transactions_roll_back_and_upsert() {
        let temp = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(":memory:").await.unwrap();
        let original = instance(temp.path(), "a");
        store.insert_instance(original.clone()).await.unwrap();
        let mut starting = original.clone();
        starting.metadata.state = InstanceState::Starting;
        starting.recovery_required = true;
        let first = run("r1", "a");
        store.begin_run(&starting, &first).await.unwrap();
        assert_eq!(store.get_instance("a").await.unwrap(), starting);
        let mut ended_instance = starting.clone();
        ended_instance.metadata.state = InstanceState::Stopped;
        ended_instance.recovery_required = false;
        // A duplicate begin must not accidentally persist the instance change.
        assert!(matches!(
            store.begin_run(&ended_instance, &first).await,
            Err(StoreError::Conflict(_))
        ));
        assert_eq!(store.get_instance("a").await.unwrap(), starting);
        let mut ended_run = first;
        ended_run.outcome = "exited".into();
        ended_run.exit_code = Some(0);
        store.save_state(&ended_instance, &ended_run).await.unwrap();
        assert_eq!(store.get_instance("a").await.unwrap(), ended_instance);
        assert_eq!(store.list_runs("a", 10).await.unwrap(), vec![ended_run]);
        // Recovery may create a missing run via save_state.
        let recovered = run("recovered", "a");
        store.save_state(&starting, &recovered).await.unwrap();
        assert_eq!(store.list_runs("a", 10).await.unwrap().len(), 2);
        let other = instance(temp.path(), "b");
        store.insert_instance(other.clone()).await.unwrap();
        let mut invalid_owner = recovered;
        invalid_owner.instance_id = "b".into();
        let mut changed_other = other.clone();
        changed_other.last_error = Some("must roll back".into());
        assert!(matches!(
            store.save_state(&changed_other, &invalid_owner).await,
            Err(StoreError::Conflict(_))
        ));
        assert_eq!(store.get_instance("b").await.unwrap(), other);
        assert!(matches!(
            store.begin_run(&starting, &invalid_owner).await,
            Err(StoreError::Conflict(_))
        ));
    }

    #[tokio::test]
    async fn missing_directory_does_not_block_state_persistence() {
        let temp = tempfile::tempdir().unwrap();
        let database = temp.path().join("state.sqlite");
        let store = SqliteStore::open(&database).await.unwrap();
        store
            .insert_instance(instance(temp.path(), "a"))
            .await
            .unwrap();
        let mut saved = store.get_instance("a").await.unwrap();
        std::fs::remove_dir_all(&saved.metadata.instance_dir).unwrap();
        saved.metadata.state = InstanceState::Crashed;
        saved.last_error = Some("instance mount unavailable".into());
        saved.recovery_required = true;
        store.save_instance(saved.clone()).await.unwrap();
        let mut record = run("r1", "a");
        store.begin_run(&saved, &record).await.unwrap();
        record.outcome = "crashed".into();
        record.error = saved.last_error.clone();
        store.save_state(&saved, &record).await.unwrap();
        saved.metadata.state = InstanceState::Stopped;
        saved.recovery_required = false;
        record.outcome = "shutdown".into();
        record.ended_at = Some("2026-01-01T00:10:00Z".into());
        store.save_state(&saved, &record).await.unwrap();
        drop(store);
        let store = SqliteStore::open(&database).await.unwrap();
        assert_eq!(store.list_instances().await.unwrap(), vec![saved]);
        assert_eq!(store.list_runs("a", 10).await.unwrap(), vec![record]);
    }

    #[tokio::test]
    async fn directory_changes_are_rejected_without_partial_writes() {
        let temp = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(":memory:").await.unwrap();
        store
            .insert_instance(instance(temp.path(), "a"))
            .await
            .unwrap();
        let original = store.get_instance("a").await.unwrap();
        let record = run("r1", "a");
        store.begin_run(&original, &record).await.unwrap();
        let mut changed = original.clone();
        changed.metadata.instance_dir = temp.path().join("nonexistent");
        changed.last_error = Some("must not persist".into());
        assert!(matches!(
            store.save_instance(changed.clone()).await,
            Err(StoreError::Conflict(_))
        ));
        let new_run = run("r2", "a");
        assert!(matches!(
            store.begin_run(&changed, &new_run).await,
            Err(StoreError::Conflict(_))
        ));
        let mut updated_run = record.clone();
        updated_run.outcome = "must not persist".into();
        assert!(matches!(
            store.save_state(&changed, &updated_run).await,
            Err(StoreError::Conflict(_))
        ));
        assert!(matches!(
            store.save_state(&changed, &new_run).await,
            Err(StoreError::Conflict(_))
        ));
        // Even lexically different spellings of the same directory are rejected.
        changed.metadata.instance_dir = original.metadata.instance_dir.join(".");
        assert!(matches!(
            store.save_instance(changed).await,
            Err(StoreError::Conflict(_))
        ));
        assert_eq!(store.get_instance("a").await.unwrap(), original);
        assert_eq!(store.list_runs("a", 10).await.unwrap(), vec![record]);
    }

    #[tokio::test]
    async fn delete_instance_removes_runs_and_events_atomically() {
        let temp = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(":memory:").await.unwrap();
        store
            .insert_instance(instance(temp.path(), "a"))
            .await
            .unwrap();
        store
            .insert_instance(instance(temp.path(), "b"))
            .await
            .unwrap();
        store
            .begin_run(&store.get_instance("a").await.unwrap(), &run("r1", "a"))
            .await
            .unwrap();
        store
            .append_event(event("a", "start", None, serde_json::json!({})))
            .await
            .unwrap();
        store
            .begin_run(&store.get_instance("b").await.unwrap(), &run("r2", "b"))
            .await
            .unwrap();
        store
            .append_event(event("b", "install", None, serde_json::json!({})))
            .await
            .unwrap();

        assert!(store.delete_instance("a").await.unwrap());
        assert!(matches!(
            store.get_instance("a").await,
            Err(StoreError::NotFound(_))
        ));
        assert!(store.list_runs("a", 10).await.unwrap().is_empty());
        assert!(store.list_events("a", 10).await.unwrap().is_empty());
        // Other instances and their history are untouched.
        assert!(store.get_instance("b").await.is_ok());
        assert_eq!(store.list_runs("b", 10).await.unwrap().len(), 1);
        assert_eq!(store.list_events("b", 10).await.unwrap().len(), 1);
        // Unknown IDs are never fabricated as success.
        assert!(!store.delete_instance("a").await.unwrap());
        assert!(!store.delete_instance("missing").await.unwrap());
    }

    #[tokio::test]
    async fn migrations_set_version_and_reject_future_schema() {
        let temp = tempfile::tempdir().unwrap();
        let database = temp.path().join("state.sqlite");
        let store = SqliteStore::open(&database).await.unwrap();
        store
            .execute(|connection| {
                let version: i64 = connection
                    .pragma_query_value(None, "user_version", |r| r.get(0))
                    .unwrap();
                assert_eq!(version, SCHEMA_VERSION);
                let journal: String = connection
                    .pragma_query_value(None, "journal_mode", |r| r.get(0))
                    .unwrap();
                assert_eq!(journal, "wal");
                let foreign_keys: bool = connection
                    .pragma_query_value(None, "foreign_keys", |r| r.get(0))
                    .unwrap();
                assert!(foreign_keys);
                let timeout: i64 = connection
                    .pragma_query_value(None, "busy_timeout", |r| r.get(0))
                    .unwrap();
                assert_eq!(timeout, 5000);
                connection
                    .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
                    .unwrap();
                Ok(())
            })
            .await
            .unwrap();
        drop(store);
        assert!(
            matches!(SqliteStore::open(&database).await, Err(StoreError::Unavailable(message)) if message.contains("schema version"))
        );
        let connection = Connection::open(&database).unwrap();
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION + 1);
    }

    #[tokio::test]
    async fn metrics_samples_migrate_from_v9_and_cascade_on_instance_delete() {
        let temp = tempfile::tempdir().unwrap();
        let database = temp.path().join("v9.sqlite");
        // Build a v1 DB and upgrade all the way to SCHEMA_VERSION (10)
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE instances (id TEXT PRIMARY KEY NOT NULL, canonical_dir TEXT NOT NULL UNIQUE, metadata TEXT NOT NULL, last_error TEXT, recovery_required INTEGER NOT NULL CHECK (recovery_required IN (0, 1)));
                     CREATE TABLE runs (id TEXT PRIMARY KEY NOT NULL, instance_id TEXT NOT NULL REFERENCES instances(id) ON DELETE RESTRICT, actor_sub TEXT NOT NULL, started_at TEXT NOT NULL, ended_at TEXT, pid INTEGER, process_identity TEXT, outcome TEXT NOT NULL, error TEXT, exit_code INTEGER);
                     CREATE INDEX runs_instance_started ON runs(instance_id, started_at DESC, id DESC);
                     PRAGMA user_version = 1;",
                )
                .unwrap();
        }
        let store = SqliteStore::open(&database).await.unwrap();
        store.insert_instance(instance(temp.path(), "a")).await.unwrap();
        store.insert_instance(instance(temp.path(), "b")).await.unwrap();
        store
            .insert_metrics_samples(vec![
                crate::metrics_history::MetricsSample {
                    instance_id: "a".into(),
                    sampled_at_ms: 1_000,
                    state: "running".into(),
                    bridge_connected: true,
                    tps: Some(20.0),
                    mspt: Some(5.0),
                    online_players: Some(2),
                    heap_used_bytes: Some(128),
                    heap_max_bytes: Some(512),
                    rss_bytes: Some(256),
                },
                crate::metrics_history::MetricsSample {
                    instance_id: "b".into(),
                    sampled_at_ms: 1_000,
                    state: "running".into(),
                    bridge_connected: false,
                    tps: None,
                    mspt: None,
                    online_players: None,
                    heap_used_bytes: None,
                    heap_max_bytes: None,
                    rss_bytes: Some(128),
                },
            ])
            .await
            .unwrap();
        assert_eq!(store.query_metrics_samples("a", 0, 2_000).await.unwrap().len(), 1);
        assert!(store.delete_instance("a").await.unwrap());
        assert!(store.query_metrics_samples("a", 0, 2_000).await.unwrap().is_empty());
        assert_eq!(store.query_metrics_samples("b", 0, 2_000).await.unwrap().len(), 1);
    }
}
