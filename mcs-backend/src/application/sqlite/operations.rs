//! Operation storage shares the lifecycle connection/transactions, never a second DB.
use super::*;
use crate::application::operation::*;
use serde_json::json;

fn status(status: OperationStatus) -> &'static str {
    match status { OperationStatus::Running => "running", OperationStatus::Blocked => "blocked", OperationStatus::Finished => "finished" }
}

pub(super) fn migrate_owners(tx: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS operation_owners (operation_id TEXT PRIMARY KEY NOT NULL REFERENCES operations(id) ON DELETE CASCADE, owner_sub TEXT NOT NULL); CREATE INDEX IF NOT EXISTS operation_owner_subject ON operation_owners(owner_sub);").map_err(database_error)
}

pub(super) fn migrate(tx: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
    tx.execute_batch("CREATE TABLE operations (
        sequence INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE,
        instance_id TEXT NOT NULL, status TEXT NOT NULL CHECK(status IN ('running','blocked','finished')),
        cleanup TEXT NOT NULL DEFAULT 'retained', document TEXT NOT NULL);
        CREATE INDEX operations_instance_sequence ON operations(instance_id, sequence DESC);
        CREATE INDEX operations_status_sequence ON operations(status, sequence DESC);
        CREATE TABLE operation_events (
            operation_id TEXT NOT NULL REFERENCES operations(id) ON DELETE CASCADE,
            event_id INTEGER NOT NULL REFERENCES instance_events(id) ON DELETE CASCADE,
            PRIMARY KEY(operation_id, event_id));
        CREATE TABLE operation_logs (
            operation_id TEXT NOT NULL REFERENCES operations(id) ON DELETE CASCADE,
            instance_id TEXT NOT NULL, kind TEXT NOT NULL, log_id TEXT NOT NULL, owned INTEGER NOT NULL,
            PRIMARY KEY(operation_id,kind,log_id));
        CREATE INDEX operation_log_reference ON operation_logs(instance_id,kind,log_id);
        CREATE TABLE operation_tombstones (id TEXT PRIMARY KEY NOT NULL, instance_id TEXT NOT NULL);
    ").map_err(database_error)?;
    // A run ID is reliable historical evidence. Do not synthesize other batches.
    let runs = {
        let mut stmt = tx.prepare("SELECT id, instance_id, actor_sub, started_at, ended_at, pid, process_identity, outcome, error, exit_code FROM runs ORDER BY started_at,id").map_err(database_error)?;
        let rows = stmt.query_map([], read_run).map_err(database_error)?;
        rows.collect::<Result<Vec<_>,_>>().map_err(database_error)?
    };
    for run in runs { save_run(tx, &run)?; }
    tx.execute("INSERT OR IGNORE INTO operation_events(operation_id,event_id)
        SELECT o.id,e.id FROM operations o JOIN instance_events e ON e.instance_id=o.instance_id
        WHERE e.kind IN ('start','stop','crash') AND json_extract(e.details,'$.run_id')=json_extract(o.document,'$.source_id')
        AND json_extract(o.document,'$.kind')='run'", []).map_err(database_error)?;
    Ok(())
}

pub(super) fn decode(row: &rusqlite::Row<'_>) -> rusqlite::Result<Operation> {
    let document: String = row.get(1)?;
    let mut op: Operation = serde_json::from_str(&document).map_err(|e|
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e)))?;
    op.sequence = row.get(0)?;
    op.owner_sub = row.get(2)?;
    Ok(op)
}

fn find(db: &Connection, instance: &str, id: &str) -> Result<Operation, StoreError> {
    db.query_row("SELECT sequence,document,(SELECT owner_sub FROM operation_owners WHERE operation_id=operations.id) FROM operations WHERE instance_id=?1 AND id=?2", params![instance,id], decode)
        .optional().map_err(database_error)?.ok_or_else(|| StoreError::NotFound(id.into()))
}

// Called inside the same transaction that changed the operation or its
// detail. Only the owner (or everyone for unowned operations) sees the bump.
fn mod_changed(db: &Connection, op: &Operation) -> Result<(), StoreError> {
    if crate::api_mods::status_stream::mutation(&op.kind) {
        db.execute("INSERT INTO temp.mod_mutation_revision(instance,actor,revision) VALUES (?1,?2,1)
            ON CONFLICT(instance,actor) DO UPDATE SET revision=revision+1", params![op.instance_id,op.owner_sub.as_deref().unwrap_or("")]).map_err(database_error)?;
    }
    Ok(())
}
pub(super) fn save(db: &Connection, op: &Operation) -> Result<(), StoreError> {
    op.validate()?;
    if op.cleanup!=Cleanup::Retained { return Err(StoreError::Conflict("cleanup state is storage-owned".into())); }
    let tombstone: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM operation_tombstones WHERE id=?1)", [&op.id], |r| r.get(0)).map_err(database_error)?;
    if tombstone { return Err(StoreError::Conflict("operation was deleted".into())); }
    let old = db.query_row("SELECT sequence,document,(SELECT owner_sub FROM operation_owners WHERE operation_id=operations.id) FROM operations WHERE id=?1", [&op.id], decode).optional().map_err(database_error)?;
    if let Some(old) = old {
        if old.instance_id != op.instance_id || old.owner_sub != op.owner_sub || old.source_id != op.source_id || old.kind != op.kind || old.started_at != op.started_at {
            return Err(StoreError::Conflict("operation identity is immutable".into()));
        }
        if old.cleanup != Cleanup::Retained { return Err(StoreError::Conflict("operation cleanup is in progress".into())); }
        if old.logs.iter().any(|log| !op.logs.contains(log)) { return Err(StoreError::Conflict("operation log ownership is immutable".into())); }
        if old.status == OperationStatus::Finished {
            let mut next = op.clone(); next.sequence = old.sequence;
            if next == old { return Ok(()); }
            return Err(StoreError::Conflict("finished operation is immutable".into()));
        }
    }
    for log in &op.logs {
        if !(match log.kind.as_str() { "run"=>crate::instance::manager::valid_run_log_id(&log.id), "scan"=>crate::application::model::valid_scan_log_id(&log.id), _=>false }) {
            return Err(StoreError::Conflict("invalid operation log reference".into()));
        }
        let unavailable: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM operation_logs l JOIN operations o ON o.id=l.operation_id
            WHERE l.instance_id=?1 AND l.kind=?2 AND l.log_id=?3 AND l.operation_id!=?4
            AND (o.cleanup!='retained' OR (l.owned=1 AND ?5=1)))",
            params![op.instance_id,log.kind,log.id,op.id,log.owned], |r| r.get(0)).map_err(database_error)?;
        if unavailable { return Err(StoreError::Conflict("operation log already owned or being cleaned".into())); }
    }
    let document = serde_json::to_string(op).map_err(unavailable)?;
    db.execute("INSERT INTO operations(id,instance_id,status,document) VALUES(?1,?2,?3,?4)
        ON CONFLICT(id) DO UPDATE SET status=excluded.status,document=excluded.document", params![op.id,op.instance_id,status(op.status),document]).map_err(database_error)?;
    if let Some(owner)=&op.owner_sub {
        db.execute("INSERT OR IGNORE INTO operation_owners(operation_id,owner_sub) VALUES(?1,?2)",params![op.id,owner]).map_err(database_error)?;
    }
    // Log ownership cannot be forgotten by a later progress update.
    for log in &op.logs {
        db.execute("INSERT INTO operation_logs(operation_id,instance_id,kind,log_id,owned) VALUES(?1,?2,?3,?4,?5)
            ON CONFLICT(operation_id,kind,log_id) DO UPDATE SET owned=MAX(owned,excluded.owned)",
            params![op.id,op.instance_id,log.kind,log.id,log.owned]).map_err(database_error)?;
    }
    mod_changed(db, op)
}

pub(super) fn save_run(db: &Connection, run: &RunRecord) -> Result<(), StoreError> {
    // Historical deletion is sticky: lifecycle retries must not recreate a row.
    let mut op = Operation::from_run(run);
    let deleted: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM operation_tombstones WHERE id=?1)", [&op.id], |r| r.get(0)).map_err(database_error)?;
    if deleted { return Ok(()); }
    if let Ok(old) = find(db,&run.instance_id,&op.id) {
        // Do not let historical save retries reopen/alter terminal audit records
        // or interfere with an already prepared delete.
        if old.status==OperationStatus::Finished { return Ok(()); }
        op.logs=old.logs;
    }
    save(db, &op)
}

/// Exact IDs only. Unknown/ambiguous events remain unassociated.
pub(super) fn link_event(db: &Connection, event: &InstanceEvent) -> Result<(), StoreError> {
    let explicit = event.details.get("unified_operation_id").and_then(serde_json::Value::as_str);
    let by_run = event.details.get("run_id").and_then(serde_json::Value::as_str)
        .filter(|_| matches!(event.kind.as_str(),"start"|"stop"|"crash"))
        .map(|run| Operation::new(&event.instance_id,"run",run,"run","").id);
    let by_log:Option<String>=if let Some(log)=&event.log_id {
        let kind=event.details.get("log_kind").and_then(serde_json::Value::as_str).unwrap_or("run");
        db.query_row("SELECT operation_id FROM operation_logs WHERE instance_id=?1 AND kind=?2 AND log_id=?3 AND owned=1",
            params![event.instance_id,kind,log],|r|r.get(0)).optional().map_err(database_error)?
    } else { None };
    let Some(id) = explicit.or(by_run.as_deref()).or(by_log.as_deref()) else { return Ok(()); };
    let Some(mut op) = db.query_row("SELECT sequence,document,(SELECT owner_sub FROM operation_owners WHERE operation_id=operations.id) FROM operations WHERE id=?1 AND instance_id=?2",
        params![id,event.instance_id],decode).optional().map_err(database_error)? else { return Ok(()); };
    // No projection or resurrection. Deletion excludes late executor/event writes.
    if op.cleanup!=Cleanup::Retained { return Err(StoreError::Conflict("operation cleanup in progress".into())); }
    db.execute("INSERT OR IGNORE INTO operation_events(operation_id,event_id) VALUES(?1,?2)",params![id,event.id]).map_err(database_error)?;
    let run_log=op.kind=="run" && event.details.get("operation_log_reliable").and_then(serde_json::Value::as_bool)==Some(true);
    let scan_log=event.details.get("operation_log_owned").and_then(serde_json::Value::as_bool)==Some(true) && event.details.get("log_kind").and_then(serde_json::Value::as_str)==Some("scan");
    if run_log || scan_log {
        if let Some(log_id)=event.log_id.as_deref().filter(|id| if run_log { crate::instance::manager::valid_run_log_id(id) } else { crate::application::model::valid_scan_log_id(id) }) {
            let kind=if run_log { "run" } else { "scan" };
            let log=OperationLog{kind:kind.into(),id:log_id.into(),owned:true};
            if !op.logs.contains(&log) {
                let conflict:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM operation_logs WHERE instance_id=?1 AND kind=?4 AND log_id=?2 AND operation_id!=?3 AND owned=1)",
                    params![event.instance_id,log_id,id,kind],|r|r.get(0)).map_err(database_error)?;
                if conflict { return Err(StoreError::Conflict("log has another owner".into())); }
                op.logs.push(log);
                db.execute("INSERT OR IGNORE INTO operation_logs(operation_id,instance_id,kind,log_id,owned) VALUES(?1,?2,?4,?3,1)",params![id,event.instance_id,log_id,kind]).map_err(database_error)?;
                db.execute("UPDATE operations SET document=?2 WHERE id=?1",params![id,serde_json::to_string(&op).map_err(unavailable)?]).map_err(database_error)?;
            }
        }
    }
    mod_changed(db, &op)
}

impl SqliteStore {
    pub(super) async fn operation_save(&self, op: Operation) -> Result<(), StoreError> {
        self.execute(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(database_error)?;
            // Never create audit rows for a missing/deleted instance.
            let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM instances WHERE id=?1)", [&op.instance_id], |r| r.get(0)).map_err(database_error)?;
            if !exists { return Err(StoreError::NotFound(op.instance_id)); }
            save(&tx, &op)?;
            tx.commit().map_err(database_error)
        }).await
    }

    pub(super) async fn operation_get(&self, instance: String, id: String) -> Result<OperationDetail, StoreError> {
        self.execute(move |db| {
            let tx = db.transaction().map_err(database_error)?;
            let operation = find(&tx, &instance, &id)?;
            let mut stmt = tx.prepare("SELECT e.id,e.instance_id,e.kind,e.created_at,e.log_id,e.message,e.details FROM instance_events e
                JOIN operation_events l ON l.event_id=e.id WHERE l.operation_id=?1 ORDER BY e.id DESC LIMIT 501").map_err(database_error)?;
            let rows = stmt.query_map([id], read_event).map_err(database_error)?;
            let mut events = rows.collect::<Result<Vec<_>,_>>().map_err(database_error)?;
            let events_truncated = events.len() > 500; events.truncate(500);
            Ok(OperationDetail { operation, events, events_truncated })
        }).await
    }

    pub(super) async fn operation_list(&self, query: OperationQuery) -> Result<OperationPage, StoreError> {
        self.execute(move |db| {
            let limit = query.limit.unwrap_or(100).clamp(1,500) as usize;
            let mut stmt = db.prepare("SELECT sequence,document,(SELECT owner_sub FROM operation_owners WHERE operation_id=operations.id) FROM operations WHERE (?1 IS NULL OR instance_id=?1)
                AND (?2 IS NULL OR status=?2) AND (?3 IS NULL OR sequence<?3)
                AND (?5 IS NULL OR NOT EXISTS(SELECT 1 FROM operation_owners WHERE operation_id=operations.id) OR EXISTS(SELECT 1 FROM operation_owners WHERE operation_id=operations.id AND owner_sub=?5))
                ORDER BY sequence DESC LIMIT ?4").map_err(database_error)?;
            let rows = stmt.query_map(params![query.instance_id,query.status.map(status),query.before,limit+1,query.actor_sub], decode).map_err(database_error)?;
            let mut items = rows.collect::<Result<Vec<_>,_>>().map_err(database_error)?;
            let more = items.len()>limit; items.truncate(limit);
            let next_before = if more { items.last().map(|op| op.sequence) } else { None };
            Ok(OperationPage { items, next_before })
        }).await
    }

    pub(super) async fn operation_activity(&self, query: ActivityQuery) -> Result<ActivitySummary, StoreError> {
        self.execute(move |db| db.query_row("SELECT COALESCE(SUM(status='running'),0),COALESCE(SUM(status='blocked'),0),
            COALESCE(SUM(cleanup!='retained'),0) FROM operations WHERE (?1 IS NULL OR instance_id=?1)
            AND (?2=0 OR json_extract(document,'$.kind')!='run')
            AND (?3 IS NULL OR NOT EXISTS(SELECT 1 FROM operation_owners WHERE operation_id=operations.id) OR EXISTS(SELECT 1 FROM operation_owners WHERE operation_id=operations.id AND owner_sub=?3))",params![query.instance_id,query.exclude_run,query.actor_sub], |r|
            Ok(ActivitySummary { running:r.get(0)?,blocked:r.get(1)?,cleanup_pending:r.get(2)? })).map_err(database_error)).await
    }

    pub(super) async fn operation_prepare_delete(&self, instance: String, id: String) -> Result<Operation, StoreError> {
        self.execute(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(database_error)?;
            let mut op = find(&tx,&instance,&id)?;
            if op.status != OperationStatus::Finished { return Err(StoreError::Conflict("only finished operations may be deleted".into())); }
            op.cleanup = Cleanup::Pending;
            op.capabilities = Capabilities { delete:true, ..Default::default() };
            tx.execute("UPDATE operations SET cleanup='pending',document=?2 WHERE id=?1", params![id,serde_json::to_string(&op).map_err(unavailable)?]).map_err(database_error)?;
            // Shared logs remain; deletion owns neither shared cache nor installed files.
            for log in &mut op.logs {
                let shared: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM operation_logs WHERE instance_id=?1 AND kind=?2 AND log_id=?3 AND operation_id!=?4)",
                    params![instance,log.kind,log.id,id], |r| r.get(0)).map_err(database_error)?;
                if shared { log.owned=false; }
            }
            mod_changed(&tx,&op)?;
            tx.commit().map_err(database_error)?;
            Ok(op)
        }).await
    }

    pub(super) async fn operation_complete_delete(&self, instance: String, id: String, success: bool) -> Result<usize, StoreError> {
        self.execute(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(database_error)?;
            let mut op = find(&tx,&instance,&id)?;
            if op.status!=OperationStatus::Finished || op.cleanup==Cleanup::Retained { return Err(StoreError::Conflict("cleanup was not prepared".into())); }
            let mut cleared_events = 0;
            if success {
                tx.execute("INSERT OR IGNORE INTO operation_tombstones(id,instance_id) VALUES(?1,?2)", params![id,instance]).map_err(database_error)?;
                // Remove linked internal events only if no other operation references them.
                cleared_events = tx.execute("DELETE FROM instance_events WHERE id IN (SELECT event_id FROM operation_events WHERE operation_id=?1)
                    AND id NOT IN (SELECT event_id FROM operation_events WHERE operation_id!=?1)", [&id]).map_err(database_error)?;
                tx.execute("DELETE FROM operations WHERE id=?1", [&id]).map_err(database_error)?;
            } else {
                op.cleanup=Cleanup::Failed;
                tx.execute("UPDATE operations SET cleanup='failed',document=?2 WHERE id=?1", params![id,serde_json::to_string(&op).map_err(unavailable)?]).map_err(database_error)?;
            }
            mod_changed(&tx,&op)?;
            tx.commit().map_err(database_error)?;
            Ok(cleared_events)
        }).await
    }

    pub(super) async fn operation_recover(&self) -> Result<(), StoreError> {
        self.execute(|db| {
            let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(database_error)?;
            let mut ops = {
                let mut stmt=tx.prepare("SELECT sequence,document,(SELECT owner_sub FROM operation_owners WHERE operation_id=operations.id) FROM operations WHERE status!='finished'").map_err(database_error)?;
                let rows=stmt.query_map([],decode).map_err(database_error)?;
                rows.collect::<Result<Vec<_>,_>>().map_err(database_error)?
            };
            for op in &mut ops {
                if matches!(op.kind.as_str(),"run"|"mod_sync"|"mod_diagnose"|"lifecycle_stop"|"lifecycle_restart") {
                    op.finish("interrupted",json!({"reason":"supervisor_restarted"}),&crate::application::now());
                } else if matches!(op.kind.as_str(),"installation"|"backup_create"|"backup_restore"|"patch_apply") || Operation::new(&op.instance_id,"short",&op.source_id,&op.kind,"").id==op.id {
                    // Exact short-factory namespace, not a guessed event/time
                    // group. These executors cannot resume after process loss.
                    op.finish("outcome_unknown",json!({"reason":"supervisor_restarted","requires_reload":true,"changes_may_have_committed":true}),&crate::application::now());
                    op.result.as_mut().unwrap().issues.push(Issue{code:"verify_state".into(),payload:json!({"automatic_retry":false})});
                } else {
                    // Executors own resumability. Do not terminalize unknown kinds.
                    op.status=OperationStatus::Blocked;
                    op.blockers=vec![Issue{code:"executor_lease_check_required".into(),payload:json!({})}];
                    op.capabilities=Capabilities::default();
                }
                save(&tx,op)?;
            }
            tx.commit().map_err(database_error)
        }).await
    }
}
