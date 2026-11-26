//! Isolated lab journal. No production instance, install, or selection tables are used.
use super::{failure, CatalogTarget, Run, Target};
use axum::http::StatusCode;
use rusqlite::{params, Connection, Transaction};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
pub(super) struct Journal {
    path: PathBuf,
    initialized: Arc<Mutex<bool>>,
}

pub(super) type Result<T> = std::result::Result<T, super::Error>;

pub(super) fn db(error: impl std::fmt::Display) -> super::Error {
    tracing::error!(%error, "bridge validation journal unavailable");
    failure(
        StatusCode::SERVICE_UNAVAILABLE,
        "validation_journal_unavailable",
    )
}

impl Journal {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            initialized: Default::default(),
        }
    }

    // All operations execute under one lock, off the async request executor. A failed
    // commit never publishes a partial catalog line or partially updated test result.
    pub(super) async fn with<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Transaction) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut initialized = this.initialized.lock().map_err(db)?;
            let mut con = Connection::open(this.path).map_err(db)?;
            if !*initialized {
                let tx = con.transaction().map_err(db)?;
                tx.execute_batch("CREATE TABLE IF NOT EXISTS targets(mc TEXT,loader TEXT,build TEXT,available INTEGER NOT NULL,PRIMARY KEY(mc,loader,build));
                    CREATE TABLE IF NOT EXISTS runs(id TEXT PRIMARY KEY, data TEXT NOT NULL);").map_err(db)?;
                tx.execute_batch("CREATE TABLE IF NOT EXISTS auto_jobs(id TEXT PRIMARY KEY, state TEXT NOT NULL, builds TEXT NOT NULL);
                    CREATE TABLE IF NOT EXISTS auto_runs(run_id TEXT PRIMARY KEY, job_id TEXT NOT NULL);
                    CREATE INDEX IF NOT EXISTS auto_runs_job ON auto_runs(job_id);").map_err(db)?;
                // Application's data-root lock excludes a second service process. These
                // rows came from a previous process; never resume or mark them passed.
                tx.execute("UPDATE runs SET data=json_set(data,'$.status','interrupted','$.phase','interrupted','$.summary','Service restarted before validation finished')
                    WHERE json_extract(data,'$.status') IN ('pending','running')", []).map_err(db)?;
                tx.execute_batch("UPDATE auto_jobs SET state=json_set(state,'$.status','cancelled','$.summary','Auto-match cancelled before restart') WHERE json_extract(state,'$.status')='cancelling';
                    UPDATE auto_jobs SET state=json_set(state,'$.status','interrupted','$.summary','Service restarted while waiting for catalog sync') WHERE json_extract(state,'$.status')='waiting_for_sync';
                    UPDATE runs SET data=json_set(data,'$.status','cancelled','$.phase','cancelled','$.summary','Verification cancelled before restart') WHERE json_extract(data,'$.status')='cancelling';").map_err(db)?;
                tx.commit().map_err(db)?;
                *initialized = true;
            }
            let tx = con.transaction().map_err(db)?;
            let value = f(&tx)?;
            tx.commit().map_err(db)?;
            Ok(value)
        }).await.map_err(db)?
    }

    pub async fn sync(&self, mc: String, loader: String, builds: Vec<String>) -> Result<usize> {
        if !crate::server_versions::policy::is_validation_mc_supported(&mc) {
            return Err(failure(StatusCode::BAD_REQUEST, "unsupported_mc_version"));
        }
        self.with(move |tx| {
            tx.execute(
                "UPDATE targets SET available=0 WHERE mc=?1 AND loader=?2",
                params![mc, loader],
            )
            .map_err(db)?;
            for v in builds {
                tx
                    .execute(
                        "INSERT INTO targets VALUES(?,?,?,1) ON CONFLICT(mc,loader,build) DO UPDATE SET available=1",
                        params![mc, loader, v],
                    )
                    .map_err(db)?;
            }
            // Prune withdrawn targets that have no recorded runs so stale/ineligible rows
            // do not accumulate in the validation tree, while preserving targets with evidence.
            tx.execute(
                "DELETE FROM targets
                 WHERE mc=?1 AND loader=?2 AND available=0
                   AND NOT EXISTS (
                       SELECT 1 FROM runs
                       WHERE json_extract(data,'$.mc_version')=targets.mc
                         AND json_extract(data,'$.loader')=targets.loader
                         AND json_extract(data,'$.loader_version')=targets.build
                   )",
                params![mc, loader],
            )
            .map_err(db)?;
            let total: usize = tx
                .query_row("SELECT count(*) FROM targets", [], |r| r.get(0))
                .map_err(db)?;
            if total > 65_536 {
                return Err(failure(StatusCode::CONFLICT, "validation_catalog_limit"));
            }
            tx.query_row("SELECT count(*) FROM targets WHERE mc=? AND loader=? AND available=1", params![mc, loader], |r| r.get(0)).map_err(db)
        })
        .await
    }

    pub async fn ensure_targets(&self, targets: Vec<(String, String, String)>) -> Result<usize> {
        if targets.is_empty() {
            return Ok(0);
        }
        self.with(move |tx| {
            let mut inserted = 0usize;
            for (mc, loader, build) in targets {
                if !crate::server_versions::policy::is_validation_mc_supported(&mc) {
                    continue;
                }
                let n = tx
                    .execute(
                        "INSERT OR IGNORE INTO targets(mc, loader, build, available) VALUES(?1, ?2, ?3, 1)",
                        params![mc, loader, build],
                    )
                    .map_err(db)?;
                inserted += n;
            }
            Ok(inserted)
        })
        .await
    }

    pub async fn snapshot(&self) -> Result<(Vec<CatalogTarget>, Vec<Run>)> {
        self.with(|tx| {
            let mut q = tx
                .prepare("SELECT mc,loader,build,available FROM targets ORDER BY mc,loader,rowid")
                .map_err(db)?;
            let targets = q
                .query_map([], |r| {
                    Ok(CatalogTarget {
                        target: Target {
                            mc_version: r.get(0)?,
                            loader: r.get(1)?,
                            loader_version: r.get(2)?,
                        },
                        available: r.get(3)?,
                        verified_artifact_ids: vec![],
                        optimistic_artifact_ids: vec![],
                        optimistic_evidence: vec![],
                    })
                })
                .map_err(db)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db)?;
            // Stage diagnostics are byte-bounded by Progress before persistence;
            // history can include them without fetching unbounded process output.
            let mut q = tx
                .prepare("SELECT data FROM runs ORDER BY rowid DESC LIMIT 256")
                .map_err(db)?;
            let mut runs = Vec::new();
            for row in q.query_map([], |r| r.get::<_, String>(0)).map_err(db)? {
                runs.push(serde_json::from_str(&row.map_err(db)?).map_err(db)?);
            }
            Ok((targets, runs))
        })
        .await
    }

    /// Exactly one validation may execute at a time, so a running validation is
    /// always the latest insertion. Polling need not decode the other 255 rows.
    pub async fn latest_run(&self) -> Result<Option<Run>> {
        self.with(|tx| {
            use rusqlite::OptionalExtension;
            let data: Option<String> = tx
                .query_row("SELECT data FROM runs ORDER BY rowid DESC LIMIT 1", [], |r| r.get(0))
                .optional().map_err(db)?;
            data.map(|raw| serde_json::from_str(&raw).map_err(db)).transpose()
        }).await
    }

    pub async fn start(&self, run: Run, job: Option<super::auto_match::Job>, explicit_trial: bool) -> Result<()> {
        if !crate::server_versions::policy::is_validation_mc_supported(&run.target.mc_version) {
            return Err(failure(StatusCode::BAD_REQUEST, "unsupported_mc_version"));
        }
        self.with(move |tx| {
            let t = &run.target;
            let found = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM targets WHERE mc=? AND loader=? AND build=? AND available=1)",
                    params![t.mc_version, t.loader, t.loader_version],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(db)?;
            if !found && !explicit_trial {
                return Err(failure(
                    StatusCode::BAD_REQUEST,
                    "unknown_validation_target",
                ));
            }
            tx.execute(
                "INSERT INTO runs VALUES(?,?)",
                params![run.id, serde_json::to_string(&run).map_err(db)?],
            )
            .map_err(db)?;
            if let Some(job) = job {
                tx.execute("INSERT INTO auto_runs VALUES(?,?)", params![run.id, job.id]).map_err(db)?;
                super::auto_store::save(tx, &job)?;
            } else {
                tx.execute("DELETE FROM runs WHERE rowid IN (SELECT rowid FROM runs WHERE id NOT IN (SELECT run_id FROM auto_runs) ORDER BY rowid DESC LIMIT -1 OFFSET 256)", []).map_err(db)?;
            }
            Ok(())
        })
        .await
    }

    pub async fn cancel_run(&self, id: String) -> Result<Run> {
        use rusqlite::OptionalExtension;
        self.with(move |tx| {
            let raw: String = tx.query_row("SELECT data FROM runs WHERE id=?", [&id], |r| r.get(0))
                .optional().map_err(db)?.ok_or_else(|| failure(StatusCode::NOT_FOUND,"validation_run_not_found"))?;
            let mut run: Run = serde_json::from_str(&raw).map_err(db)?;
            if tx.query_row("SELECT EXISTS(SELECT 1 FROM auto_runs WHERE run_id=?)", [&id], |r| r.get::<_,bool>(0)).map_err(db)? {
                return Err(failure(StatusCode::CONFLICT,"cancel_auto_match_instead"));
            }
            match run.status.as_str() {
                "cancelling" | "cancelled" => return Ok(run),
                "running" if run.phase.as_deref() != Some("publishing") => (),
                _ => return Err(failure(StatusCode::CONFLICT,"validation_already_finishing")),
            }
            run.status = "cancelling".into();
            run.summary = "Stopping after the active stage; verification evidence will not be published".into();
            tx.execute("UPDATE runs SET data=? WHERE id=?",params![serde_json::to_string(&run).map_err(db)?, id]).map_err(db)?;
            Ok(run)
        }).await
    }

    pub async fn run_active(&self, id: &str) -> Result<bool> {
        let id = id.to_owned();
        self.with(move |tx| tx.query_row("SELECT json_extract(data,'$.status')='running' FROM runs WHERE id=?", [id], |r| r.get(0)).map_err(db)).await
    }

    // Publication spans a filesystem update and the journal. Claim it before
    // touching the evidence store; cancellation cannot overtake that commit.
    pub async fn claim_publication(&self, id: &str) -> Result<bool> {
        let id = id.to_owned();
        self.with(move |tx| Ok(tx.execute("UPDATE runs SET data=json_set(data,'$.phase','publishing') WHERE id=? AND json_extract(data,'$.status')='running'", [id]).map_err(db)? == 1)).await
    }

    pub async fn finish(&self, run: Run) -> Result<()> {
        self.with(move |tx| {
            let changed = tx
                .execute(
                    // Progress snapshots can race a manual cancellation. Do not replace
                    // its decision/summary with the worker's stale running state.
                    "UPDATE runs SET data=CASE WHEN json_extract(data,'$.status')='cancelling' AND json_extract(?1,'$.status')='running' THEN json_set(?1,'$.status','cancelling','$.summary',json_extract(data,'$.summary')) ELSE ?1 END WHERE id=?2",
                    params![serde_json::to_string(&run).map_err(db)?, run.id],
                )
                .map_err(db)?;
            if changed != 1 {
                return Err(db("missing validation run"));
            }
            Ok(())
        })
        .await
    }
}
