//! A job's cursor and its in-flight run ID are committed together when starting a probe.
//! After restart a terminal result is consumed once; an interrupted probe retries its pinned bytes.
use super::{
    auto_match::{order_builds, Job, Request},
    failure,
    journal::{db, Journal, Result},
    Run,
};
use axum::http::StatusCode;
use rusqlite::{params, OptionalExtension, Transaction};
const ACTIVE: &str = "SELECT state, builds FROM auto_jobs WHERE json_extract(state,'$.status') IN ('queued','running','cancelling') LIMIT 1";
pub(super) fn save(tx: &Transaction<'_>, job: &Job) -> Result<()> {
    if tx
        .execute(
            "UPDATE auto_jobs SET state=? WHERE id=? AND json_extract(state,'$.status') IN ('queued','running')",
            params![serde_json::to_string(job).map_err(db)?, job.id],
        )
        .map_err(db)?
        != 1
    {
        return Err(failure(StatusCode::CONFLICT, "auto_match_no_longer_active"));
    }
    Ok(())
}
fn load(tx: &Transaction<'_>, id: &str) -> Result<Job> {
    let raw: String = tx
        .query_row("SELECT state FROM auto_jobs WHERE id=?", [id], |r| r.get(0))
        .optional()
        .map_err(db)?
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "auto_match_not_found"))?;
    serde_json::from_str(&raw).map_err(db)
}
impl Journal {
    pub(super) async fn cancel_job(&self, id: String) -> Result<Job> {
        self.with(move |tx| {
            let mut job = load(tx, &id)?;
            match job.status.as_str() {
                "cancelling" | "cancelled" => return Ok(job),
                "queued" | "running" => (),
                _ => return Err(failure(StatusCode::CONFLICT,"auto_match_already_finished")),
            }
            if let Some(run_id) = &job.current_run_id {
                // Share the manual verifier's stage/publication barrier. Never kill a
                // provisioner or JVM mid-write. Publication already claimed can drain.
                tx.execute("UPDATE runs SET data=json_set(data,'$.status','cancelling','$.summary','Auto-match cancelled; draining current stage') WHERE id=? AND json_extract(data,'$.status')='running' AND json_extract(data,'$.phase') IS NOT 'publishing'", [run_id]).map_err(db)?;
                job.status = "cancelling".into();
                job.summary = "Stopping after the current probe; its result may still be published".into();
            } else {
                job.status = "cancelled".into();
                job.summary = "Auto-match cancelled".into();
            }
            save(tx, &job)?;
            Ok(job)
        }).await
    }
    // Called only after the slot owner stops driving. Inspect the committed row,
    // not its stale cursor: a concurrent cancellation takes priority over failure.
    pub(super) async fn finish_stopped_worker(&self, id: String, failure: String) -> Result<()> {
        self.with(move |tx| {
            let mut job = load(tx, &id)?;
            match job.status.as_str() {
                "cancelled" => return Ok(()),
                "cancelling" => {
                    job.status = "cancelled".into();
                    job.summary = "Auto-match cancelled after current probe".into();
                }
                "queued" | "running" => {
                    tracing::error!(%id, %failure, "auto-match worker failed");
                    job.status = "failed".into();
                    job.summary = failure;
                }
                _ => return Ok(()),
            }
            tx.execute("UPDATE auto_jobs SET state=? WHERE id=?", params![serde_json::to_string(&job).map_err(db)?, id]).map_err(db)?;
            Ok(())
        }).await
    }
    #[cfg(test)]
    pub(super) async fn enqueue(&self, req: Request, allow_explicit_trial: bool) -> Result<Job> {
        self.enqueue_filtered(req, allow_explicit_trial, None).await
    }

    pub(super) async fn enqueue_filtered(
        &self,
        req: Request,
        allow_explicit_trial: bool,
        catalog_filter: Option<std::sync::Arc<crate::server_versions::ServerVersionCatalogService>>,
    ) -> Result<Job> {
        self.with(move |tx| {
            if tx.prepare(ACTIVE).map_err(db)?.exists([]).map_err(db)? {
                return Err(failure(StatusCode::CONFLICT, "auto_match_in_progress"));
            }
            let mut query = tx.prepare("SELECT build FROM targets WHERE mc=? AND loader=? AND available=1 AND (?3 IS NULL OR build=?3)").map_err(db)?;
            let mut builds = query.query_map(params![req.mc_version, req.loader, req.loader_version], |r| r.get::<_, String>(0))
                .map_err(db)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db)?;
            if req.loader_version.is_none() {
                if let Some(svc) = catalog_filter {
                    let keys: Vec<(String, String, String)> = builds
                        .iter()
                        .map(|b| (req.mc_version.clone(), req.loader.clone(), b.clone()))
                        .collect();
                    if let Ok(allowed) = svc.filter_validation_targets(&keys) {
                        let mut idx = 0usize;
                        builds.retain(|_| {
                            let keep = allowed.get(idx).copied().unwrap_or(false);
                            idx += 1;
                            keep
                        });
                    }
                }
            }
            let off_catalog = builds.is_empty();
            if off_catalog {
                let build = req.loader_version.as_ref().filter(|_| allow_explicit_trial)
                    .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "unknown_validation_target"))?;
                builds.push(build.clone());
            }
            let total = builds.len();
            if req.loader_version.is_none() {
                order_builds(&mut builds);
            }
            let mut job = Job::new(req, total, total - builds.len());
            job.off_catalog = off_catalog;
            tx.execute("INSERT INTO auto_jobs VALUES(?,?,?)", params![job.id, serde_json::to_string(&job).map_err(db)?, serde_json::to_string(&builds).map_err(db)?]).map_err(db)?;
            // Job diagnostics outlive the manual run ring but not their retained job.
            tx.execute_batch("DELETE FROM auto_jobs WHERE rowid IN (SELECT rowid FROM auto_jobs ORDER BY rowid DESC LIMIT -1 OFFSET 32);
                DELETE FROM runs WHERE id IN (SELECT run_id FROM auto_runs WHERE job_id NOT IN (SELECT id FROM auto_jobs));
                DELETE FROM auto_runs WHERE job_id NOT IN (SELECT id FROM auto_jobs);").map_err(db)?;
            Ok(job)
        }).await
    }
    pub(super) async fn active_job(&self) -> Result<Option<(Job, Vec<String>)>> {
        self.with(|tx| {
            let raw: Option<(String, String)> = tx
                .query_row(ACTIVE, [], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()
                .map_err(db)?;
            raw.map(|(j, b)| {
                Ok((
                    serde_json::from_str(&j).map_err(db)?,
                    serde_json::from_str(&b).map_err(db)?,
                ))
            })
            .transpose()
        })
        .await
    }
    pub(super) async fn jobs(&self) -> Result<Vec<Job>> {
        self.with(|tx| {
            let mut q = tx
                .prepare("SELECT state FROM auto_jobs ORDER BY rowid DESC LIMIT 32")
                .map_err(db)?;
            let mut out = Vec::new();
            for raw in q.query_map([], |r| r.get::<_, String>(0)).map_err(db)? {
                out.push(serde_json::from_str(&raw.map_err(db)?).map_err(db)?);
            }
            Ok(out)
        })
        .await
    }
    pub(super) async fn checkpoint(&self, job: &Job) -> Result<()> {
        let job = job.clone();
        self.with(move |tx| save(tx, &job)).await
    }
    pub(super) async fn job_run(&self, id: String) -> Result<Run> {
        self.with(move |tx| {
            let raw: String = tx
                .query_row("SELECT data FROM runs WHERE id=?", [id], |r| r.get(0))
                .map_err(db)?;
            serde_json::from_str(&raw).map_err(db)
        })
        .await
    }
    pub(super) async fn job_detail(
        &self,
        id: String,
        offset: u32,
        limit: u32,
    ) -> Result<(Job, Vec<Run>, usize)> {
        self.with(move |tx| {
            let raw: Option<String> = tx.query_row("SELECT state FROM auto_jobs WHERE id=?", [&id], |r| r.get(0)).optional().map_err(db)?;
            let job = serde_json::from_str(&raw.ok_or_else(|| failure(StatusCode::NOT_FOUND, "auto_match_not_found"))?).map_err(db)?;
            let count = tx.query_row("SELECT COUNT(*) FROM auto_runs WHERE job_id=?", [&id], |r| r.get(0)).map_err(db)?;
            let mut q = tx.prepare("SELECT runs.data FROM auto_runs JOIN runs ON runs.id=auto_runs.run_id WHERE job_id=? ORDER BY auto_runs.rowid DESC LIMIT ? OFFSET ?").map_err(db)?;
            let mut runs = vec![];
            for raw in q.query_map(params![id, limit, offset], |r| r.get::<_,String>(0)).map_err(db)? {
                runs.push(serde_json::from_str(&raw.map_err(db)?).map_err(db)?);
            }
            Ok((job, runs, count))
        }).await
    }
}
