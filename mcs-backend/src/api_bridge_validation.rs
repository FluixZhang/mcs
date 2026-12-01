//! Administrator-only isolated bridge validation lab. Manifest declarations are candidate
//! information, not a pass/fail result. Only complete observed evidence verifies an exact target.
mod auto_match;
mod auto_store;
use crate::foundation_cache::startup as cache_startup;
mod lab_config;
mod optimistic;
mod relations;
mod storage;
use crate::foundation_cache::{library_index, seed_cache, seed_prefill};
mod journal;
mod seed;
mod seed_warm;
mod sync_jobs;
use crate::{
    api_modpack::ModpackApiState,
    application::Application,
    auth::{self, Authenticator},
    bridge::{
        artifact::{
            safe_artifact_id, BridgeArtifactConfig, BridgeArtifactManager, BridgeArtifactManifest,
        },
        validation_capabilities::catalog,
    },
    server_versions::policy,
};
use axum::{
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;

type Error = (StatusCode, Json<Value>);
fn failure(code: StatusCode, msg: &'static str) -> Error {
    (code, Json(json!({"error": msg, "message": msg})))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Target {
    mc_version: String,
    loader: String,
    loader_version: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct OptimisticEvidenceLink {
    artifact_id: String,
    low: String,
    high: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CatalogTarget {
    #[serde(flatten)]
    target: Target,
    available: bool,
    #[serde(default)]
    verified_artifact_ids: Vec<String>,
    #[serde(default)]
    optimistic_artifact_ids: Vec<String>,
    #[serde(default)]
    optimistic_evidence: Vec<OptimisticEvidenceLink>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Check {
    capability: String,
    revision: u32,
    status: String,
    detail: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Run {
    id: String,
    #[serde(flatten)]
    target: Target,
    artifact_id: String,
    file: String,
    sha256: String,
    // Journals predating lab-only candidates omitted the source.
    source: Option<Source>,
    started_at_ms: Option<u64>,
    finished_at_ms: Option<u64>,
    phase: Option<String>,
    status: String,
    summary: String,
    checks: Vec<Check>,
    elapsed_ms: Option<u64>,
    exit_code: Option<i32>,
    log_tail: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    stage_logs: Vec<crate::bridge::manual_validation::StageLog>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SyncRequest {
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    mc_version: Option<String>,
    #[serde(default)]
    mc_versions: Option<Vec<String>>,
    #[serde(default, deserialize_with = "sync_jobs::optional_loader")]
    loader: Option<String>,
    #[serde(default)]
    loaders: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifyRequest {
    loader: String,
    mc_version: String,
    loader_version: String,
    artifact_id: String,
    // Compatibility only. Starting an admin lab run authorizes preparation.
    #[serde(default, rename = "accept_eula")]
    _legacy_accept_eula: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Production,
    Lab,
}
impl Source {
    fn store(self, root: &std::path::Path) -> std::path::PathBuf {
        root.join(match self {
            Self::Production => "bridge-artifacts",
            Self::Lab => "bridge-validation/candidates",
        })
    }
}

struct Candidate {
    manifest: BridgeArtifactManifest,
    source: Source,
}

struct Lab {
    app: Arc<Application>,
    cache_ready: tokio::sync::watch::Receiver<bool>,
    journal: journal::Journal,
    catalog: ModpackApiState,
    sync: Arc<Semaphore>,
    latest_sync: std::sync::Mutex<Option<sync_jobs::Job>>,
    active: Arc<Semaphore>,
}

impl Lab {
    async fn inventory(&self) -> Result<Vec<Candidate>, Error> {
        let app = self.app.clone();
        let unavailable = || {
            failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "bridge_artifacts_unavailable",
            )
        };
        let mut cfg =
            BridgeArtifactConfig::from_store(app.config_store().as_ref(), app.config().data_root())
                .await
                .map_err(|_| unavailable())?;
        cfg.store_dir = Source::Lab.store(app.config().data_root());
        // Both sources are operator-owned; never delegate to the production
        // selector or trust a source/path supplied by an HTTP caller.
        tokio::task::spawn_blocking(move || {
            let prod = tokio::runtime::Handle::current()
                .block_on(app.list_bridge_artifacts())
                .map_err(|_| unavailable())?;
            let lab = BridgeArtifactManager::list_existing(cfg).map_err(|err| {
                tracing::warn!(%err, "could not list validation candidate store");
                unavailable()
            })?;
            let mut seen = std::collections::HashSet::new();
            let mut items = Vec::new();
            for (source, manifests) in [(Source::Production, prod), (Source::Lab, lab)] {
                for manifest in manifests {
                    if !seen.insert(manifest.artifact_id.clone()) {
                        return Err((
                            StatusCode::CONFLICT,
                            Json(json!({
                                "error": "duplicate_validation_artifact_id",
                                "message": format!("Duplicate validation artifact ID: {}", manifest.artifact_id)
                            })),
                        ));
                    }
                    items.push(Candidate { source, manifest });
                }
            }
            Ok(items)
        })
        .await
        .map_err(|_| unavailable())?
    }
}

#[cfg(test)]
use crate::api::foundation_routes as router;

pub(crate) fn with_cache(
    app: Arc<Application>,
    auth: Arc<dyn Authenticator>,
    origin: String,
    cache_ready: tokio::sync::watch::Receiver<bool>,
) -> Router {
    let journal = journal::Journal::new(
        app.config()
            .database_path
            .with_file_name("bridge-validation.sqlite3"),
    );
    let catalog = ModpackApiState::new(app.config_store());
    let state = Arc::new(Lab {
        cache_ready,
        app,
        journal,
        catalog,
        sync: Arc::new(Semaphore::new(1)),
        latest_sync: Default::default(),
        active: Arc::new(Semaphore::new(1)),
    });
    storage::spawn_startup_orphan_sweep(state.clone());
    auto_match::wake(state.clone());
    auth::protected_router(
        Router::new()
            .route("/api/admin/bridge-validation", get(list))
            .route("/api/admin/bridge-validation/activity", get(activity))
            .route(
                "/api/admin/bridge-validation/config",
                get(lab_config::get_config).put(lab_config::put_config),
            )
            .route(
                "/api/admin/bridge-validation/storage",
                get(storage::get_storage),
            )
            .route(
                "/api/admin/bridge-validation/storage/cleanup",
                post(storage::cleanup),
            )
            .route(
                "/api/admin/bridge-validation/artifacts/:artifact_id/targets",
                get(relations::targets),
            )
            .route(
                "/api/admin/bridge-validation/bundle/export",
                get(export_bundle),
            )
            .route("/api/admin/bridge-validation/sync", post(sync_jobs::sync))
            .route(
                "/api/admin/bridge-validation/sync/:id/cancel",
                post(sync_jobs::cancel),
            )
            .route("/api/admin/bridge-validation/verify", post(verify))
            .route(
                "/api/admin/bridge-validation/auto-match",
                post(auto_match::start),
            )
            .route(
                "/api/admin/bridge-validation/auto-match/:id/cancel",
                post(auto_match::cancel),
            )
            .route(
                "/api/admin/bridge-validation/runs/:id/cancel",
                post(cancel_run),
            )
            .route(
                "/api/admin/bridge-validation/auto-match/:id",
                get(auto_match::detail),
            )
            .layer(DefaultBodyLimit::max(64 * 1024))
            .merge(
                Router::new()
                    .route(
                        "/api/admin/bridge-validation/bundle/import",
                        post(import_bundle),
                    )
                    .layer(DefaultBodyLimit::max(256 * 1024 * 1024)),
            )
            .with_state(state),
        auth,
        origin,
    )
}

async fn export_bundle(
    State(s): State<Arc<Lab>>,
) -> Result<axum::response::Response, Error> {
    use axum::http::{header, HeaderValue};
    use axum::response::IntoResponse;

    let app = s.app.clone();
    let cfg = BridgeArtifactConfig::from_store(app.config_store().as_ref(), app.config().data_root())
        .await
        .map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE, "bridge_artifacts_unavailable"))?;

    let zip_bytes = tokio::task::spawn_blocking(move || {
        let manager = BridgeArtifactManager::new(cfg)?;
        manager.export_bundle()
    })
    .await
    .map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE, "bridge_bundle_export_failed"))?
    .map_err(|err| {
        tracing::error!(%err, "failed to export bridge bundle");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "bridge_bundle_export_failed",
                "message": format!("导出 Bridge 工件包失败：{err}")
            })),
        )
    })?;

    let filename = format!(
        "bridge_artifacts_with_verification_{}.zip",
        crate::bridge::artifact::utc_timestamp_compact()
    );
    let mut response = (StatusCode::OK, zip_bytes).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    if let Ok(disposition) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, disposition);
    }
    Ok(response)
}

#[derive(Debug, Default, Deserialize)]
struct ImportBundleQuery {
    #[serde(default)]
    mode: Option<String>,
}

async fn import_bundle(
    State(s): State<Arc<Lab>>,
    axum::extract::Query(query): axum::extract::Query<ImportBundleQuery>,
    body: axum::body::Bytes,
) -> Result<Json<crate::bridge::artifact::BundleImportReport>, Error> {
    let import_mode = match query.mode.as_deref().map(str::trim) {
        None | Some("") | Some("merge") => crate::bridge::artifact::BundleImportMode::Merge,
        Some("overwrite") => crate::bridge::artifact::BundleImportMode::Overwrite,
        Some(_) => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "invalid_import_mode",
                    "message": "无效的导入模式，仅支持 merge 或 overwrite。"
                })),
            ));
        }
    };
    if s.app.server_versions().metadata().active_generation().is_err() {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "error": "metadata_catalog_not_synced",
                "message": "尚未同步元信息目录，请先在「版本元数据」中完成同步后再导入。"
            })),
        ));
    }
    if body.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "empty_bundle",
                "message": "导入文件为空，请选择有效的 Bridge 导出压缩包（.zip）。"
            })),
        ));
    }

    let app = s.app.clone();
    let cfg = BridgeArtifactConfig::from_store(app.config_store().as_ref(), app.config().data_root())
        .await
        .map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE, "bridge_artifacts_unavailable"))?;

    let outcome = tokio::task::spawn_blocking(move || {
        let manager = BridgeArtifactManager::new(cfg)?;
        manager.import_bundle_with_mode(&body, import_mode)
    })
    .await
    .map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE, "bridge_bundle_import_failed"))?
    .map_err(|err| {
        tracing::warn!(%err, "bridge bundle import rejected");
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "error": "invalid_bridge_bundle",
                "message": format!("导入 Bridge 工件包失败：{err}")
            })),
        )
    })?;

    let targets_registered = s.journal.ensure_targets(outcome.verified_targets).await?;
    let mut report = outcome.report;
    report.targets_registered = targets_registered;
    Ok(Json(report))
}

/// A log poll does not need a manifest-store lock, a network lookup, the
/// entire version tree, or the historical log tails included on initial load.
async fn activity(State(s): State<Arc<Lab>>) -> Result<Json<Value>, Error> {
    let jobs = s.sync_jobs();
    let auto_match_jobs = s.journal.jobs().await?;
    let run = s.journal.latest_run().await?;
    Ok(Json(
        json!({"run": run, "sync_jobs": jobs, "auto_match_jobs": auto_match_jobs}),
    ))
}

async fn list(State(s): State<Arc<Lab>>) -> Result<Json<Value>, Error> {
    // Read progress first: a terminal job must not accompany a pre-commit catalog.
    let sync_jobs = s.sync_jobs();
    let auto_match_jobs = s.journal.jobs().await?;
    let (mut targets, runs) = s.journal.snapshot().await?;
    // Strictly enforce the centralized MC >= 1.20.2 / 26.x+ floor regardless of catalog mode.
    targets.retain(|t| policy::is_validation_mc_supported(&t.target.mc_version));
    // Keep the validation tree strictly aligned with the active local catalog rules
    // (no nonstandard/prerelease versions and no out-of-constraint versions such as
    // Fabric loaders older than MC releaseTime + 120h), even before a manual re-sync.
    let versions_svc = s.app.server_versions();
    if versions_svc.feature_flags().await.use_local_catalog
        && versions_svc.metadata().active_generation().is_ok()
    {
        let keys: Vec<(String, String, String)> = targets
            .iter()
            .map(|t| {
                (
                    t.target.mc_version.clone(),
                    t.target.loader.clone(),
                    t.target.loader_version.clone(),
                )
            })
            .collect();
        if let Ok(allowed) = versions_svc.filter_validation_targets(&keys) {
            let mut idx = 0usize;
            targets.retain(|_| {
                let keep = allowed.get(idx).copied().unwrap_or(false);
                idx += 1;
                keep
            });
        }
    }
    let inventory = s.inventory().await?;
    s.attach_catalog_links(&inventory, &mut targets).await?;
    let artifacts: Vec<_> = inventory
        .into_iter()
        .map(|Candidate { manifest: a, source }| {
            json!({
                "source": source,
                "artifact_id": a.artifact_id,
                "file": a.file,
                "schema": a.schema,
                "bridge_version": a.bridge_version,
                "loader": a.loader,
                "mc_versions": a.mc_versions,
                "loader_versions": a.loader_versions,
                "sha256": a.sha256
            })
        })
        .collect();
    let ready = *s.cache_ready.borrow();
    let library_cache = cache_startup::stats(s.app.config().data_root(), ready).await;
    let lab_cfg = lab_config::load(s.app.config_store().as_ref()).await;
    let storage_summary = storage::summary_for(&s).await;
    let mc_policy = policy::summary();
    Ok(Json(json!({
        "auto_match_jobs": auto_match_jobs,
        "sync_jobs": sync_jobs,
        "targets": targets,
        "runs": runs,
        "artifacts": artifacts,
        "capabilities": catalog(),
        "library_cache": library_cache,
        "mc_policy": mc_policy,
        "lab_config": lab_cfg,
        "storage_summary": storage_summary,
    })))
}

fn validate_line(loader: &str, mc: &str) -> Result<(), Error> {
    if !sync_jobs::LOADERS.contains(&loader) {
        return Err(failure(StatusCode::BAD_REQUEST, "invalid_validation_line"));
    }
    validate_mc(mc)
}

use crate::bridge::manual_validation::valid_build;
use crate::operation_id::now_ms as timestamp_ms;

fn validate_mc(mc: &str) -> Result<(), Error> {
    if !crate::bridge::manual_validation::valid_mc(mc) {
        return Err(failure(StatusCode::BAD_REQUEST, "invalid_validation_line"));
    }
    if !policy::is_validation_mc_supported(mc) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "unsupported_mc_version",
                "message": format!("Minecraft {} is below the minimum supported version ({})", mc, policy::MIN_SUPPORTED_MC_VERSION),
            })),
        ));
    }
    Ok(())
}

fn publish_verify_task(s: &Lab, run: &Run, parent_task_id: Option<&str>) {
    let terminal = !matches!(run.status.as_str(), "running" | "cancelling");
    let cancellable = run.status == "running" && run.phase.as_deref() != Some("publishing");
    let phase = run.phase.clone().unwrap_or_else(|| run.status.clone());
    let logs: Vec<crate::system_tasks::SystemTaskLog> = if !run.stage_logs.is_empty() {
        run.stage_logs
            .iter()
            .flat_map(|stage| {
                stage.lines.iter().map(move |line| crate::system_tasks::SystemTaskLog {
                    stage: stage.phase.clone(),
                    level: "info".into(),
                    message: line.clone(),
                })
            })
            .collect()
    } else {
        vec![crate::system_tasks::SystemTaskLog {
            stage: phase.clone(),
            level: if run.status == "failed" { "error" } else { "info" }.into(),
            message: run.summary.clone(),
        }]
    };
    s.app.system_tasks().upsert(crate::system_tasks::SystemTaskUpdate {
        id: run.id.clone(),
        kind: "bridge_verify_run".into(),
        name: format!(
            "Bridge 实测验证 · {} {} {}",
            run.target.mc_version, run.target.loader, run.target.loader_version
        ),
        status: run.status.clone(),
        stage: phase,
        progress: terminal.then_some(100.0),
        result: terminal.then(|| {
            json!({
                "artifact_id": run.artifact_id,
                "file": run.file,
                "summary": run.summary,
                "passed_checks": run.checks.iter().filter(|c| c.status == "passed").count(),
                "total_checks": run.checks.len(),
                "elapsed_ms": run.elapsed_ms,
                "exit_code": run.exit_code,
            })
        }),
        error: if matches!(run.status.as_str(), "failed" | "not_tested") {
            Some(run.summary.clone())
        } else {
            None
        },
        cancel_url: cancellable
            .then(|| format!("/api/admin/bridge-validation/runs/{}/cancel", run.id)),
        cancel_method: cancellable.then(|| "POST".into()),
        mc_version: Some(run.target.mc_version.clone()),
        loader: Some(run.target.loader.clone()),
        loader_version: Some(run.target.loader_version.clone()),
        parent_task_id: parent_task_id.map(str::to_owned),
        replace_logs: Some(logs),
        ..Default::default()
    });
}

async fn cancel_run(
    State(s): State<Arc<Lab>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Json<Run>, Error> {
    let run = s.journal.cancel_run(id).await?;
    publish_verify_task(&s, &run, None);
    Ok(Json(run))
}

async fn verify(
    State(s): State<Arc<Lab>>,
    Json(q): Json<VerifyRequest>,
) -> Result<(StatusCode, Json<Run>), Error> {
    validate_line(&q.loader, &q.mc_version)?;
    if !safe_artifact_id(&q.artifact_id) || !valid_build(&q.loader_version) {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "invalid_validation_selection",
        ));
    }
    let slot = s
        .active
        .clone()
        .try_acquire_owned()
        .map_err(|_| failure(StatusCode::CONFLICT, "validation_in_progress"))?;
    let artifact = s
        .inventory()
        .await?
        .into_iter()
        .find(|a| {
            a.manifest.artifact_id == q.artifact_id
                && a.manifest.loader == q.loader
                && (!a.manifest.wildcard_trial()
                    || a.manifest.trial_target(&q.mc_version, &q.loader_version))
        })
        .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "unknown_validation_artifact"))?;
    let run = new_run(
        Target {
            loader: q.loader,
            mc_version: q.mc_version,
            loader_version: q.loader_version,
        },
        &artifact,
    );
    // Own the journal transaction and worker even if the HTTP request is dropped.
    let (sender, receiver) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let _slot = slot;
        if let Err(e) = s
            .journal
            .start(run.clone(), None, artifact.manifest.wildcard_trial())
            .await
        {
            let _ = sender.send(Err(e));
            return;
        }
        let _ = sender.send(Ok(run.clone()));
        publish_verify_task(&s, &run, None);
        let target_for_cleanup = run.target.clone();
        if run_observed(&s, run, artifact, None).await.is_err() {
            tracing::error!("could not persist validation outcome");
        }
        let cfg = lab_config::load(s.app.config_store().as_ref()).await;
        match cfg.seed_cleanup_policy {
            lab_config::SeedCleanupPolicy::AfterTarget
            | lab_config::SeedCleanupPolicy::AfterJob => {
                storage::cleanup_seed_after_target(&s.app, &target_for_cleanup).await;
            }
            lab_config::SeedCleanupPolicy::Retain => {
                storage::enforce_seed_retention_cap(&s.app, cfg.max_retained_seeds).await;
            }
        }
    });
    let accepted = receiver.await.map_err(|_| {
        failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "validation_worker_unavailable",
        )
    })??;
    Ok((StatusCode::ACCEPTED, Json(accepted)))
}

fn new_run(target: Target, artifact: &Candidate) -> Run {
    Run {
        id: crate::operation_id("bridge-validation"),
        target,
        artifact_id: artifact.manifest.artifact_id.clone(),
        file: artifact.manifest.file.clone(),
        sha256: artifact.manifest.sha256.clone(),
        source: Some(artifact.source),
        started_at_ms: Some(timestamp_ms()),
        finished_at_ms: None,
        phase: Some("preparing".into()),
        status: "running".into(),
        summary: "Validation started".into(),
        checks: vec![],
        elapsed_ms: None,
        exit_code: None,
        log_tail: None,
        stage_logs: vec![],
    }
}

async fn run_observed(
    s: &Lab,
    run: Run,
    artifact: Candidate,
    parent_task_id: Option<&str>,
) -> Result<Run, Error> {
    let progress = crate::bridge::manual_validation::Progress::default();
    let mut startup = s.cache_ready.clone();
    let app = s.app.clone();
    let initial = run.clone();
    let reporter = progress.clone();
    let journal = s.journal.clone();
    let lab_cfg = lab_config::load(s.app.config_store().as_ref()).await;
    let retain_on_failure = lab_cfg.retain_failed_work_dir;
    let max_retained_work_dirs = lab_cfg.max_retained_work_dirs;
    let mut worker = tokio::spawn(async move {
        if !*startup.borrow() {
            reporter.log("Waiting for the initial shared library index scan");
            while tokio::time::timeout(Duration::from_secs(2), startup.wait_for(|ready| *ready))
                .await
                .is_err()
            {
                if !journal.run_active(&initial.id).await? {
                    return Ok(initial);
                }
            }
        }
        if !journal.run_active(&initial.id).await? {
            return Ok(initial);
        }
        execute(app, initial, artifact, reporter, journal, retain_on_failure).await
    });
    let mut current = run;
    let mut finished = loop {
        tokio::select! {
            biased;
            result = &mut worker => break result.unwrap_or_else(|_| Ok(Run {
                status: "not_tested".into(),
                summary: "Validation worker interrupted".into(),
                log_tail: None,
                ..current.clone()
            }))?,
            _ = tokio::time::sleep(Duration::from_secs(2)) => {
                let (phase, tail, stages) = progress.diagnostics();
                if current.phase.as_deref() != Some(phase) || current.log_tail != tail || current.stage_logs != stages {
                    current.stage_logs = stages;
                    current.phase = Some(phase.to_owned());
                    current.log_tail = tail;
                    if s.journal.finish(current.clone()).await.is_err() {
                        tracing::warn!("could not checkpoint validation diagnostics");
                    }
                    publish_verify_task(s, &current, parent_task_id);
                }
            }
        }
    };
    // Take a final snapshot even for early preparation errors and worker panics,
    // which may finish between two live checkpoints. Preserve evidence-file tails.
    let publish = s.journal.claim_publication(&finished.id).await?;
    if !publish {
        finished.status = "cancelled".into();
        finished.summary = "Verification cancelled; no evidence published".into();
        finished.checks.clear();
    }
    progress.phase(match finished.status.as_str() {
        "cancelled" => "cancelled",
        "completed" => "completed",
        "not_tested" => "not_tested",
        _ => "failed",
    });
    progress.log(&finished.summary);
    let (_, tail, stages) = progress.diagnostics();
    finished.log_tail = finished.log_tail.or(tail);
    finished.stage_logs = stages;
    finished.finished_at_ms = Some(timestamp_ms());
    finished.phase = Some(finished.status.clone());
    if let Err(e) = s.record_relation(&finished).await {
        finished.status = "failed".into();
        finished.phase = Some("failed".into());
        finished.summary = format!(
            "Could not publish verification evidence: {}",
            e.1 .0["message"]
        );
    }
    s.journal.finish(finished.clone()).await?;
    publish_verify_task(s, &finished, parent_task_id);
    if retain_on_failure && finished.status != "completed" {
        storage::enforce_retained_work_dir_cap(&s.app, max_retained_work_dirs).await;
    }
    Ok(finished)
}

/// Only this operator-owned seed layout is a source of launch inputs. In particular
/// we never search instance directories or accept a user-supplied Java path.
fn input(
    root: &std::path::Path,
    t: &Target,
    candidate: &Candidate,
    retain_on_failure: bool,
) -> Result<crate::bridge::manual_validation::ValidationInput, &'static str> {
    use std::fs;
    let a = &candidate.manifest;
    crate::bridge::manual_validation::launch_argfile(&t.loader, &t.mc_version, &t.loader_version)
        .map_err(|_| "Invalid or unsupported exact validation target")?;
    let mut seed = root.to_path_buf();
    for part in [
        "bridge-validation",
        "seeds",
        &t.loader,
        &t.mc_version,
        &t.loader_version,
    ] {
        seed.push(part);
        if !fs::symlink_metadata(&seed).is_ok_and(|m| m.is_dir()) {
            return Err("Missing trusted seed for the exact target");
        }
    }
    let java = seed.join("java");
    let libraries = seed.join("libraries");
    if !java.is_file() || !fs::symlink_metadata(&libraries).is_ok_and(|m| m.is_dir()) {
        return Err("Prepare java and libraries for the exact target");
    }
    let bridge_jar = candidate
        .source
        .store(root)
        .join("objects")
        .join(format!("{}.jar", a.sha256));
    if !fs::symlink_metadata(&bridge_jar).is_ok_and(|m| m.is_file() && m.len() == a.size) {
        return Err("Trusted bridge object is unavailable");
    }
    Ok(crate::bridge::manual_validation::ValidationInput {
        mc_version: t.mc_version.clone(),
        loader: t.loader.clone(),
        loader_version: t.loader_version.clone(),
        bridge_version: a.bridge_version.clone(),
        bridge_sha256: a.sha256.clone(),
        work_root: root.join("bridge-validation/work"),
        java,
        libraries,
        bridge_jar,
        retain_on_failure,
    })
}

async fn execute(
    app: Arc<Application>,
    mut run: Run,
    artifact: Candidate,
    progress: crate::bridge::manual_validation::Progress,
    journal: journal::Journal,
    retain_on_failure: bool,
) -> Result<Run, Error> {
    let target = run.target.clone();
    progress.phase("preparing_exact_seed");
    progress.log(format!(
        "Preparing exact seed for Minecraft {} / {} {}",
        target.mc_version, target.loader, target.loader_version
    ));
    if let Err(reason) = seed::ensure_observed(&app, &target, &progress).await {
        run.status = "not_tested".into();
        run.summary = reason.chars().take(1024).collect();
        return Ok(run);
    }
    if !journal.run_active(&run.id).await? {
        return Ok(run);
    }
    let candidate_major = (artifact.manifest.schema != 1).then_some(artifact.manifest.java_major);
    let input = tokio::task::spawn_blocking(move || {
        input(app.config().data_root(), &target, &artifact, retain_on_failure)
    })
    .await;
    let mut input = match input.unwrap_or(Err("Could not prepare isolated test")) {
        Ok(i) => i,
        Err(reason) => {
            run.status = "not_tested".into();
            run.summary = reason.into();
            return Ok(run);
        }
    };
    if !journal.run_active(&run.id).await? {
        return Ok(run);
    }
    if let Some(major) = candidate_major {
        let Some(java) = seed::candidate_java(&input.java, major).await else {
            run.status = "not_tested".into();
            run.summary = format!("Artifact requires a confirmed Java {major} seed");
            return Ok(run);
        };
        input.java = java;
    }
    let result = crate::bridge::manual_validation::run_observed(input, progress).await;
    Ok(record_result(run, result))
}

fn record_result(
    mut run: Run,
    result: crate::bridge::manual_validation::ValidationEvidence,
) -> Run {
    run.elapsed_ms = Some(result.elapsed_ms);
    run.exit_code = result.exit_code;
    run.log_tail = result.log_tail;
    // Only the digest read while cloning the actual probe JAR counts. Never
    // attach either a positive or a negative edge to an unstarted/wrong object.
    let observed = result.jvm_started && result.sha256.as_deref() == Some(&run.sha256);
    run.status = if !observed {
        "not_tested"
    } else if result.passed {
        "completed"
    } else {
        "failed"
    }
    .into();
    run.checks = catalog()
        .iter()
        .filter_map(|cap| {
            let (status, detail) = if let Some(error) = result.failed_checks.get(cap.id) {
                ("failed", error.clone())
            } else if let Some(value) = result.checks.get(cap.id) {
                ("passed", value.to_string())
            } else {
                ("skipped", result.skipped_checks.get(cap.id)?.clone())
            };
            Some(Check {
                capability: cap.id.into(),
                revision: cap.revision,
                status: status.into(),
                detail: detail.chars().take(1024).collect(),
            })
        })
        .collect();
    run.summary = result
        .error
        .unwrap_or_else(|| {
            format!(
                "Probe completed: {} of {} capabilities observed in {} ms",
                run.checks.iter().filter(|c| c.status == "passed").count(),
                catalog().len(),
                result.elapsed_ms
            )
        })
        .chars()
        .take(1024)
        .collect();
    run
}

/// Administrator-only entry point for `bridge-artifact verify-offline`. Caller
/// holds the offline supervisor locks. No instance paths, arbitrary Java or
/// externally produced reports are accepted. Use the same journal, probe and
/// acceptance criteria as the service, without initializing a supervisor.
pub async fn verify_prepared_offline(
    root: &std::path::Path,
    cfg: BridgeArtifactConfig,
    id: &str,
    sha: &str,
    mc: &str,
    loader: &str,
    build: &str,
) -> Result<(bool, Value), Box<dyn std::error::Error>> {
    if !policy::is_validation_mc_supported(mc) {
        return Err(format!(
            "Minecraft {mc} is below the minimum supported version ({})",
            policy::MIN_SUPPORTED_MC_VERSION
        )
        .into());
    }
    if cfg.store_dir != Source::Production.store(root) || !safe_artifact_id(id) {
        return Err("expected protected production artifact store and valid ID".into());
    }
    let store = Arc::new(BridgeArtifactManager::existing(cfg)?.ok_or("missing production store")?);
    let manifest = store
        .list()?
        .into_iter()
        .find(|m| {
            m.artifact_id == id
                && m.sha256 == sha
                && m.wildcard_trial()
                && m.loader == loader
                && m.trial_target(mc, build)
        })
        .ok_or("schema-4 artifact pin or adapter target mismatch")?;
    let target = Target {
        mc_version: mc.into(),
        loader: loader.into(),
        loader_version: build.into(),
    };
    let candidate = Candidate {
        manifest,
        source: Source::Production,
    };
    let mut probe = input(root, &target, &candidate, false)?;
    // Never execute an instance-supplied wrapper (even for `-version`). The
    // operator must mount the same managed runtime tree as the prepared seed.
    let java_root = root.join("runtimes/java");
    let java = probe.java.canonicalize()?;
    if java_root.canonicalize()? != java_root
        || !java.starts_with(&java_root)
        || !java.ends_with("bin/java")
    {
        return Err("prepared seed Java is outside the managed runtime tree".into());
    }
    probe.java = seed::candidate_java(&java, candidate.manifest.java_major)
        .await
        .ok_or("seed Java executable unavailable or wrong major")?;
    let run = new_run(target, &candidate);
    let journal = journal::Journal::new(root.join("state/bridge-validation.sqlite3"));
    let error = |e: Error| std::io::Error::other(e.1 .0.to_string());
    journal.start(run.clone(), None, true).await.map_err(error)?;
    let observed = crate::bridge::manual_validation::run(probe).await;
    let mut run = record_result(run, observed);
    run.finished_at_ms = Some(timestamp_ms());
    run.phase = Some(run.status.clone());
    let passed = run.fully_verified();
    // Never turn a missing seed, failed clone or spawn error into evidence.
    if matches!(run.status.as_str(), "completed" | "failed") {
        relations::publish(store.clone(), &run)
            .await
            .map_err(error)?;
    }
    journal.finish(run.clone()).await.map_err(error)?;
    if passed
        && !store
            .verified_targets(&candidate.manifest)?
            .iter()
            .any(|t| t.mc_version == mc && t.loader == loader && t.loader_version == build)
    {
        return Err("artifact changed before evidence publication".into());
    }
    Ok((passed, serde_json::to_value(run)?))
}

#[cfg(test)]
mod tests;
