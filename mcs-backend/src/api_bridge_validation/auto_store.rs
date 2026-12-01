//! A job's cursor and its in-flight run ID are committed together when starting a probe.
//! After restart a terminal result is consumed once; an interrupted probe retries its pinned bytes.
use super::{
    auto_match::{order_builds, EffectiveOptions, Job, QueuedEntry, Request},
    failure,
    journal::{db, Journal, Result},
    Run, Target,
};
use crate::server_versions::policy::{compare_mc_desc, is_validation_mc_supported};
use axum::http::StatusCode;
use rusqlite::{params, OptionalExtension, Transaction};
use std::collections::BTreeMap;

const ACTIVE: &str = "SELECT state, builds FROM auto_jobs WHERE json_extract(state,'$.status') IN ('queued','running','cancelling') LIMIT 1";
const ANY_LIVE_JOB: &str = "SELECT 1 FROM auto_jobs WHERE json_extract(state,'$.status') IN ('waiting_for_sync','queued','running','cancelling') LIMIT 1";

pub(super) fn save(tx: &Transaction<'_>, job: &Job) -> Result<()> {
    if tx
        .execute(
            "UPDATE auto_jobs SET state=? WHERE id=? AND json_extract(state,'$.status') IN ('waiting_for_sync','queued','running')",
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

fn loader_order(loader: &str) -> usize {
    super::sync_jobs::LOADERS
        .iter()
        .position(|&l| l == loader)
        .unwrap_or(usize::MAX)
}

impl Journal {
    pub(super) async fn cancel_job(&self, id: String) -> Result<Job> {
        self.with(move |tx| {
            let mut job = load(tx, &id)?;
            match job.status.as_str() {
                "cancelling" | "cancelled" => return Ok(job),
                "waiting_for_sync" | "queued" | "running" => (),
                _ => return Err(failure(StatusCode::CONFLICT, "auto_match_already_finished")),
            }
            if let Some(run_id) = &job.current_run_id {
                // Share the manual verifier's stage/publication barrier. Never kill a
                // provisioner or JVM mid-write. Publication already claimed can drain.
                tx.execute(
                    "UPDATE runs SET data=json_set(data,'$.status','cancelling','$.summary','Auto-match cancelled; draining current stage') WHERE id=? AND json_extract(data,'$.status')='running' AND json_extract(data,'$.phase') IS NOT 'publishing'",
                    [run_id],
                )
                .map_err(db)?;
                job.status = "cancelling".into();
                job.summary =
                    "Stopping after the current probe; its result may still be published".into();
            } else {
                job.status = "cancelled".into();
                job.summary = "Auto-match cancelled".into();
            }
            save(tx, &job)?;
            Ok(job)
        })
        .await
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
            tx.execute(
                "UPDATE auto_jobs SET state=? WHERE id=?",
                params![serde_json::to_string(&job).map_err(db)?, id],
            )
            .map_err(db)?;
            Ok(())
        })
        .await
    }

    #[cfg(test)]
    pub(super) async fn enqueue(&self, req: Request, allow_explicit_trial: bool) -> Result<Job> {
        let scope = if req.loader_version.is_some() {
            "build"
        } else {
            "line"
        };
        let mc_list = req.mc_version.clone().into_iter().collect();
        let loaders = req.loader.clone().into_iter().collect();
        let options = EffectiveOptions {
            optimistic_minor_match: req.optimistic_minor_match.unwrap_or(false),
            ultra_optimistic_match: req.ultra_optimistic_match.unwrap_or(false),
            stop_on_unmatched: req.stop_on_unmatched.unwrap_or(false),
            reverify_optimistic: req.reverify_optimistic.unwrap_or(false),
            sync_catalog_first: req.sync_catalog_first.unwrap_or(false),
            max_candidates: req.max_candidates.unwrap_or(2),
            seed_cleanup_policy: req.seed_cleanup_policy.unwrap_or_default(),
        };
        self.enqueue_resolved(
            req,
            scope.into(),
            mc_list,
            loaders,
            options,
            allow_explicit_trial,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn enqueue_resolved(
        &self,
        req: Request,
        scope: String,
        mc_versions: Vec<String>,
        loaders: Vec<String>,
        options: EffectiveOptions,
        allow_explicit_trial: bool,
        catalog_filter: Option<std::sync::Arc<crate::server_versions::ServerVersionCatalogService>>,
    ) -> Result<Job> {
        for mc in &mc_versions {
            if !is_validation_mc_supported(mc) {
                return Err(failure(StatusCode::BAD_REQUEST, "unsupported_mc_version"));
            }
        }
        self.with(move |tx| {
            if tx.prepare(ANY_LIVE_JOB).map_err(db)?.exists([]).map_err(db)? {
                return Err(failure(StatusCode::CONFLICT, "auto_match_in_progress"));
            }

            let is_single_build = scope == "build" && req.loader_version.is_some();
            let mut raw_targets: Vec<Target> = Vec::new();

            if is_single_build {
                let mc = mc_versions
                    .first()
                    .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "invalid_validation_line"))?;
                let loader = loaders
                    .first()
                    .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "invalid_validation_line"))?;
                let build = req.loader_version.as_deref().unwrap();
                let mut query = tx
                    .prepare(
                        "SELECT build FROM targets WHERE mc=? AND loader=? AND available=1 AND build=?",
                    )
                    .map_err(db)?;
                let found: Vec<String> = query
                    .query_map(params![mc, loader, build], |r| r.get::<_, String>(0))
                    .map_err(db)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(db)?;
                for b in found {
                    raw_targets.push(Target {
                        mc_version: mc.clone(),
                        loader: loader.clone(),
                        loader_version: b,
                    });
                }
            } else {
                let mut stmt = tx
                    .prepare("SELECT mc, loader, build FROM targets WHERE available=1")
                    .map_err(db)?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    })
                    .map_err(db)?;
                for row in rows {
                    let (mc, loader, build) = row.map_err(db)?;
                    if !is_validation_mc_supported(&mc) {
                        continue;
                    }
                    if !mc_versions.is_empty() && !mc_versions.contains(&mc) {
                        continue;
                    }
                    if !loaders.is_empty() && !loaders.contains(&loader) {
                        continue;
                    }
                    raw_targets.push(Target {
                        mc_version: mc,
                        loader,
                        loader_version: build,
                    });
                }

                if let Some(svc) = catalog_filter {
                    let keys: Vec<(String, String, String)> = raw_targets
                        .iter()
                        .map(|t| {
                            (
                                t.mc_version.clone(),
                                t.loader.clone(),
                                t.loader_version.clone(),
                            )
                        })
                        .collect();
                    if let Ok(allowed) = svc.filter_validation_targets(&keys) {
                        let mut idx = 0usize;
                        raw_targets.retain(|_| {
                            let keep = allowed.get(idx).copied().unwrap_or(false);
                            idx += 1;
                            keep
                        });
                    }
                }
            }

            let off_catalog = raw_targets.is_empty();
            if off_catalog {
                let build = req
                    .loader_version
                    .as_ref()
                    .filter(|_| is_single_build && allow_explicit_trial)
                    .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "unknown_validation_target"))?;
                raw_targets.push(Target {
                    mc_version: mc_versions[0].clone(),
                    loader: loaders[0].clone(),
                    loader_version: build.clone(),
                });
            }

            let total = raw_targets.len();
            let ordered_targets: Vec<Target> = if is_single_build {
                raw_targets
            } else {
                // Group by (mc_version, loader), filter/order builds per line via `order_builds`,
                // then order lines by MC descending -> loader order.
                let mut by_line: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
                for t in raw_targets {
                    by_line
                        .entry((t.mc_version, t.loader))
                        .or_default()
                        .push(t.loader_version);
                }
                let mut lines: Vec<((String, String), Vec<String>)> = by_line.into_iter().collect();
                lines.sort_by(|((mc_a, l_a), _), ((mc_b, l_b), _)| {
                    compare_mc_desc(mc_a, mc_b)
                        .then_with(|| loader_order(l_a).cmp(&loader_order(l_b)))
                        .then_with(|| l_a.cmp(l_b))
                });
                let mut out = Vec::new();
                for ((mc, loader), mut builds) in lines {
                    order_builds(&mut builds);
                    for b in builds {
                        out.push(Target {
                            mc_version: mc.clone(),
                            loader: loader.clone(),
                            loader_version: b,
                        });
                    }
                }
                out
            };

            let excluded_nonstandard = total.saturating_sub(ordered_targets.len());
            let mut job = Job::new(req, scope, total, excluded_nonstandard, options);
            job.off_catalog = off_catalog;
            let entries: Vec<QueuedEntry> = ordered_targets
                .into_iter()
                .map(QueuedEntry::Target)
                .collect();
            tx.execute(
                "INSERT INTO auto_jobs VALUES(?,?,?)",
                params![
                    job.id,
                    serde_json::to_string(&job).map_err(db)?,
                    serde_json::to_string(&entries).map_err(db)?
                ],
            )
            .map_err(db)?;
            // Job diagnostics outlive the manual run ring but not their retained job.
            tx.execute_batch(
                "DELETE FROM auto_jobs WHERE rowid IN (SELECT rowid FROM auto_jobs ORDER BY rowid DESC LIMIT -1 OFFSET 32);
                DELETE FROM runs WHERE id IN (SELECT run_id FROM auto_runs WHERE job_id NOT IN (SELECT id FROM auto_jobs));
                DELETE FROM auto_runs WHERE job_id NOT IN (SELECT id FROM auto_jobs);",
            )
            .map_err(db)?;
            Ok(job)
        })
        .await
    }

    pub(super) async fn has_live_job(&self) -> Result<bool> {
        self.with(|tx| tx.prepare(ANY_LIVE_JOB).map_err(db)?.exists([]).map_err(db))
            .await
    }

    pub(super) async fn enqueue_waiting_for_sync(
        &self,
        req: Request,
        scope: String,
        options: EffectiveOptions,
        sync_job_id: String,
    ) -> Result<Job> {
        self.with(move |tx| {
            if tx.prepare(ANY_LIVE_JOB).map_err(db)?.exists([]).map_err(db)? {
                return Err(failure(StatusCode::CONFLICT, "auto_match_in_progress"));
            }
            let mut job = Job::new(req, scope, 0, 0, options);
            job.status = "waiting_for_sync".into();
            job.sync_job_id = Some(sync_job_id.clone());
            job.summary = format!("等待前置目录同步任务（{sync_job_id}）完成…");
            let entries: Vec<QueuedEntry> = Vec::new();
            tx.execute(
                "INSERT INTO auto_jobs VALUES(?,?,?)",
                params![
                    job.id,
                    serde_json::to_string(&job).map_err(db)?,
                    serde_json::to_string(&entries).map_err(db)?
                ],
            )
            .map_err(db)?;
            tx.execute_batch(
                "DELETE FROM auto_jobs WHERE rowid IN (SELECT rowid FROM auto_jobs ORDER BY rowid DESC LIMIT -1 OFFSET 32);
                DELETE FROM runs WHERE id IN (SELECT run_id FROM auto_runs WHERE job_id NOT IN (SELECT id FROM auto_jobs));
                DELETE FROM auto_runs WHERE job_id NOT IN (SELECT id FROM auto_jobs);",
            )
            .map_err(db)?;
            Ok(job)
        })
        .await
    }

    pub(super) async fn activate_after_sync(
        &self,
        id: String,
        mc_versions: Vec<String>,
        loaders: Vec<String>,
        catalog_filter: Option<std::sync::Arc<crate::server_versions::ServerVersionCatalogService>>,
    ) -> Result<bool> {
        self.with(move |tx| {
            let mut job = load(tx, &id)?;
            if job.status != "waiting_for_sync" {
                return Ok(false);
            }
            let mut raw_targets: Vec<Target> = Vec::new();
            {
                let mut stmt = tx
                    .prepare("SELECT mc, loader, build FROM targets WHERE available=1")
                    .map_err(db)?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    })
                    .map_err(db)?;
                for row in rows {
                    let (mc, loader, build) = row.map_err(db)?;
                    if !is_validation_mc_supported(&mc) {
                        continue;
                    }
                    if !mc_versions.is_empty() && !mc_versions.contains(&mc) {
                        continue;
                    }
                    if !loaders.is_empty() && !loaders.contains(&loader) {
                        continue;
                    }
                    raw_targets.push(Target {
                        mc_version: mc,
                        loader,
                        loader_version: build,
                    });
                }
            }

            if let Some(svc) = catalog_filter {
                let keys: Vec<(String, String, String)> = raw_targets
                    .iter()
                    .map(|t| {
                        (
                            t.mc_version.clone(),
                            t.loader.clone(),
                            t.loader_version.clone(),
                        )
                    })
                    .collect();
                if let Ok(allowed) = svc.filter_validation_targets(&keys) {
                    let mut idx = 0usize;
                    raw_targets.retain(|_| {
                        let keep = allowed.get(idx).copied().unwrap_or(false);
                        idx += 1;
                        keep
                    });
                }
            }

            let total = raw_targets.len();
            if total == 0 {
                job.status = "failed".into();
                job.summary = "前置目录同步完成，但未找到可匹配的目标版本".into();
                tx.execute(
                    "UPDATE auto_jobs SET state=? WHERE id=?",
                    params![serde_json::to_string(&job).map_err(db)?, id],
                )
                .map_err(db)?;
                return Ok(false);
            }

            let mut by_line: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
            for t in raw_targets {
                by_line
                    .entry((t.mc_version, t.loader))
                    .or_default()
                    .push(t.loader_version);
            }
            let mut lines: Vec<((String, String), Vec<String>)> = by_line.into_iter().collect();
            lines.sort_by(|((mc_a, l_a), _), ((mc_b, l_b), _)| {
                compare_mc_desc(mc_a, mc_b)
                    .then_with(|| loader_order(l_a).cmp(&loader_order(l_b)))
                    .then_with(|| l_a.cmp(l_b))
            });
            let mut ordered_targets = Vec::new();
            for ((mc, loader), mut builds) in lines {
                order_builds(&mut builds);
                for b in builds {
                    ordered_targets.push(Target {
                        mc_version: mc.clone(),
                        loader: loader.clone(),
                        loader_version: b,
                    });
                }
            }
            let excluded_nonstandard = total.saturating_sub(ordered_targets.len());
            job.set_resolved_counts(total, excluded_nonstandard);
            job.status = "queued".into();
            job.summary = "前置目录同步完成，已排队等待自动匹配".into();
            let entries: Vec<QueuedEntry> = ordered_targets
                .into_iter()
                .map(QueuedEntry::Target)
                .collect();
            tx.execute(
                "UPDATE auto_jobs SET state=?, builds=? WHERE id=? AND json_extract(state,'$.status')='waiting_for_sync'",
                params![
                    serde_json::to_string(&job).map_err(db)?,
                    serde_json::to_string(&entries).map_err(db)?,
                    id
                ],
            )
            .map_err(db)?;
            Ok(true)
        })
        .await
    }

    pub(super) async fn fail_waiting_for_sync(
        &self,
        id: String,
        status: &'static str,
        summary: String,
    ) -> Result<()> {
        self.with(move |tx| {
            let mut job = load(tx, &id)?;
            if job.status != "waiting_for_sync" {
                return Ok(());
            }
            job.status = status.into();
            job.summary = summary;
            tx.execute(
                "UPDATE auto_jobs SET state=? WHERE id=? AND json_extract(state,'$.status')='waiting_for_sync'",
                params![serde_json::to_string(&job).map_err(db)?, id],
            )
            .map_err(db)?;
            Ok(())
        })
        .await
    }

    pub(super) async fn active_job(&self) -> Result<Option<(Job, Vec<Target>)>> {
        self.with(|tx| {
            let raw: Option<(String, String)> = tx
                .query_row(ACTIVE, [], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()
                .map_err(db)?;
            raw.map(|(j, b)| {
                let job: Job = serde_json::from_str(&j).map_err(db)?;
                let entries: Vec<QueuedEntry> = serde_json::from_str(&b).map_err(db)?;
                let fallback_mc = job.request.mc_version.clone().unwrap_or_default();
                let fallback_loader = job.request.loader.clone().unwrap_or_default();
                let targets = entries
                    .into_iter()
                    .map(|entry| match entry {
                        QueuedEntry::Target(t) => t,
                        QueuedEntry::LegacyBuild(build) => Target {
                            mc_version: fallback_mc.clone(),
                            loader: fallback_loader.clone(),
                            loader_version: build,
                        },
                    })
                    .collect();
                Ok((job, targets))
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
            let raw: Option<String> = tx
                .query_row("SELECT state FROM auto_jobs WHERE id=?", [&id], |r| r.get(0))
                .optional()
                .map_err(db)?;
            let job = serde_json::from_str(
                &raw.ok_or_else(|| failure(StatusCode::NOT_FOUND, "auto_match_not_found"))?,
            )
            .map_err(db)?;
            let count = tx
                .query_row("SELECT COUNT(*) FROM auto_runs WHERE job_id=?", [&id], |r| {
                    r.get(0)
                })
                .map_err(db)?;
            let mut q = tx
                .prepare("SELECT runs.data FROM auto_runs JOIN runs ON runs.id=auto_runs.run_id WHERE job_id=? ORDER BY auto_runs.rowid DESC LIMIT ? OFFSET ?")
                .map_err(db)?;
            let mut runs = vec![];
            for raw in q
                .query_map(params![id, limit, offset], |r| r.get::<_, String>(0))
                .map_err(db)?
            {
                runs.push(serde_json::from_str(&raw.map_err(db)?).map_err(db)?);
            }
            Ok((job, runs, count))
        })
        .await
    }
}
