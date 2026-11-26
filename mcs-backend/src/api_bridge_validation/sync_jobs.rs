use super::*;
use crate::server_versions::policy::{compare_mc_desc, is_validation_mc_supported};

pub(super) const LOADERS: [&str; 3] = ["forge", "fabric", "neoforge"];

pub(super) fn canonical_loader(raw: &str) -> Option<&'static str> {
    LOADERS.into_iter().find(|&l| l == raw)
}

// Omission selects a job; an explicit null must not silently broaden a line request.
pub(super) fn optional_loader<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

#[derive(Clone, Serialize)]
pub(super) struct Job {
    pub(super) id: String,
    scope: &'static str,
    mc_version: String,
    mc_versions_total: usize,
    mc_versions_completed: usize,
    current_mc_version: Option<String>,
    status: &'static str,
    lines: Vec<Line>,
}

#[derive(Clone, Serialize)]
struct Line {
    loader: &'static str,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl Lab {
    pub(super) fn sync_jobs(&self) -> Vec<Job> {
        self.latest_sync.lock().unwrap().iter().cloned().collect()
    }

    fn push_system_task(&self, job: &Job) {
        let total = job.mc_versions_total.max(1);
        let pct = if matches!(job.status, "completed" | "partial" | "failed" | "cancelled") {
            100.0
        } else {
            let line_done = job
                .lines
                .iter()
                .filter(|l| matches!(l.status, "completed" | "partial" | "failed" | "cancelled"))
                .count();
            let line_frac = line_done as f64 / job.lines.len().max(1) as f64;
            let raw = ((job.mc_versions_completed as f64 + line_frac) / total as f64) * 100.0;
            raw.clamp(0.0, 99.0)
        };
        let label_mc = if job.scope == "all" {
            format!("全部受支持 MC（{} 个版本）", job.mc_versions_total)
        } else {
            format!("MC {}", job.mc_version)
        };
        let cancellable = job.status == "running";
        let stage = job
            .current_mc_version
            .as_deref()
            .map(|mc| format!("同步 MC {mc}"))
            .unwrap_or_else(|| job.status.to_string());
        let failed_lines: Vec<String> = job
            .lines
            .iter()
            .filter_map(|l| l.error.as_ref().map(|e| format!("{}: {e}", l.loader)))
            .collect();
        self.app.system_tasks().upsert(crate::system_tasks::SystemTaskUpdate {
            id: job.id.clone(),
            kind: "bridge_validation_sync".into(),
            name: format!("同步 Bridge 验证目录 · {label_mc}"),
            status: job.status.to_string(),
            stage: stage.clone(),
            progress: Some(pct),
            progress_detail: Some(json!({
                "current": job.mc_versions_completed,
                "total": job.mc_versions_total,
                "unit": "entries",
            })),
            result: if matches!(job.status, "completed" | "partial") {
                Some(json!({
                    "scope": job.scope,
                    "mc_version": job.mc_version,
                    "mc_versions_completed": job.mc_versions_completed,
                    "mc_versions_total": job.mc_versions_total,
                    "lines": job.lines,
                }))
            } else {
                None
            },
            error: if job.status == "failed" || (!failed_lines.is_empty() && job.status == "partial") {
                Some(if failed_lines.is_empty() {
                    "验证目录同步失败".into()
                } else {
                    failed_lines.join("；")
                })
            } else {
                None
            },
            cancel_url: cancellable
                .then(|| format!("/api/admin/bridge-validation/sync/{}/cancel", job.id)),
            cancel_method: cancellable.then(|| "POST".into()),
            mc_version: (job.scope == "single").then(|| job.mc_version.clone()),
            append_log: Some(crate::system_tasks::SystemTaskLog {
                stage,
                level: if job.status == "failed" { "error" } else if job.status == "partial" { "warn" } else { "info" }.into(),
                message: format!(
                    "状态：{}（{}/{}）",
                    job.status, job.mc_versions_completed, job.mc_versions_total
                ),
            }),
            ..Default::default()
        });
    }

    /// Serialize each line claim with cancellation. Never start a new upstream
    /// request after cancel was acknowledged; keep any committed line intact.
    fn publish_sync(&self, job: &Job) -> bool {
        let (published, ok) = {
            let mut slot = self.latest_sync.lock().unwrap();
            if slot
                .as_ref()
                .is_some_and(|j| j.id == job.id && j.status == "cancelling")
            {
                let mut stopped = job.clone();
                stopped.status = "cancelled";
                for line in &mut stopped.lines {
                    if matches!(line.status, "pending" | "running") {
                        line.status = "cancelled";
                    }
                }
                *slot = Some(stopped.clone());
                (stopped, false)
            } else {
                *slot = Some(job.clone());
                (job.clone(), true)
            }
        };
        self.push_system_task(&published);
        ok
    }

    pub(super) fn cancel_sync(&self, id: &str) {
        let updated = {
            let mut slot = self.latest_sync.lock().unwrap();
            if let Some(job) = slot.as_mut().filter(|j| j.id == id) {
                if job.status == "running" {
                    job.status = "cancelling";
                }
                Some(job.clone())
            } else {
                None
            }
        };
        if let Some(job) = updated {
            self.push_system_task(&job);
        }
    }
}

pub(super) async fn cancel(
    State(s): State<Arc<Lab>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Json<Value>, Error> {
    let updated = {
        let mut slot = s.latest_sync.lock().unwrap();
        let job = slot
            .as_mut()
            .filter(|j| j.id == id)
            .ok_or_else(|| failure(StatusCode::NOT_FOUND, "unknown_sync_job"))?;
        match job.status {
            "running" => job.status = "cancelling",
            "cancelling" | "cancelled" => (),
            _ => return Err(failure(StatusCode::CONFLICT, "sync_already_finished")),
        }
        job.clone()
    };
    s.push_system_task(&updated);
    Ok(Json(json!(updated)))
}

/// Enumerate all supported release Minecraft versions (`>= 1.20.2` & `26.x+`),
/// ordered newest-first via `policy::compare_mc_desc`.
pub(super) async fn enumerate_supported_mc_versions(s: &Lab) -> Result<Vec<String>, Error> {
    let versions_svc = s.app.server_versions();
    let mut versions: Vec<String> = Vec::new();
    if versions_svc.feature_flags().await.use_local_catalog
        && versions_svc.metadata().active_generation().is_ok()
    {
        let mut cursor: Option<String> = None;
        loop {
            let page = versions_svc
                .list_minecraft(true, false, Some(200), cursor.as_deref())
                .map_err(|_| failure(StatusCode::BAD_GATEWAY, "validation_catalog_unavailable"))?;
            for item in page.items {
                if is_validation_mc_supported(&item.version) {
                    versions.push(item.version);
                }
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
    } else {
        // Fallback: use existing supported MC versions from journal if local catalog is unavailable.
        let (targets, _) = s.journal.snapshot().await?;
        let mut seen = std::collections::HashSet::new();
        for t in targets {
            if is_validation_mc_supported(&t.target.mc_version)
                && seen.insert(t.target.mc_version.clone())
            {
                versions.push(t.target.mc_version);
            }
        }
    }
    versions.sort_by(|a, b| compare_mc_desc(a, b));
    versions.dedup();
    Ok(versions)
}

fn resolve_loaders(
    loader: Option<&str>,
    loaders: Option<&[String]>,
) -> Result<Vec<&'static str>, Error> {
    if loader.is_some() && loaders.is_some() {
        return Err(failure(StatusCode::BAD_REQUEST, "invalid_validation_line"));
    }
    if let Some(raw) = loader {
        let canonical =
            canonical_loader(raw).ok_or_else(|| failure(StatusCode::BAD_REQUEST, "invalid_validation_line"))?;
        return Ok(vec![canonical]);
    }
    if let Some(list) = loaders {
        if list.is_empty() {
            return Err(failure(StatusCode::BAD_REQUEST, "invalid_validation_line"));
        }
        let mut out = Vec::new();
        for raw in list {
            let canonical = canonical_loader(raw)
                .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "invalid_validation_line"))?;
            if !out.contains(&canonical) {
                out.push(canonical);
            }
        }
        return Ok(out);
    }
    Ok(LOADERS.to_vec())
}

pub(super) async fn sync(
    State(s): State<Arc<Lab>>,
    Json(q): Json<SyncRequest>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let target_loaders = resolve_loaders(q.loader.as_deref(), q.loaders.as_deref())?;
    let scope: &'static str = match q.scope.as_deref() {
        Some("all") => "all",
        Some("single") => "single",
        None => {
            if q.mc_version.is_none() && q.mc_versions.is_none() {
                "all"
            } else {
                "single"
            }
        }
        Some(_) => return Err(failure(StatusCode::BAD_REQUEST, "invalid_validation_line")),
    };

    // Backward-compatible synchronous single-line shortcut:
    // POST /sync {"mc_version": "1.20.4", "loader": "neoforge"} -> 200 {"count": N}
    if scope == "single"
        && q.mc_version.is_some()
        && q.mc_versions.is_none()
        && q.loader.is_some()
        && q.loaders.is_none()
    {
        let mc = q.mc_version.as_deref().unwrap();
        let loader = q.loader.as_deref().unwrap();
        validate_line(loader, mc)?;
        let _slot = s
            .sync
            .clone()
            .try_acquire_owned()
            .map_err(|_| failure(StatusCode::CONFLICT, "sync_in_progress"))?;
        let count = sync_line(&s, loader, mc).await?;
        return Ok((StatusCode::OK, Json(json!({"count": count}))));
    }

    let mc_list: Vec<String> = if let Some(explicit) = q.mc_versions {
        if explicit.is_empty() {
            return Err(failure(StatusCode::BAD_REQUEST, "invalid_validation_line"));
        }
        let mut deduped = Vec::new();
        for mc in explicit {
            validate_mc(&mc)?;
            if !deduped.contains(&mc) {
                deduped.push(mc);
            }
        }
        deduped.sort_by(|a, b| compare_mc_desc(a, b));
        deduped
    } else if scope == "single" {
        let Some(mc) = q.mc_version else {
            return Err(failure(StatusCode::BAD_REQUEST, "invalid_validation_line"));
        };
        validate_mc(&mc)?;
        vec![mc]
    } else {
        let enumerated = enumerate_supported_mc_versions(&s).await?;
        if enumerated.is_empty() {
            return Err(failure(
                StatusCode::BAD_GATEWAY,
                "validation_catalog_unavailable",
            ));
        }
        enumerated
    };

    let (job, _done_rx) = start_background_sync(s, mc_list, target_loaders, scope)?;
    Ok((StatusCode::ACCEPTED, Json(json!(job))))
}

/// Start an asynchronous background catalog sync job and return both the initial
/// `Job` snapshot and a oneshot receiver that resolves with the terminal status
/// (`"completed"`, `"partial"`, `"failed"`, or `"cancelled"`).
pub(super) fn start_background_sync(
    s: Arc<Lab>,
    mc_list: Vec<String>,
    target_loaders: Vec<&'static str>,
    scope: &'static str,
) -> Result<(Job, tokio::sync::oneshot::Receiver<&'static str>), Error> {
    let slot = s
        .sync
        .clone()
        .try_acquire_owned()
        .map_err(|_| failure(StatusCode::CONFLICT, "sync_in_progress"))?;

    let is_multi_mc = scope == "all" || mc_list.len() > 1;
    let effective_scope = if is_multi_mc { "all" } else { "single" };
    let display_mc = if mc_list.len() == 1 {
        mc_list[0].clone()
    } else {
        "all".into()
    };

    let mut job = Job {
        id: crate::operation_id("bridge-sync"),
        scope: effective_scope,
        mc_version: display_mc,
        mc_versions_total: mc_list.len(),
        mc_versions_completed: 0,
        current_mc_version: mc_list.first().cloned(),
        status: "running",
        lines: target_loaders
            .iter()
            .copied()
            .map(|loader| Line {
                loader,
                status: "pending",
                count: None,
                error: None,
            })
            .collect(),
    };
    let initial = job.clone();
    s.publish_sync(&job);
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();

    // No await between publishing and spawning: request cancellation cannot orphan a job.
    tokio::spawn(async move {
        let _slot = slot;
        let mut total_attempts = 0usize;
        let mut total_successes = 0usize;
        let mut loader_counts = vec![0usize; target_loaders.len()];
        let mut loader_ok = vec![0usize; target_loaders.len()];
        let mut loader_last_err: Vec<Option<String>> = vec![None; target_loaders.len()];

        for mc in &mc_list {
            job.current_mc_version = Some(mc.clone());
            if mc_list.len() > 1 {
                for line in &mut job.lines {
                    line.status = "pending";
                    line.error = None;
                }
            }
            for (idx, &loader) in target_loaders.iter().enumerate() {
                job.lines[idx].status = "running";
                if !s.publish_sync(&job) {
                    let _ = done_tx.send("cancelled");
                    return;
                }
                let lab = s.clone();
                let mc_owned = mc.clone();
                let result = tokio::spawn(async move { sync_line(&lab, loader, &mc_owned).await })
                    .await
                    .unwrap_or_else(|_| {
                        Err(failure(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "validation_sync_interrupted",
                        ))
                    });
                total_attempts += 1;
                let line = &mut job.lines[idx];
                match result {
                    Ok(count) => {
                        total_successes += 1;
                        loader_ok[idx] += 1;
                        loader_counts[idx] += count;
                        line.status = "completed";
                        line.count = Some(if mc_list.len() == 1 {
                            count
                        } else {
                            loader_counts[idx]
                        });
                    }
                    Err((_, body)) => {
                        let code = body["error"]
                            .as_str()
                            .unwrap_or("validation_sync_failed")
                            .to_owned();
                        loader_last_err[idx] = Some(code.clone());
                        line.status = "failed";
                        line.error = Some(code);
                    }
                }
            }
            job.mc_versions_completed += 1;
            if !s.publish_sync(&job) {
                let _ = done_tx.send("cancelled");
                return;
            }
        }

        if mc_list.len() > 1 {
            for (idx, line) in job.lines.iter_mut().enumerate() {
                if loader_ok[idx] == mc_list.len() {
                    line.status = "completed";
                    line.count = Some(loader_counts[idx]);
                    line.error = None;
                } else if loader_ok[idx] == 0 {
                    line.status = "failed";
                    line.count = None;
                    line.error = loader_last_err[idx].clone();
                } else {
                    line.status = "partial";
                    line.count = Some(loader_counts[idx]);
                    line.error = loader_last_err[idx].clone();
                }
            }
        }

        job.current_mc_version = None;
        job.status = if total_successes == total_attempts && total_attempts > 0 {
            "completed"
        } else if total_successes == 0 {
            "failed"
        } else {
            "partial"
        };
        s.publish_sync(&job);
        let _ = done_tx.send(job.status);
    });
    Ok((initial, done_rx))
}

pub(super) async fn sync_line(s: &Lab, loader: &str, mc: &str) -> Result<usize, Error> {
    validate_line(loader, mc)?;
    let versions_svc = s.app.server_versions();
    let builds = if versions_svc.feature_flags().await.use_local_catalog
        && versions_svc.metadata().active_generation().is_ok()
    {
        // Align Bridge validation tree strictly with the application-layer catalog rules
        // (standard releases only, >= 1.20.2 / 26.x+, exact MC dependency, and Fabric 120-hour cutoff).
        tokio::time::timeout(
            Duration::from_secs(30),
            versions_svc.list_loader_builds_for_validation(mc, loader),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| failure(StatusCode::BAD_GATEWAY, "validation_catalog_unavailable"))?
    } else {
        let mut raw =
            tokio::time::timeout(Duration::from_secs(30), s.catalog.loader_builds(loader, mc))
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or_else(|| {
                    failure(StatusCode::BAD_GATEWAY, "validation_catalog_unavailable")
                })?;
        raw.retain(|v| {
            crate::server_versions::is_standard_numeric_version(v)
                && !crate::server_versions::has_prerelease_marker(v)
        });
        raw
    };
    if builds.len() > 4096 || builds.iter().any(|v| !valid_build(v)) {
        return Err(failure(
            StatusCode::BAD_GATEWAY,
            "invalid_validation_catalog",
        ));
    }
    s.journal.sync(mc.into(), loader.into(), builds).await
}
