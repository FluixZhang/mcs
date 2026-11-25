use super::*;
use crate::application::{store::WorkspaceRows, ActivitySummary};

pub(super) fn snapshot(
    db: &mut Connection,
    actor: String,
    requested: Option<String>,
) -> Result<WorkspaceRows, StoreError> {
    let tx = db.transaction().map_err(database_error)?;
    let instances = {
        let mut stmt = tx
            .prepare("SELECT metadata,last_error,recovery_required FROM instances ORDER BY id")
            .map_err(database_error)?;
        let rows = stmt.query_map([], read_instance).map_err(database_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(database_error)?
    };
    let selected = instances
        .iter()
        .find(|i| Some(&i.metadata.id) == requested.as_ref())
        .or(instances.first())
        .map(|i| i.metadata.id.clone());
    let mut result = WorkspaceRows {
        instances,
        selected_instance_id: selected.clone(),
        global_activity: Default::default(),
        instance_activity: Default::default(),
        recent_operations: vec![],
        lifecycle_operation: None,
    };
    // Compute both exact summaries together. Terminal retained operations cannot
    // contribute to either, so don't parse their (potentially large) documents.
    let mut stmt = tx.prepare("SELECT instance_id, SUM(status='running'), SUM(status='blocked'), SUM(cleanup!='retained')
        FROM operations o LEFT JOIN operation_owners w ON w.operation_id=o.id
        WHERE (status!='finished' OR cleanup!='retained') AND (w.owner_sub IS NULL OR w.owner_sub=?1)
        AND json_extract(document,'$.kind')!='run' GROUP BY instance_id").map_err(database_error)?;
    let stats = stmt
        .query_map([&actor], |r| {
            Ok((
                r.get::<_, String>(0)?,
                ActivitySummary {
                    running: r.get(1)?,
                    blocked: r.get(2)?,
                    cleanup_pending: r.get(3)?,
                },
            ))
        })
        .map_err(database_error)?;
    for row in stats {
        let (id, counts) = row.map_err(database_error)?;
        result.global_activity.running += counts.running;
        result.global_activity.blocked += counts.blocked;
        result.global_activity.cleanup_pending += counts.cleanup_pending;
        if Some(&id) == selected.as_ref() {
            result.instance_activity = counts;
        }
    }
    if let Some(id) = selected {
        let visible = "SELECT sequence,document,w.owner_sub FROM operations o LEFT JOIN operation_owners w ON w.operation_id=o.id WHERE instance_id=?1 AND (w.owner_sub IS NULL OR w.owner_sub=?2)";
        let base = format!("{visible} AND (status!='finished' OR cleanup!='retained')");
        let mut stmt = tx.prepare(&format!("{base} AND json_extract(document,'$.kind')!='run' ORDER BY CASE WHEN status='blocked' THEN 0 WHEN status='running' THEN 1 WHEN cleanup='failed' THEN 2 ELSE 3 END, sequence DESC LIMIT 4")).map_err(database_error)?;
        result.recent_operations = stmt
            .query_map(params![id, actor], operations::decode)
            .map_err(database_error)?
            .collect::<Result<_, _>>()
            .map_err(database_error)?;
        // Include the actual head of history (even short operations that finish
        // entirely between probes) without evicting high-priority older work.
        let mut head = tx
            .prepare(&format!("{visible} ORDER BY sequence DESC LIMIT 12"))
            .map_err(database_error)?;
        for op in head
            .query_map(params![id, actor], operations::decode)
            .map_err(database_error)?
        {
            let op = op.map_err(database_error)?;
            if !result
                .recent_operations
                .iter()
                .any(|other| other.id == op.id)
            {
                result.recent_operations.push(op);
            }
        }
        result
            .recent_operations
            .sort_by_key(|op| std::cmp::Reverse(op.sequence));
        result.lifecycle_operation = tx.query_row(&format!("{base} AND status='running' AND json_extract(document,'$.kind') IN ('lifecycle_stop','lifecycle_restart') ORDER BY sequence DESC LIMIT 1"), params![id,actor], operations::decode).optional().map_err(database_error)?;
    }
    Ok(result)
}
