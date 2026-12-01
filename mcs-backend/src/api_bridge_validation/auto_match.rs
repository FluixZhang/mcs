//! Durable exact-build, line, MC, and full-MC auto-matching with optional optimistic
//! loader minor-version boundary verification. No network request or JVM is owned by HTTP.
use super::{
    lab_config::{self, SeedCleanupPolicy},
    optimistic::{self, BuildSeries},
    storage, *,
};
use axum::extract::{Path, Query};
use std::collections::HashSet;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default)]
    pub mc_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mc_versions: Option<Vec<String>>,
    #[serde(default)]
    pub loader: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaders: Option<Vec<String>>,
    #[serde(default)]
    pub loader_version: Option<String>,
    // None only for journals written before stop-on-unmatched existed.
    #[serde(default)]
    pub stop_on_unmatched: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optimistic_minor_match: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ultra_optimistic_match: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverify_optimistic: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_catalog_first: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_candidates: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_cleanup_policy: Option<SeedCleanupPolicy>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Pin {
    pub(super) id: String,
    pub(super) sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct StoppedLine {
    pub(super) mc_version: String,
    pub(super) loader: String,
    pub(super) loader_version: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct EffectiveOptions {
    pub(super) optimistic_minor_match: bool,
    #[serde(default)]
    pub(super) ultra_optimistic_match: bool,
    pub(super) stop_on_unmatched: bool,
    pub(super) reverify_optimistic: bool,
    pub(super) sync_catalog_first: bool,
    pub(super) max_candidates: usize,
    pub(super) seed_cleanup_policy: SeedCleanupPolicy,
}

impl Default for EffectiveOptions {
    fn default() -> Self {
        Self {
            optimistic_minor_match: false,
            ultra_optimistic_match: false,
            stop_on_unmatched: false,
            reverify_optimistic: false,
            sync_catalog_first: false,
            max_candidates: 2,
            seed_cleanup_policy: SeedCleanupPolicy::AfterTarget,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct BisectRange {
    pub(super) hi_idx: usize,
    pub(super) lo_idx: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hi_pin: Option<Pin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) lo_pin: Option<Pin>,
    #[serde(default)]
    pub(super) hi_tested: bool,
    #[serde(default)]
    pub(super) lo_tested: bool,
    #[serde(default)]
    pub(super) lo_stepped: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct SeriesCheckpoint {
    pub(super) series_index: usize,
    /// `"high"` | `"low"` | `"fallback"` | `"direct"` | `"bisect"`
    pub(super) stage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) high_pin: Option<Pin>,
    #[serde(default)]
    pub(super) fallback_idx: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) pending_ranges: Vec<BisectRange>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum QueuedEntry {
    Target(Target),
    LegacyBuild(String),
}

fn default_scope() -> String {
    "line".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Job {
    pub id: String,
    #[serde(flatten)]
    pub(super) request: Request,
    #[serde(default = "default_scope")]
    pub(super) scope: String,
    #[serde(default)]
    pub(super) optimistic_minor_match: bool,
    #[serde(default)]
    pub(super) ultra_optimistic_match: bool,
    #[serde(default)]
    pub(super) optimistic_matched: usize,
    #[serde(default)]
    pub(super) current_mc_version: Option<String>,
    #[serde(default)]
    pub(super) current_loader: Option<String>,
    #[serde(default)]
    pub(super) stopped_lines: Vec<StoppedLine>,
    #[serde(default)]
    pub(super) effective_options: EffectiveOptions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sync_job_id: Option<String>,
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
    // Keep the recommended candidates fixed across restart, inventory churn or deletion.
    plan: Vec<Pin>,
    next: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    series_state: Option<SeriesCheckpoint>,
}

impl Job {
    pub(super) fn new(
        mut request: Request,
        scope: String,
        total: usize,
        excluded_nonstandard: usize,
        effective_options: EffectiveOptions,
    ) -> Self {
        // Avoid duplicate flattened JSON keys: `Job` owns canonical `scope`, `optimistic_minor_match`, and `ultra_optimistic_match`.
        request.scope = None;
        request.optimistic_minor_match = None;
        request.ultra_optimistic_match = None;
        Self {
            id: crate::operation_id("bridge-auto-match"),
            request,
            scope,
            optimistic_minor_match: effective_options.optimistic_minor_match,
            ultra_optimistic_match: effective_options.ultra_optimistic_match,
            optimistic_matched: 0,
            current_mc_version: None,
            current_loader: None,
            stopped_lines: vec![],
            effective_options,
            sync_job_id: None,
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
            series_state: None,
        }
    }

    pub(super) fn set_resolved_counts(&mut self, total: usize, excluded_nonstandard: usize) {
        self.total = total;
        self.excluded_nonstandard = excluded_nonstandard;
        self.processed = excluded_nonstandard;
        self.skipped = excluded_nonstandard;
    }

    fn clear_current_probe(&mut self) {
        self.current_target = None;
        self.current_run_id = None;
        self.plan.clear();
        self.next = 0;
    }

    fn advance(&mut self) {
        self.processed += 1;
        self.clear_current_probe();
    }

    fn is_single_line_or_build(&self) -> bool {
        matches!(self.scope.as_str(), "build" | "line")
    }

    fn max_candidates(&self) -> usize {
        self.effective_options.max_candidates.clamp(1, 10)
    }

    fn stop_on_unmatched(&self) -> bool {
        // Preserve legacy restart behavior when older rows lacked `stop_on_unmatched` and `effective_options`.
        self.request
            .stop_on_unmatched
            .unwrap_or(self.effective_options.stop_on_unmatched)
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
    builds.sort_by(|a, b| optimistic::compare_builds_desc(a, b));
}

fn infer_scope(req: &Request) -> Result<String, Error> {
    if let Some(scope) = req.scope.as_deref() {
        return match scope {
            "build" | "line" | "mc" | "all" => Ok(scope.into()),
            _ => Err(failure(
                StatusCode::BAD_REQUEST,
                "invalid_validation_selection",
            )),
        };
    }
    if req.loader_version.is_some() {
        Ok("build".into())
    } else if req.mc_version.is_some() && req.loader.is_some() {
        Ok("line".into())
    } else if req.mc_version.is_some() {
        Ok("mc".into())
    } else {
        Ok("all".into())
    }
}

fn resolve_loaders_for_match(
    scope: &str,
    loader: Option<&str>,
    loaders: Option<&[String]>,
) -> Result<Vec<String>, Error> {
    if loader.is_some() && loaders.is_some() {
        return Err(failure(StatusCode::BAD_REQUEST, "invalid_validation_line"));
    }
    if let Some(l) = loader {
        if !sync_jobs::LOADERS.contains(&l) {
            return Err(failure(StatusCode::BAD_REQUEST, "invalid_validation_line"));
        }
        return Ok(vec![l.to_owned()]);
    }
    if let Some(list) = loaders {
        if list.is_empty() {
            return Err(failure(StatusCode::BAD_REQUEST, "invalid_validation_line"));
        }
        let mut out = Vec::new();
        for l in list {
            if !sync_jobs::LOADERS.contains(&l.as_str()) {
                return Err(failure(StatusCode::BAD_REQUEST, "invalid_validation_line"));
            }
            if !out.contains(l) {
                out.push(l.clone());
            }
        }
        return Ok(out);
    }
    if matches!(scope, "build" | "line") {
        return Err(failure(StatusCode::BAD_REQUEST, "invalid_validation_line"));
    }
    Ok(sync_jobs::LOADERS.iter().map(|&s| s.to_owned()).collect())
}

async fn start_with_sync(
    s: Arc<Lab>,
    req: Request,
    scope: String,
    mc_versions: Vec<String>,
    loaders: Vec<String>,
    mut effective_options: EffectiveOptions,
) -> Result<Job, Error> {
    effective_options.sync_catalog_first = true;
    if s.journal.has_live_job().await? {
        return Err(failure(StatusCode::CONFLICT, "auto_match_in_progress"));
    }
    let sync_mcs = if mc_versions.is_empty() {
        sync_jobs::enumerate_supported_mc_versions(&s).await?
    } else {
        mc_versions.clone()
    };
    if sync_mcs.is_empty() {
        return Err(failure(
            StatusCode::BAD_GATEWAY,
            "validation_catalog_unavailable",
        ));
    }
    let target_loaders: Vec<&'static str> = loaders
        .iter()
        .filter_map(|l| sync_jobs::LOADERS.iter().copied().find(|&c| c == l.as_str()))
        .collect();
    let sync_scope: &'static str = if scope == "all" || sync_mcs.len() > 1 {
        "all"
    } else {
        "single"
    };
    let (sync_job, done_rx) =
        sync_jobs::start_background_sync(s.clone(), sync_mcs, target_loaders, sync_scope)?;

    let job = match s
        .journal
        .enqueue_waiting_for_sync(req, scope, effective_options, sync_job.id.clone())
        .await
    {
        Ok(j) => j,
        Err(err) => {
            let _ = s.cancel_sync(&sync_job.id);
            return Err(err);
        }
    };

    let wait_lab = s.clone();
    let job_id = job.id.clone();
    tokio::spawn(async move {
        match done_rx.await {
            Ok("cancelled") => {
                let _ = wait_lab
                    .journal
                    .fail_waiting_for_sync(
                        job_id,
                        "cancelled",
                        "前置目录同步已取消，自动匹配未启动".into(),
                    )
                    .await;
            }
            Ok("failed") | Err(_) => {
                let _ = wait_lab
                    .journal
                    .fail_waiting_for_sync(
                        job_id,
                        "failed",
                        "前置目录同步失败，自动匹配已终止".into(),
                    )
                    .await;
            }
            Ok(_) => {
                let versions_svc = wait_lab.app.server_versions();
                let catalog_filter = (versions_svc.feature_flags().await.use_local_catalog
                    && versions_svc.metadata().active_generation().is_ok())
                .then_some(versions_svc);
                match wait_lab
                    .journal
                    .activate_after_sync(job_id.clone(), mc_versions, loaders, catalog_filter)
                    .await
                {
                    Ok(true) => wake(wait_lab),
                    Ok(false) => {}
                    Err(err) => {
                        tracing::error!(?err, %job_id, "failed to activate auto-match after sync");
                        let _ = wait_lab
                            .journal
                            .fail_waiting_for_sync(
                                job_id,
                                "failed",
                                "前置同步完成后初始化自动匹配队列失败".into(),
                            )
                            .await;
                    }
                }
            }
        }
    });

    publish_auto_match_task(&s, &job);
    Ok(job)
}

pub(super) async fn start(
    State(s): State<Arc<Lab>>,
    Json(mut req): Json<Request>,
) -> Result<(StatusCode, Json<Job>), Error> {
    let scope = infer_scope(&req)?;

    if scope == "build" {
        if req.loader_version.is_none() || req.mc_version.is_none() || req.loader.is_none() {
            return Err(failure(
                StatusCode::BAD_REQUEST,
                "invalid_validation_selection",
            ));
        }
    } else if req.loader_version.is_some() {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "invalid_validation_selection",
        ));
    }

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

    if let Some(max_c) = req.max_candidates {
        if !(1..=10).contains(&max_c) {
            return Err(failure(
                StatusCode::BAD_REQUEST,
                "invalid_validation_selection",
            ));
        }
    }

    let loaders = resolve_loaders_for_match(&scope, req.loader.as_deref(), req.loaders.as_deref())?;

    let mc_versions: Vec<String> = match scope.as_str() {
        "build" | "line" | "mc" => {
            if let Some(explicit) = &req.mc_versions {
                if explicit.is_empty() {
                    return Err(failure(StatusCode::BAD_REQUEST, "invalid_validation_line"));
                }
                let mut deduped = Vec::new();
                for mc in explicit {
                    validate_mc(mc)?;
                    if !deduped.contains(mc) {
                        deduped.push(mc.clone());
                    }
                }
                deduped
            } else {
                let mc = req
                    .mc_version
                    .as_deref()
                    .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "invalid_validation_line"))?;
                validate_mc(mc)?;
                vec![mc.to_owned()]
            }
        }
        "all" => {
            if let Some(explicit) = &req.mc_versions {
                if explicit.is_empty() {
                    return Err(failure(StatusCode::BAD_REQUEST, "invalid_validation_line"));
                }
                let mut deduped = Vec::new();
                for mc in explicit {
                    validate_mc(mc)?;
                    if !deduped.contains(mc) {
                        deduped.push(mc.clone());
                    }
                }
                deduped
            } else {
                // Empty means all supported MC versions (resolved from local catalog if syncing,
                // or all supported targets currently in the validation journal).
                vec![]
            }
        }
        _ => unreachable!(),
    };

    let lab_cfg = lab_config::load(s.app.config_store().as_ref()).await;
    let ultra_optimistic_match = req
        .ultra_optimistic_match
        .unwrap_or(lab_cfg.ultra_optimistic_match_default);
    let optimistic_minor_match = if ultra_optimistic_match {
        true
    } else {
        req.optimistic_minor_match
            .unwrap_or(lab_cfg.optimistic_minor_match_default)
    };
    let effective_options = EffectiveOptions {
        optimistic_minor_match,
        ultra_optimistic_match,
        stop_on_unmatched: req
            .stop_on_unmatched
            .unwrap_or(lab_cfg.stop_on_unmatched_default),
        reverify_optimistic: req.reverify_optimistic.unwrap_or(false),
        sync_catalog_first: req.sync_catalog_first.unwrap_or(false),
        max_candidates: req
            .max_candidates
            .unwrap_or(lab_cfg.default_max_candidates)
            .clamp(1, 10),
        seed_cleanup_policy: req
            .seed_cleanup_policy
            .unwrap_or(lab_cfg.seed_cleanup_policy),
    };

    req.stop_on_unmatched = Some(effective_options.stop_on_unmatched);

    let job = tokio::spawn(async move {
        if effective_options.sync_catalog_first && scope != "build" {
            return start_with_sync(s, req, scope, mc_versions, loaders, effective_options).await;
        }

        let allow_explicit_trial = if scope == "build" {
            if let (Some(mc), Some(loader), Some(build)) = (
                mc_versions.first(),
                loaders.first(),
                req.loader_version.as_ref(),
            ) {
                let target = Target {
                    mc_version: mc.clone(),
                    loader: loader.clone(),
                    loader_version: build.clone(),
                };
                s.ranked_candidates(&target)
                    .await?
                    .iter()
                    .any(|rc| rc.candidate.manifest.wildcard_trial())
            } else {
                false
            }
        } else {
            false
        };

        let catalog_filter = if scope != "build" {
            let versions_svc = s.app.server_versions();
            (versions_svc.feature_flags().await.use_local_catalog
                && versions_svc.metadata().active_generation().is_ok())
            .then_some(versions_svc)
        } else {
            None
        };

        let fallback_args = (scope != "build").then(|| {
            (
                req.clone(),
                scope.clone(),
                mc_versions.clone(),
                loaders.clone(),
                effective_options.clone(),
            )
        });

        let job = match s
            .journal
            .enqueue_resolved(
                req,
                scope,
                mc_versions,
                loaders,
                effective_options,
                allow_explicit_trial,
                catalog_filter,
            )
            .await
        {
            Ok(job) => job,
            Err(err)
                if err.1 .0["error"] == "unknown_validation_target" =>
            {
                if let Some((fb_req, fb_scope, fb_mcs, fb_loaders, fb_opts)) = fallback_args {
                    return start_with_sync(s, fb_req, fb_scope, fb_mcs, fb_loaders, fb_opts).await;
                }
                return Err(err);
            }
            Err(err) => return Err(err),
        };
        publish_auto_match_task(&s, &job);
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
    Ok(Json(json!({"job": job, "runs": runs, "total_runs": total_runs})))
}

fn publish_auto_match_task(s: &Lab, job: &Job) {
    let cancellable = matches!(
        job.status.as_str(),
        "waiting_for_sync" | "queued" | "running"
    );
    let terminal = matches!(
        job.status.as_str(),
        "completed" | "stopped" | "failed" | "cancelled"
    );
    let progress = if terminal {
        Some(100.0)
    } else if job.total > 0 {
        Some(((job.processed as f64 / job.total as f64) * 100.0).clamp(0.0, 99.0))
    } else {
        None
    };
    let scope_label = match job.scope.as_str() {
        "all" => "全部受支持 MC".to_string(),
        "mc" => format!("MC {}", job.request.mc_version.as_deref().unwrap_or("—")),
        "line" => format!(
            "MC {} {}",
            job.request.mc_version.as_deref().unwrap_or("—"),
            job.request.loader.as_deref().unwrap_or("")
        ),
        "build" => format!(
            "MC {} {} {}",
            job.request.mc_version.as_deref().unwrap_or("—"),
            job.request.loader.as_deref().unwrap_or(""),
            job.request.loader_version.as_deref().unwrap_or("")
        ),
        other => other.to_string(),
    };
    let stage = job
        .current_target
        .clone()
        .unwrap_or_else(|| job.status.clone());
    s.app.system_tasks().upsert(crate::system_tasks::SystemTaskUpdate {
        id: job.id.clone(),
        kind: "bridge_auto_match".into(),
        name: format!("Bridge 自动匹配 · {}", scope_label.trim()),
        status: job.status.clone(),
        stage: stage.clone(),
        progress,
        progress_detail: (job.total > 0).then(|| {
            json!({
                "current": job.processed,
                "total": job.total,
                "unit": "entries",
            })
        }),
        result: terminal.then(|| {
            json!({
                "scope": job.scope,
                "total": job.total,
                "processed": job.processed,
                "matched": job.matched,
                "optimistic_matched": job.optimistic_matched,
                "skipped": job.skipped,
                "stop_reason": job.stop_reason,
                "summary": job.summary,
            })
        }),
        error: (job.status == "failed").then(|| job.summary.clone()),
        cancel_url: cancellable
            .then(|| format!("/api/admin/bridge-validation/auto-match/{}/cancel", job.id)),
        cancel_method: cancellable.then(|| "POST".into()),
        mc_version: job.current_mc_version.clone().or_else(|| job.request.mc_version.clone()),
        loader: job.current_loader.clone().or_else(|| job.request.loader.clone()),
        loader_version: job.request.loader_version.clone(),
        depends_on: job.sync_job_id.clone().into_iter().collect(),
        waiting_reason: matches!(
            job.status.as_str(),
            "waiting_for_sync" | "waiting_for_prerequisite"
        )
        .then(|| {
            if !job.summary.trim().is_empty() {
                job.summary.clone()
            } else {
                "等待前置目录同步完成".into()
            }
        }),
        append_log: Some(crate::system_tasks::SystemTaskLog {
            stage,
            level: if job.status == "failed" { "error" } else if job.status == "stopped" { "warn" } else { "info" }.into(),
            message: job.summary.clone(),
        }),
        ..Default::default()
    });
}

async fn checkpoint_job(s: &Lab, job: &Job) -> Result<(), Error> {
    let res = s.journal.checkpoint(job).await;
    if res.is_ok() {
        publish_auto_match_task(s, job);
    }
    res
}

pub(super) async fn cancel(
    State(s): State<Arc<Lab>>,
    Path(id): Path<String>,
) -> Result<Json<Job>, Error> {
    let job = s.journal.cancel_job(id).await?;
    publish_auto_match_task(&s, &job);
    Ok(Json(job))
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
            Ok(Some((mut job, targets))) => {
                publish_auto_match_task(&s, &job);
                if let Err(e) = drive(&s, &mut job, &targets).await {
                    let reason = e.1 .0["message"]
                        .as_str()
                        .unwrap_or("Auto-match worker failed")
                        .to_owned();
                    let job_id = job.id.clone();
                    if let Err(e) = s.journal.finish_stopped_worker(job_id.clone(), reason).await {
                        tracing::error!(?e, "could not checkpoint stopped auto-match job");
                    } else if let Ok((final_job, _, _)) = s.journal.job_detail(job_id, 0, 1).await {
                        publish_auto_match_task(&s, &final_job);
                    }
                }
            }
            Err(e) => tracing::error!(?e, "could not read auto-match job"),
            _ => (),
        }
    });
}

enum ProbeOutcome {
    Matched(Pin),
    Unmatched,
    Withdrawn,
}

async fn verify_target_direct(
    s: &Lab,
    job: &mut Job,
    target: &Target,
    preferred_pin: Option<&Pin>,
    used_seeds: &mut Vec<Target>,
) -> Result<ProbeOutcome, Error> {
    let max_candidates = job.max_candidates();
    let target_changed = job.current_target.as_deref() != Some(target.loader_version.as_str())
        || job
            .current_mc_version
            .as_deref()
            .is_some_and(|mc| mc != target.mc_version)
        || job
            .current_loader
            .as_deref()
            .is_some_and(|l| l != target.loader);
    if target_changed {
        let mut ranked = s.ranked_candidates(target).await?;
        if job.ultra_optimistic_match {
            // In ultra-optimistic mode, always prefer the newest bridge_version JAR first
            // rather than reusing an older already-verified artifact.
            ranked.sort_by(|a, b| {
                crate::bridge::artifact::compare_bridge_versions(
                    &b.candidate.manifest.bridge_version,
                    &a.candidate.manifest.bridge_version,
                )
            });
        }
        let mut pins: Vec<Pin> = ranked
            .into_iter()
            .filter(|rc| !job.off_catalog || rc.candidate.manifest.wildcard_trial())
            .map(|rc| Pin {
                id: rc.candidate.manifest.artifact_id,
                sha256: rc.candidate.manifest.sha256,
            })
            .collect();
        if let Some(pref) = preferred_pin {
            if let Some(pos) = pins.iter().position(|p| p == pref) {
                let item = pins.remove(pos);
                pins.insert(0, item);
            }
        }
        pins.truncate(max_candidates);

        job.current_mc_version = Some(target.mc_version.clone());
        job.current_loader = Some(target.loader.clone());
        job.current_target = Some(target.loader_version.clone());
        job.plan = pins;
        job.next = 0;
        job.summary = format!(
            "Matching {} / {} {} ({} candidates)",
            target.mc_version,
            target.loader,
            target.loader_version,
            job.plan.len()
        );
        checkpoint_job(s, job).await?;
    } else {
        if job.current_mc_version.is_none() {
            job.current_mc_version = Some(target.mc_version.clone());
        }
        if job.current_loader.is_none() {
            job.current_loader = Some(target.loader.clone());
        }
    }

    let mut matched_pin: Option<Pin> = None;
    let mut probed_seed = false;

    while let Some(pin) = job.plan.get(job.next).cloned() {
        let prior = match &job.current_run_id {
            Some(id) => Some(s.journal.job_run(id.clone()).await?),
            None => None,
        };
        let result = if let Some(run) = prior.filter(|r| r.status != "interrupted") {
            run
        } else {
            let candidate = s
                .ranked_candidates(target)
                .await?
                .into_iter()
                .map(|rc| rc.candidate)
                .find(|c| c.manifest.artifact_id == pin.id && c.manifest.sha256 == pin.sha256);
            let Some(candidate) = candidate else {
                job.current_run_id = None;
                job.next += 1;
                checkpoint_job(s, job).await?;
                continue;
            };
            let run = new_run(target.clone(), &candidate);
            job.current_run_id = Some(run.id.clone());
            if let Err(e) = s
                .journal
                .start(
                    run.clone(),
                    Some(job.clone()),
                    job.off_catalog && candidate.manifest.wildcard_trial(),
                )
                .await
            {
                if e.1 .0["error"] == "unknown_validation_target" && job.scope != "build" {
                    // The upstream catalog withdrew this release after the job was queued.
                    return Ok(ProbeOutcome::Withdrawn);
                }
                return Err(e);
            }
            probed_seed = true;
            publish_verify_task(s, &run, Some(&job.id));
            run_observed(s, run, candidate, Some(&job.id)).await?
        };
        if result.fully_verified() {
            if job.ultra_optimistic_match {
                let _ = s
                    .remove_other_passed_evidence(&pin.id, &pin.sha256, target)
                    .await;
            }
            matched_pin = Some(pin);
            break;
        }
        job.next += 1;
        job.current_run_id = None;
        checkpoint_job(s, job).await?;
    }

    if probed_seed {
        match job.effective_options.seed_cleanup_policy {
            SeedCleanupPolicy::AfterTarget => {
                storage::cleanup_seed_after_target(&s.app, target).await;
            }
            SeedCleanupPolicy::AfterJob => {
                if !used_seeds.contains(target) {
                    used_seeds.push(target.clone());
                }
            }
            SeedCleanupPolicy::Retain => {}
        }
    }

    match matched_pin {
        Some(pin) => Ok(ProbeOutcome::Matched(pin)),
        None => Ok(ProbeOutcome::Unmatched),
    }
}

struct LineSeries {
    mc_version: String,
    loader: String,
    series: BuildSeries,
}

async fn already_direct_verified_for_job(
    s: &Lab,
    job: &Job,
    target: &Target,
) -> Result<Option<Pin>, Error> {
    if !job.ultra_optimistic_match {
        return Ok(s
            .direct_verified_artifact(target)
            .await?
            .map(|(id, sha256)| Pin { id, sha256 }));
    }
    let mut ranked = s.ranked_candidates(target).await?;
    ranked.retain(|rc| !job.off_catalog || rc.candidate.manifest.wildcard_trial());
    if ranked.is_empty() {
        return Ok(None);
    }
    ranked.sort_by(|a, b| {
        crate::bridge::artifact::compare_bridge_versions(
            &b.candidate.manifest.bridge_version,
            &a.candidate.manifest.bridge_version,
        )
    });
    let newest_version = ranked[0].candidate.manifest.bridge_version.clone();
    for rc in ranked {
        if crate::bridge::artifact::compare_bridge_versions(
            &rc.candidate.manifest.bridge_version,
            &newest_version,
        ) != std::cmp::Ordering::Equal
        {
            break;
        }
        if rc.verified {
            return Ok(Some(Pin {
                id: rc.candidate.manifest.artifact_id,
                sha256: rc.candidate.manifest.sha256,
            }));
        }
    }
    Ok(None)
}

fn build_line_series(targets: &[Target], ultra_optimistic: bool) -> Vec<LineSeries> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < targets.len() {
        let mc = &targets[i].mc_version;
        let loader = &targets[i].loader;
        let mut line_builds = Vec::new();
        while i < targets.len() && &targets[i].mc_version == mc && &targets[i].loader == loader {
            line_builds.push(targets[i].loader_version.clone());
            i += 1;
        }
        if ultra_optimistic {
            if !line_builds.is_empty() {
                out.push(LineSeries {
                    mc_version: mc.clone(),
                    loader: loader.clone(),
                    series: BuildSeries {
                        key: Some("__all__".into()),
                        builds: line_builds,
                    },
                });
            }
        } else {
            for series in optimistic::group_into_series(&line_builds) {
                out.push(LineSeries {
                    mc_version: mc.clone(),
                    loader: loader.clone(),
                    series,
                });
            }
        }
    }
    out
}

async fn finish_seed_cleanup(s: &Lab, job: &Job, used_seeds: Vec<Target>) {
    match job.effective_options.seed_cleanup_policy {
        SeedCleanupPolicy::AfterJob => {
            storage::cleanup_seeds_batch(&s.app, used_seeds).await;
        }
        SeedCleanupPolicy::Retain => {
            let cfg = lab_config::load(s.app.config_store().as_ref()).await;
            storage::enforce_seed_retention_cap(&s.app, cfg.max_retained_seeds).await;
        }
        SeedCleanupPolicy::AfterTarget => {}
    }
}

async fn drive(s: &Lab, job: &mut Job, targets: &[Target]) -> Result<(), Error> {
    job.status = "running".into();
    let mut used_seeds: Vec<Target> = Vec::new();

    let result = if (job.optimistic_minor_match || job.ultra_optimistic_match) && job.scope != "build" {
        drive_optimistic(s, job, targets, &mut used_seeds).await
    } else {
        drive_linear(s, job, targets, &mut used_seeds).await
    };

    finish_seed_cleanup(s, job, used_seeds).await;
    result
}

async fn drive_linear(
    s: &Lab,
    job: &mut Job,
    targets: &[Target],
    used_seeds: &mut Vec<Target>,
) -> Result<(), Error> {
    let mut stopped_keys: HashSet<(String, String)> = job
        .stopped_lines
        .iter()
        .map(|sl| (sl.mc_version.clone(), sl.loader.clone()))
        .collect();
    let reverify_optimistic = job.effective_options.reverify_optimistic;

    while let Some(target) = targets.get(job.processed.saturating_sub(job.excluded_nonstandard)) {
        if stopped_keys.contains(&(target.mc_version.clone(), target.loader.clone())) {
            job.skipped += 1;
            job.advance();
            checkpoint_job(s, job).await?;
            continue;
        }
        if job.current_target.is_none() && job.scope != "build" {
            let ranked = s.ranked_candidates(target).await?;
            let already_covered = ranked
                .iter()
                .any(|rc| rc.verified || (!reverify_optimistic && rc.optimistic_verified));
            if already_covered {
                job.skipped += 1;
                job.advance();
                checkpoint_job(s, job).await?;
                continue;
            }
        }

        match verify_target_direct(s, job, target, None, used_seeds).await? {
            ProbeOutcome::Matched(_) => {
                job.matched += 1;
                job.advance();
                checkpoint_job(s, job).await?;
            }
            ProbeOutcome::Withdrawn => {
                job.skipped += 1;
                job.advance();
                checkpoint_job(s, job).await?;
            }
            ProbeOutcome::Unmatched => {
                job.advance();
                if job.scope != "build" && job.stop_on_unmatched() {
                    if job.is_single_line_or_build() {
                        job.status = "stopped".into();
                        job.stop_reason = Some("unmatched".into());
                        job.stopped_version = Some(target.loader_version.clone());
                        job.current_mc_version = None;
                        job.current_loader = None;
                        job.summary = format!(
                            "Stopped at {}: no verified candidate match",
                            target.loader_version
                        );
                        return checkpoint_job(s, job).await;
                    } else {
                        stopped_keys.insert((target.mc_version.clone(), target.loader.clone()));
                        job.stopped_lines.push(StoppedLine {
                            mc_version: target.mc_version.clone(),
                            loader: target.loader.clone(),
                            loader_version: target.loader_version.clone(),
                        });
                    }
                }
                checkpoint_job(s, job).await?;
            }
        }
    }

    job.current_mc_version = None;
    job.current_loader = None;
    job.clear_current_probe();
    job.status = "completed".into();
    job.summary = format!(
        "Finished {} targets: {} matched, {} optimistic, {} skipped",
        job.processed, job.matched, job.optimistic_matched, job.skipped
    );
    checkpoint_job(s, job).await
}

async fn drive_optimistic(
    s: &Lab,
    job: &mut Job,
    targets: &[Target],
    used_seeds: &mut Vec<Target>,
) -> Result<(), Error> {
    let all_series = build_line_series(targets, job.ultra_optimistic_match);
    let mut stopped_keys: HashSet<(String, String)> = job
        .stopped_lines
        .iter()
        .map(|sl| (sl.mc_version.clone(), sl.loader.clone()))
        .collect();
    let reverify_optimistic = job.effective_options.reverify_optimistic;

    if job.series_state.is_none() {
        job.series_state = Some(SeriesCheckpoint {
            series_index: 0,
            stage: "high".into(),
            high_pin: None,
            fallback_idx: 0,
            pending_ranges: vec![],
        });
    }

    loop {
        let cp = job.series_state.clone().unwrap();
        let Some(ls) = all_series.get(cp.series_index) else {
            break;
        };

        // Skip remaining series of a stopped (mc, loader) line in multi-line jobs.
        if stopped_keys.contains(&(ls.mc_version.clone(), ls.loader.clone())) {
            let count = ls.series.builds.len();
            job.skipped += count;
            job.processed += count;
            job.clear_current_probe();
            job.series_state = Some(SeriesCheckpoint {
                series_index: cp.series_index + 1,
                stage: "high".into(),
                high_pin: None,
                fallback_idx: 0,
                pending_ranges: vec![],
            });
            checkpoint_job(s, job).await?;
            continue;
        }

        // Case A: Series has <= 2 builds or is a singleton (non-optimistic) -> verify each directly.
        if !ls.series.can_use_optimistic_boundaries() {
            let Some(build) = ls.series.builds.get(cp.fallback_idx) else {
                job.series_state = Some(SeriesCheckpoint {
                    series_index: cp.series_index + 1,
                    stage: "high".into(),
                    high_pin: None,
                    fallback_idx: 0,
                    pending_ranges: vec![],
                });
                checkpoint_job(s, job).await?;
                continue;
            };
            let target = Target {
                mc_version: ls.mc_version.clone(),
                loader: ls.loader.clone(),
                loader_version: build.clone(),
            };
            if job.current_target.is_none() {
                let already_covered = if job.ultra_optimistic_match {
                    already_direct_verified_for_job(s, job, &target)
                        .await?
                        .is_some()
                } else {
                    let ranked = s.ranked_candidates(&target).await?;
                    ranked
                        .iter()
                        .any(|rc| rc.verified || (!reverify_optimistic && rc.optimistic_verified))
                };
                if already_covered {
                    job.skipped += 1;
                    job.advance();
                    job.series_state = Some(SeriesCheckpoint {
                        series_index: cp.series_index,
                        stage: "direct".into(),
                        high_pin: None,
                        fallback_idx: cp.fallback_idx + 1,
                        pending_ranges: vec![],
                    });
                    checkpoint_job(s, job).await?;
                    continue;
                }
            }
            match verify_target_direct(s, job, &target, None, used_seeds).await? {
                ProbeOutcome::Matched(_) => {
                    job.matched += 1;
                    job.advance();
                    job.series_state = Some(SeriesCheckpoint {
                        series_index: cp.series_index,
                        stage: "direct".into(),
                        high_pin: None,
                        fallback_idx: cp.fallback_idx + 1,
                        pending_ranges: vec![],
                    });
                    checkpoint_job(s, job).await?;
                }
                ProbeOutcome::Withdrawn => {
                    job.skipped += 1;
                    job.advance();
                    job.series_state = Some(SeriesCheckpoint {
                        series_index: cp.series_index,
                        stage: "direct".into(),
                        high_pin: None,
                        fallback_idx: cp.fallback_idx + 1,
                        pending_ranges: vec![],
                    });
                    checkpoint_job(s, job).await?;
                }
                ProbeOutcome::Unmatched => {
                    job.advance();
                    if job.stop_on_unmatched() {
                        if job.is_single_line_or_build() {
                            return stop_single_line(s, job, &target.loader_version).await;
                        }
                        stopped_keys.insert((ls.mc_version.clone(), ls.loader.clone()));
                        job.stopped_lines.push(StoppedLine {
                            mc_version: ls.mc_version.clone(),
                            loader: ls.loader.clone(),
                            loader_version: target.loader_version.clone(),
                        });
                        // Remaining builds in this series are skipped when line stops.
                        let remaining = ls.series.builds.len().saturating_sub(cp.fallback_idx + 1);
                        job.skipped += remaining;
                        job.processed += remaining;
                        job.series_state = Some(SeriesCheckpoint {
                            series_index: cp.series_index + 1,
                            stage: "high".into(),
                            high_pin: None,
                            fallback_idx: 0,
                            pending_ranges: vec![],
                        });
                        checkpoint_job(s, job).await?;
                        continue;
                    }
                    job.series_state = Some(SeriesCheckpoint {
                        series_index: cp.series_index,
                        stage: "direct".into(),
                        high_pin: None,
                        fallback_idx: cp.fallback_idx + 1,
                        pending_ranges: vec![],
                    });
                    checkpoint_job(s, job).await?;
                }
            }
            continue;
        }

        // Case B: Series has >= 3 builds and a valid minor-series key -> boundary matching!
        // When `reverify_optimistic` is false, use recursive optimistic bisection so a boundary
        // failure or mismatch still optimistically skips matching sub-ranges instead of degrading
        // to O(N) linear probing.
        if (!reverify_optimistic || job.ultra_optimistic_match) && cp.stage != "fallback" {
            let mut ranges = if cp.stage == "bisect" {
                cp.pending_ranges.clone()
            } else if cp.stage == "low" {
                // Upgrade an in-flight legacy checkpoint cleanly.
                vec![BisectRange {
                    hi_idx: 0,
                    lo_idx: ls.series.builds.len() - 1,
                    hi_pin: cp.high_pin.clone(),
                    lo_pin: None,
                    hi_tested: true,
                    lo_tested: false,
                    lo_stepped: false,
                }]
            } else {
                vec![BisectRange {
                    hi_idx: 0,
                    lo_idx: ls.series.builds.len() - 1,
                    hi_pin: None,
                    lo_pin: None,
                    hi_tested: false,
                    lo_tested: false,
                    lo_stepped: false,
                }]
            };

            let Some(mut range) = ranges.pop() else {
                job.series_state = Some(SeriesCheckpoint {
                    series_index: cp.series_index + 1,
                    stage: "high".into(),
                    high_pin: None,
                    fallback_idx: 0,
                    pending_ranges: vec![],
                });
                checkpoint_job(s, job).await?;
                continue;
            };

            let resolve_idx = |idx: usize| Target {
                mc_version: ls.mc_version.clone(),
                loader: ls.loader.clone(),
                loader_version: ls.series.builds[idx].clone(),
            };

            if !range.hi_tested {
                let hi_target = resolve_idx(range.hi_idx);
                let hi_outcome = if job.current_target.is_none() {
                    if let Some(pin) = already_direct_verified_for_job(s, job, &hi_target).await? {
                        job.skipped += 1;
                        job.advance();
                        ProbeOutcome::Matched(pin)
                    } else {
                        let res = verify_target_direct(s, job, &hi_target, None, used_seeds).await?;
                        match &res {
                            ProbeOutcome::Matched(_) => job.matched += 1,
                            ProbeOutcome::Withdrawn => job.skipped += 1,
                            ProbeOutcome::Unmatched => {}
                        }
                        job.advance();
                        res
                    }
                } else {
                    let res = verify_target_direct(s, job, &hi_target, None, used_seeds).await?;
                    match &res {
                        ProbeOutcome::Matched(_) => job.matched += 1,
                        ProbeOutcome::Withdrawn => job.skipped += 1,
                        ProbeOutcome::Unmatched => {}
                    }
                    job.advance();
                    res
                };

                match hi_outcome {
                    ProbeOutcome::Matched(pin) => {
                        range.hi_tested = true;
                        range.hi_pin = Some(pin);
                        if range.hi_idx < range.lo_idx {
                            ranges.push(range);
                        }
                    }
                    ProbeOutcome::Unmatched if range.hi_idx == 0 && job.stop_on_unmatched() => {
                        if job.is_single_line_or_build() {
                            return stop_single_line(s, job, &hi_target.loader_version).await;
                        }
                        stopped_keys.insert((ls.mc_version.clone(), ls.loader.clone()));
                        job.stopped_lines.push(StoppedLine {
                            mc_version: ls.mc_version.clone(),
                            loader: ls.loader.clone(),
                            loader_version: hi_target.loader_version.clone(),
                        });
                        let remaining = ls.series.builds.len().saturating_sub(1);
                        job.skipped += remaining;
                        job.processed += remaining;
                        job.series_state = Some(SeriesCheckpoint {
                            series_index: cp.series_index + 1,
                            stage: "high".into(),
                            high_pin: None,
                            fallback_idx: 0,
                            pending_ranges: vec![],
                        });
                        checkpoint_job(s, job).await?;
                        continue;
                    }
                    ProbeOutcome::Unmatched | ProbeOutcome::Withdrawn => {
                        // Advance the upper boundary past the failed/withdrawn build so the
                        // remaining sub-range still uses optimistic boundary matching!
                        let next_hi = range.hi_idx + 1;
                        if next_hi < range.lo_idx || (next_hi == range.lo_idx && !range.lo_tested) {
                            ranges.push(BisectRange {
                                hi_idx: next_hi,
                                lo_idx: range.lo_idx,
                                hi_pin: None,
                                lo_pin: range.lo_pin,
                                hi_tested: false,
                                lo_tested: range.lo_tested,
                                lo_stepped: range.lo_stepped,
                            });
                        }
                    }
                }
                job.series_state = Some(SeriesCheckpoint {
                    series_index: cp.series_index,
                    stage: "bisect".into(),
                    high_pin: None,
                    fallback_idx: 0,
                    pending_ranges: ranges,
                });
                checkpoint_job(s, job).await?;
                continue;
            }

            if !range.lo_tested {
                let lo_target = resolve_idx(range.lo_idx);
                let lo_pin = if job.current_target.is_none() {
                    if let Some(pin) = already_direct_verified_for_job(s, job, &lo_target).await? {
                        job.skipped += 1;
                        job.advance();
                        Some(pin)
                    } else {
                        match verify_target_direct(
                            s,
                            job,
                            &lo_target,
                            range.hi_pin.as_ref(),
                            used_seeds,
                        )
                        .await?
                        {
                            ProbeOutcome::Matched(pin) => {
                                job.matched += 1;
                                job.advance();
                                Some(pin)
                            }
                            ProbeOutcome::Withdrawn => {
                                job.skipped += 1;
                                job.advance();
                                None
                            }
                            ProbeOutcome::Unmatched => {
                                job.advance();
                                None
                            }
                        }
                    }
                } else {
                    match verify_target_direct(
                        s,
                        job,
                        &lo_target,
                        range.hi_pin.as_ref(),
                        used_seeds,
                    )
                    .await?
                    {
                        ProbeOutcome::Matched(pin) => {
                            job.matched += 1;
                            job.advance();
                            Some(pin)
                        }
                        ProbeOutcome::Withdrawn => {
                            job.skipped += 1;
                            job.advance();
                            None
                        }
                        ProbeOutcome::Unmatched => {
                            job.advance();
                            None
                        }
                    }
                };
                range.lo_tested = true;
                range.lo_pin = lo_pin;
                ranges.push(range);
                job.series_state = Some(SeriesCheckpoint {
                    series_index: cp.series_index,
                    stage: "bisect".into(),
                    high_pin: None,
                    fallback_idx: 0,
                    pending_ranges: ranges,
                });
                checkpoint_job(s, job).await?;
                continue;
            }

            // Both `hi_idx` and `lo_idx` are now tested.
            if let (Some(hi_pin), Some(lo_pin)) = (&range.hi_pin, &range.lo_pin) {
                if hi_pin == lo_pin {
                    // Boundaries agree on the exact same (artifact_id, sha256):
                    // propagate optimistic compatibility to eligible intermediates.
                    let mut to_associate = Vec::new();
                    for mid_idx in (range.hi_idx + 1)..range.lo_idx {
                        let mid_target = resolve_idx(mid_idx);
                        if optimistic::is_known_bad_optimistic_target(
                            &mid_target.mc_version,
                            &mid_target.loader,
                            &mid_target.loader_version,
                        ) {
                            job.skipped += 1;
                            job.processed += 1;
                            continue;
                        }
                        if job.ultra_optimistic_match {
                            // Ultra-optimistic mode: pass all eligible intermediates to
                            // `replace_passed_with_optimistic_evidence`, which replaces ONLY
                            // builds that already have a prior passed association (excluding
                            // unverified builds and failed builds).
                            to_associate.push(mid_target);
                        } else {
                            let has_direct_any =
                                s.direct_verified_artifact(&mid_target).await?.is_some();
                            let has_direct_this = s
                                .has_direct_evidence(&hi_pin.id, &hi_pin.sha256, &mid_target)
                                .await?;
                            if has_direct_any || has_direct_this {
                                job.skipped += 1;
                                job.processed += 1;
                            } else {
                                to_associate.push(mid_target);
                            }
                        }
                    }
                    if !to_associate.is_empty() {
                        let recorded = if job.ultra_optimistic_match {
                            s.replace_passed_with_optimistic_evidence(
                                &hi_pin.id,
                                &hi_pin.sha256,
                                &to_associate,
                                &ls.series.builds[range.lo_idx],
                                &ls.series.builds[range.hi_idx],
                            )
                            .await?
                        } else {
                            s.record_optimistic_evidence(
                                &hi_pin.id,
                                &hi_pin.sha256,
                                &to_associate,
                                &ls.series.builds[range.lo_idx],
                                &ls.series.builds[range.hi_idx],
                            )
                            .await?
                        };
                        job.optimistic_matched += recorded;
                        if job.ultra_optimistic_match {
                            job.skipped += to_associate.len().saturating_sub(recorded);
                        }
                        job.processed += to_associate.len();
                    }
                    job.series_state = Some(SeriesCheckpoint {
                        series_index: cp.series_index,
                        stage: "bisect".into(),
                        high_pin: None,
                        fallback_idx: 0,
                        pending_ranges: ranges,
                    });
                    checkpoint_job(s, job).await?;
                    continue;
                }
            }

            // Boundaries disagree or `lo_idx` failed: if no intermediates remain, finish this range.
            if range.lo_idx <= range.hi_idx + 1 {
                job.series_state = Some(SeriesCheckpoint {
                    series_index: cp.series_index,
                    stage: "bisect".into(),
                    high_pin: None,
                    fallback_idx: 0,
                    pending_ranges: ranges,
                });
                checkpoint_job(s, job).await?;
                continue;
            }

            // If the lowest build failed (e.g. a single broken early build like 49.0.3),
            // try the immediately newer build (`lo_idx - 1`) once before bisecting: if it
            // matches `hi_pin`, the entire remaining interval is optimistically skipped in 1 probe.
            if range.hi_pin.is_some()
                && range.lo_pin.is_none()
                && !range.lo_stepped
                && range.lo_idx > range.hi_idx + 2
            {
                ranges.push(BisectRange {
                    hi_idx: range.hi_idx,
                    lo_idx: range.lo_idx - 1,
                    hi_pin: range.hi_pin,
                    lo_pin: None,
                    hi_tested: true,
                    lo_tested: false,
                    lo_stepped: true,
                });
                job.series_state = Some(SeriesCheckpoint {
                    series_index: cp.series_index,
                    stage: "bisect".into(),
                    high_pin: None,
                    fallback_idx: 0,
                    pending_ranges: ranges,
                });
                checkpoint_job(s, job).await?;
                continue;
            }

            // Bisect at midpoint so matching halves still get optimistic skipping!
            let mid_idx = range.hi_idx + (range.lo_idx - range.hi_idx) / 2;
            let mid_target = resolve_idx(mid_idx);
            let mid_outcome = if job.current_target.is_none() {
                if let Some(pin) = already_direct_verified_for_job(s, job, &mid_target).await? {
                    job.skipped += 1;
                    job.advance();
                    ProbeOutcome::Matched(pin)
                } else {
                    let res = verify_target_direct(
                        s,
                        job,
                        &mid_target,
                        range.hi_pin.as_ref(),
                        used_seeds,
                    )
                    .await?;
                    match &res {
                        ProbeOutcome::Matched(_) => job.matched += 1,
                        ProbeOutcome::Withdrawn => job.skipped += 1,
                        ProbeOutcome::Unmatched => {}
                    }
                    job.advance();
                    res
                }
            } else {
                let res = verify_target_direct(
                    s,
                    job,
                    &mid_target,
                    range.hi_pin.as_ref(),
                    used_seeds,
                )
                .await?;
                match &res {
                    ProbeOutcome::Matched(_) => job.matched += 1,
                    ProbeOutcome::Withdrawn => job.skipped += 1,
                    ProbeOutcome::Unmatched => {}
                }
                job.advance();
                res
            };

            let mid_pin = match mid_outcome {
                ProbeOutcome::Matched(pin) => Some(pin),
                ProbeOutcome::Withdrawn | ProbeOutcome::Unmatched => None,
            };

            // Push lower half first (LIFO stack -> upper/newer half is resolved first).
            if mid_idx + 1 < range.lo_idx {
                if mid_pin.is_some() {
                    ranges.push(BisectRange {
                        hi_idx: mid_idx,
                        lo_idx: range.lo_idx,
                        hi_pin: mid_pin.clone(),
                        lo_pin: range.lo_pin.clone(),
                        hi_tested: true,
                        lo_tested: true,
                        lo_stepped: true,
                    });
                } else if !job.stop_on_unmatched() {
                    ranges.push(BisectRange {
                        hi_idx: mid_idx + 1,
                        lo_idx: range.lo_idx,
                        hi_pin: None,
                        lo_pin: range.lo_pin.clone(),
                        hi_tested: false,
                        lo_tested: true,
                        lo_stepped: true,
                    });
                } else {
                    // `mid_idx` is unmatched and `stop_on_unmatched` is true:
                    // skip older builds strictly below `mid_idx` while still bisecting
                    // the upper half to locate the exact compatibility boundary.
                    let skipped_lower = range.lo_idx - mid_idx - 1;
                    job.skipped += skipped_lower;
                    job.processed += skipped_lower;
                }
            }
            if range.hi_idx + 1 < mid_idx {
                ranges.push(BisectRange {
                    hi_idx: range.hi_idx,
                    lo_idx: mid_idx,
                    hi_pin: range.hi_pin,
                    lo_pin: mid_pin,
                    hi_tested: true,
                    lo_tested: true,
                    lo_stepped: true,
                });
            }

            job.series_state = Some(SeriesCheckpoint {
                series_index: cp.series_index,
                stage: "bisect".into(),
                high_pin: None,
                fallback_idx: 0,
                pending_ranges: ranges,
            });
            checkpoint_job(s, job).await?;
            continue;
        }

        match cp.stage.as_str() {
            "high" => {
                let high_target = Target {
                    mc_version: ls.mc_version.clone(),
                    loader: ls.loader.clone(),
                    loader_version: ls.series.high().to_owned(),
                };
                // Boundaries ALWAYS require DIRECT evidence (never bootstrap off optimistic).
                if job.current_target.is_none() {
                    if let Some((id, sha256)) = s.direct_verified_artifact(&high_target).await? {
                        job.skipped += 1;
                        job.advance();
                        job.series_state = Some(SeriesCheckpoint {
                            series_index: cp.series_index,
                            stage: "low".into(),
                            high_pin: Some(Pin { id, sha256 }),
                            fallback_idx: 0,
                            pending_ranges: vec![],
                        });
                        checkpoint_job(s, job).await?;
                        continue;
                    }
                }
                match verify_target_direct(s, job, &high_target, None, used_seeds).await? {
                    ProbeOutcome::Matched(pin) => {
                        job.matched += 1;
                        job.advance();
                        job.series_state = Some(SeriesCheckpoint {
                            series_index: cp.series_index,
                            stage: "low".into(),
                            high_pin: Some(pin),
                            fallback_idx: 0,
                            pending_ranges: vec![],
                        });
                        checkpoint_job(s, job).await?;
                    }
                    ProbeOutcome::Withdrawn => {
                        job.skipped += 1;
                        job.advance();
                        job.series_state = Some(SeriesCheckpoint {
                            series_index: cp.series_index,
                            stage: "fallback".into(),
                            high_pin: None,
                            fallback_idx: 0,
                            pending_ranges: vec![],
                        });
                        checkpoint_job(s, job).await?;
                    }
                    ProbeOutcome::Unmatched => {
                        job.advance();
                        if job.stop_on_unmatched() {
                            if job.is_single_line_or_build() {
                                return stop_single_line(s, job, &high_target.loader_version).await;
                            }
                            stopped_keys.insert((ls.mc_version.clone(), ls.loader.clone()));
                            job.stopped_lines.push(StoppedLine {
                                mc_version: ls.mc_version.clone(),
                                loader: ls.loader.clone(),
                                loader_version: high_target.loader_version.clone(),
                            });
                            let remaining = ls.series.builds.len().saturating_sub(1);
                            job.skipped += remaining;
                            job.processed += remaining;
                            job.series_state = Some(SeriesCheckpoint {
                                series_index: cp.series_index + 1,
                                stage: "high".into(),
                                high_pin: None,
                                fallback_idx: 0,
                                pending_ranges: vec![],
                            });
                            checkpoint_job(s, job).await?;
                            continue;
                        }
                        // High boundary unmatched and stop_on_unmatched=false -> fall back to
                        // verifying remaining builds (intermediates + low) directly.
                        job.series_state = Some(SeriesCheckpoint {
                            series_index: cp.series_index,
                            stage: "fallback".into(),
                            high_pin: None,
                            fallback_idx: 0,
                            pending_ranges: vec![],
                        });
                        checkpoint_job(s, job).await?;
                    }
                }
            }
            "low" => {
                let high_pin = cp.high_pin.clone().expect("high_pin set before low stage");
                let low_target = Target {
                    mc_version: ls.mc_version.clone(),
                    loader: ls.loader.clone(),
                    loader_version: ls.series.low().to_owned(),
                };

                let low_pin: Option<Pin> = if job.current_target.is_none() {
                    if let Some((id, sha256)) = s.direct_verified_artifact(&low_target).await? {
                        job.skipped += 1;
                        job.advance();
                        Some(Pin { id, sha256 })
                    } else {
                        match verify_target_direct(
                            s,
                            job,
                            &low_target,
                            Some(&high_pin),
                            used_seeds,
                        )
                        .await?
                        {
                            ProbeOutcome::Matched(pin) => {
                                job.matched += 1;
                                job.advance();
                                Some(pin)
                            }
                            ProbeOutcome::Withdrawn => {
                                job.skipped += 1;
                                job.advance();
                                None
                            }
                            ProbeOutcome::Unmatched => {
                                job.advance();
                                None
                            }
                        }
                    }
                } else {
                    match verify_target_direct(
                        s,
                        job,
                        &low_target,
                        Some(&high_pin),
                        used_seeds,
                    )
                    .await?
                    {
                        ProbeOutcome::Matched(pin) => {
                            job.matched += 1;
                            job.advance();
                            Some(pin)
                        }
                        ProbeOutcome::Withdrawn => {
                            job.skipped += 1;
                            job.advance();
                            None
                        }
                        ProbeOutcome::Unmatched => {
                            job.advance();
                            None
                        }
                    }
                };

                if low_pin.as_ref() == Some(&high_pin) && !job.effective_options.reverify_optimistic
                {
                    // Boundaries agree on the exact same (artifact_id, sha256)!
                    // Propagate optimistic compatibility to eligible intermediates.
                    let mut to_associate = Vec::new();
                    for mid in ls.series.intermediates() {
                        let mid_target = Target {
                            mc_version: ls.mc_version.clone(),
                            loader: ls.loader.clone(),
                            loader_version: mid.clone(),
                        };
                        if optimistic::is_known_bad_optimistic_target(
                            &mid_target.mc_version,
                            &mid_target.loader,
                            &mid_target.loader_version,
                        ) {
                            job.skipped += 1;
                            job.processed += 1;
                            continue;
                        }
                        // Never overwrite existing direct evidence (pass or fail) for this artifact
                        // or overwrite another directly verified artifact.
                        let has_direct_any =
                            s.direct_verified_artifact(&mid_target).await?.is_some();
                        let has_direct_this = s
                            .has_direct_evidence(&high_pin.id, &high_pin.sha256, &mid_target)
                            .await?;
                        if has_direct_any || has_direct_this {
                            job.skipped += 1;
                            job.processed += 1;
                        } else {
                            to_associate.push(mid_target);
                        }
                    }
                    if !to_associate.is_empty() {
                        let recorded = s
                            .record_optimistic_evidence(
                                &high_pin.id,
                                &high_pin.sha256,
                                &to_associate,
                                ls.series.low(),
                                ls.series.high(),
                            )
                            .await?;
                        job.optimistic_matched += recorded;
                        job.processed += to_associate.len();
                    }
                    job.series_state = Some(SeriesCheckpoint {
                        series_index: cp.series_index + 1,
                        stage: "high".into(),
                        high_pin: None,
                        fallback_idx: 0,
                        pending_ranges: vec![],
                    });
                    checkpoint_job(s, job).await?;
                } else {
                    // Boundary disagreement, low boundary failure, or explicit reverify_optimistic:
                    // fall back to direct verification of intermediates (zero optimistic edges written).
                    job.series_state = Some(SeriesCheckpoint {
                        series_index: cp.series_index,
                        stage: "fallback".into(),
                        high_pin: Some(high_pin),
                        fallback_idx: 0,
                        pending_ranges: vec![],
                    });
                    checkpoint_job(s, job).await?;
                }
            }
            _ => {
                // Stage "fallback": if `high_pin` is Some, `low` was already tested, so iterate
                // `intermediates()` (`builds[1..len-1]`). If `high_pin` is None, iterate `builds[1..]`.
                let slice: &[String] = if cp.high_pin.is_some() {
                    ls.series.intermediates()
                } else {
                    &ls.series.builds[1..]
                };
                let Some(build) = slice.get(cp.fallback_idx) else {
                    job.series_state = Some(SeriesCheckpoint {
                        series_index: cp.series_index + 1,
                        stage: "high".into(),
                        high_pin: None,
                        fallback_idx: 0,
                        pending_ranges: vec![],
                    });
                    checkpoint_job(s, job).await?;
                    continue;
                };
                let target = Target {
                    mc_version: ls.mc_version.clone(),
                    loader: ls.loader.clone(),
                    loader_version: build.clone(),
                };
                if job.current_target.is_none()
                    && s.direct_verified_artifact(&target).await?.is_some()
                {
                    job.skipped += 1;
                    job.advance();
                    job.series_state = Some(SeriesCheckpoint {
                        series_index: cp.series_index,
                        stage: "fallback".into(),
                        high_pin: cp.high_pin,
                        fallback_idx: cp.fallback_idx + 1,
                        pending_ranges: vec![],
                    });
                    checkpoint_job(s, job).await?;
                    continue;
                }
                match verify_target_direct(s, job, &target, cp.high_pin.as_ref(), used_seeds)
                    .await?
                {
                    ProbeOutcome::Matched(_) => {
                        job.matched += 1;
                        job.advance();
                        job.series_state = Some(SeriesCheckpoint {
                            series_index: cp.series_index,
                            stage: "fallback".into(),
                            high_pin: cp.high_pin,
                            fallback_idx: cp.fallback_idx + 1,
                            pending_ranges: vec![],
                        });
                        checkpoint_job(s, job).await?;
                    }
                    ProbeOutcome::Withdrawn => {
                        job.skipped += 1;
                        job.advance();
                        job.series_state = Some(SeriesCheckpoint {
                            series_index: cp.series_index,
                            stage: "fallback".into(),
                            high_pin: cp.high_pin,
                            fallback_idx: cp.fallback_idx + 1,
                            pending_ranges: vec![],
                        });
                        checkpoint_job(s, job).await?;
                    }
                    ProbeOutcome::Unmatched => {
                        job.advance();
                        if job.stop_on_unmatched() {
                            if job.is_single_line_or_build() {
                                return stop_single_line(s, job, &target.loader_version).await;
                            }
                            stopped_keys.insert((ls.mc_version.clone(), ls.loader.clone()));
                            job.stopped_lines.push(StoppedLine {
                                mc_version: ls.mc_version.clone(),
                                loader: ls.loader.clone(),
                                loader_version: target.loader_version.clone(),
                            });
                            let remaining = slice.len().saturating_sub(cp.fallback_idx + 1);
                            job.skipped += remaining;
                            job.processed += remaining;
                            job.series_state = Some(SeriesCheckpoint {
                                series_index: cp.series_index + 1,
                                stage: "high".into(),
                                high_pin: None,
                                fallback_idx: 0,
                                pending_ranges: vec![],
                            });
                            checkpoint_job(s, job).await?;
                            continue;
                        }
                        job.series_state = Some(SeriesCheckpoint {
                            series_index: cp.series_index,
                            stage: "fallback".into(),
                            high_pin: cp.high_pin,
                            fallback_idx: cp.fallback_idx + 1,
                            pending_ranges: vec![],
                        });
                        checkpoint_job(s, job).await?;
                    }
                }
            }
        }
    }

    job.current_mc_version = None;
    job.current_loader = None;
    job.clear_current_probe();
    job.series_state = None;
    job.status = "completed".into();
    job.summary = format!(
        "Finished {} targets: {} matched, {} optimistic, {} skipped",
        job.processed, job.matched, job.optimistic_matched, job.skipped
    );
    checkpoint_job(s, job).await
}

async fn stop_single_line(s: &Lab, job: &mut Job, stopped_version: &str) -> Result<(), Error> {
    job.status = "stopped".into();
    job.stop_reason = Some("unmatched".into());
    job.stopped_version = Some(stopped_version.to_owned());
    job.current_mc_version = None;
    job.current_loader = None;
    job.clear_current_probe();
    job.series_state = None;
    job.summary = format!("Stopped at {stopped_version}: no verified candidate match");
    checkpoint_job(s, job).await
}
