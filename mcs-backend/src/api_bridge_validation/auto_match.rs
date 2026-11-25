//! Durable exact-build and directory matching. No network request or JVM is owned by the HTTP handler.
use super::*;
use axum::extract::{Path, Query};
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub mc_version: String,
    pub loader: String,
    pub loader_version: Option<String>,
    // None only for journals written before stop-on-unmatched existed.
    pub stop_on_unmatched: Option<bool>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Pin {
    id: String,
    sha256: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Job {
    pub id: String,
    #[serde(flatten)]
    request: Request,
    pub(super) status: String,
    stop_reason: Option<String>,
    stopped_version: Option<String>,
    total: usize,
    processed: usize,
    #[serde(default)]
    excluded_nonstandard: usize,
    #[serde(default)]
    pub(super) off_catalog: bool,
    matched: usize,
    skipped: usize,
    current_target: Option<String>,
    pub(super) current_run_id: Option<String>,
    pub(super) summary: String,
    // Keep the first two recommendations fixed across restart, inventory churn or deletion.
    plan: Vec<Pin>,
    next: usize,
}
impl Job {
    pub(super) fn new(request: Request, total: usize, excluded_nonstandard: usize) -> Self {
        Self {
            id: crate::operation_id("bridge-auto-match"),
            request,
            status: "queued".into(),
            stop_reason: None,
            stopped_version: None,
            total,
            processed: excluded_nonstandard,
            excluded_nonstandard,
            off_catalog: false,
            matched: 0,
            skipped: excluded_nonstandard,
            current_target: None,
            current_run_id: None,
            summary: "Queued".into(),
            plan: vec![],
            next: 0,
        }
    }
    fn advance(&mut self) {
        self.processed += 1;
        self.current_target = None;
        self.current_run_id = None;
        self.plan.clear();
        self.next = 0;
    }
}
// All supported loaders use dotted decimal releases. Whitelisting their stable form also
// excludes rc, snapshots and unknown qualifiers (not only the most common beta labels).
pub(super) fn order_builds(builds: &mut Vec<String>) {
    builds.retain(|s| {
        valid_build(s)
            && s.split('.')
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    });
    fn key(s: &str) -> impl Iterator<Item = (usize, &str)> {
        s.split('.').map(|p| {
            let p = p.trim_start_matches('0');
            (p.len(), p)
        })
    }
    builds.sort_by(|a, b| key(b).cmp(key(a)).then_with(|| a.cmp(b)));
}
pub(super) async fn start(
    State(s): State<Arc<Lab>>,
    Json(mut req): Json<Request>,
) -> Result<(StatusCode, Json<Job>), Error> {
    validate_line(&req.loader, &req.mc_version)?;
    if req
        .loader_version
        .as_deref()
        .is_some_and(|v| !valid_build(v))
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "invalid_validation_selection",
        ));
    }
    req.stop_on_unmatched.get_or_insert(true);
    let job = tokio::spawn(async move {
        let allow_explicit_trial = if let Some(build) = &req.loader_version {
            let target = Target { mc_version: req.mc_version.clone(), loader: req.loader.clone(), loader_version: build.clone() };
            s.ranked_candidates(&target).await?.iter().any(|(c, _)| c.manifest.wildcard_trial())
        } else { false };
        let catalog_filter = if req.loader_version.is_none() {
            let versions_svc = s.app.server_versions();
            (versions_svc.feature_flags().await.use_local_catalog
                && versions_svc.metadata().active_generation().is_ok())
                .then_some(versions_svc)
        } else {
            None
        };
        let job = s.journal.enqueue_filtered(req, allow_explicit_trial, catalog_filter).await?;
        wake(s);
        Ok::<_, Error>(job)
    })
    .await
    .map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE, "auto_match_unavailable"))??;
    Ok((StatusCode::ACCEPTED, Json(job)))
}
#[derive(Deserialize)]
pub(super) struct Page {
    offset: Option<u32>,
    limit: Option<u32>,
}
pub(super) async fn detail(
    State(s): State<Arc<Lab>>,
    Path(id): Path<String>,
    Query(page): Query<Page>,
) -> Result<Json<Value>, Error> {
    let (job, runs, total_runs) = s
        .journal
        .job_detail(
            id,
            page.offset.unwrap_or(0),
            page.limit.unwrap_or(32).clamp(1, 32),
        )
        .await?;
    Ok(Json(json!({"job":job,"runs":runs,"total_runs":total_runs})))
}
pub(super) async fn cancel(
    State(s): State<Arc<Lab>>,
    Path(id): Path<String>,
) -> Result<Json<Job>, Error> {
    s.journal.cancel_job(id).await.map(Json)
}
pub(super) fn wake(s: Arc<Lab>) {
    tokio::spawn(async move {
        // Avoid reserving the validation slot at every startup with an empty queue. Re-read
        // under the shared semaphore: startup and the first POST may wake at the same time.
        match s.journal.active_job().await {
            Ok(None) => return,
            Err(e) => {
                tracing::error!(?e, "could not recover auto-match jobs");
                return;
            }
            _ => (),
        }
        let Ok(_slot) = s.active.acquire().await else {
            return;
        };
        match s.journal.active_job().await {
            Ok(Some((mut job, builds))) => {
                if let Err(e) = drive(&s, &mut job, &builds).await {
                    let reason = e.1 .0["message"]
                        .as_str()
                        .unwrap_or("Auto-match worker failed")
                        .to_owned();
                    if let Err(e) = s.journal.finish_stopped_worker(job.id, reason).await {
                        tracing::error!(?e, "could not checkpoint stopped auto-match job");
                    }
                }
            }
            Err(e) => tracing::error!(?e, "could not read auto-match job"),
            _ => (),
        }
    });
}
async fn drive(s: &Lab, job: &mut Job, builds: &[String]) -> Result<(), Error> {
    job.status = "running".into();
    'targets: while let Some(build) = builds.get(job.processed - job.excluded_nonstandard) {
        let target = Target {
            loader: job.request.loader.clone(),
            mc_version: job.request.mc_version.clone(),
            loader_version: build.clone(),
        };
        if job.current_target.is_none() {
            let ranked = s.ranked_candidates(&target).await?;
            if job.request.loader_version.is_none() && ranked.iter().any(|(_, verified)| *verified)
            {
                job.skipped += 1;
                job.advance();
                s.journal.checkpoint(job).await?;
                continue;
            }
            job.current_target = Some(build.clone());
            job.plan = ranked
                .into_iter()
                .filter(|(c, _)| !job.off_catalog || c.manifest.wildcard_trial())
                .take(2)
                .map(|(c, _)| Pin {
                    id: c.manifest.artifact_id,
                    sha256: c.manifest.sha256,
                })
                .collect();
            job.summary = format!("Matching {build} ({} candidates)", job.plan.len());
            s.journal.checkpoint(job).await?;
        }
        let mut matched = false;
        while let Some(pin) = job.plan.get(job.next) {
            let prior = match &job.current_run_id {
                Some(id) => Some(s.journal.job_run(id.clone()).await?),
                None => None,
            };
            let result = if let Some(run) = prior.filter(|r| r.status != "interrupted") {
                run
            } else {
                let candidate = s
                    .ranked_candidates(&target)
                    .await?
                    .into_iter()
                    .map(|(candidate, _)| candidate)
                    .find(|c| c.manifest.artifact_id == pin.id && c.manifest.sha256 == pin.sha256);
                let Some(candidate) = candidate else {
                    job.current_run_id = None;
                    job.next += 1;
                    s.journal.checkpoint(job).await?;
                    continue;
                };
                let run = new_run(target.clone(), &candidate);
                job.current_run_id = Some(run.id.clone());
                if let Err(e) = s.journal.start(run.clone(), Some(job.clone()), job.off_catalog && candidate.manifest.wildcard_trial()).await {
                    if e.1 .0["error"] == "unknown_validation_target"
                        && job.request.loader_version.is_none()
                    {
                        // The upstream catalog withdrew this release after the directory was queued.
                        job.skipped += 1;
                        job.advance();
                        s.journal.checkpoint(job).await?;
                        continue 'targets;
                    }
                    return Err(e);
                }
                run_observed(s, run, candidate).await?
            };
            if result.fully_verified() {
                matched = true;
                job.matched += 1;
                break;
            }
            job.next += 1;
            job.current_run_id = None;
            s.journal.checkpoint(job).await?;
        }
        job.advance();
        if !matched
            && job.request.loader_version.is_none()
            && job.request.stop_on_unmatched == Some(true)
        {
            job.status = "stopped".into();
            job.stop_reason = Some("unmatched".into());
            job.stopped_version = Some(build.clone());
            job.summary = format!("Stopped at {build}: no verified candidate match");
            return s.journal.checkpoint(job).await;
        }
        s.journal.checkpoint(job).await?;
    }
    job.status = "completed".into();
    job.summary = format!(
        "Finished {} targets: {} matched, {} skipped",
        job.processed, job.matched, job.skipped
    );
    s.journal.checkpoint(job).await
}
