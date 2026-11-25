use super::*;

pub(super) const LOADERS: [&str; 3] = ["forge", "fabric", "neoforge"];

// Omission selects a job; an explicit null must not silently broaden a line request.
pub(super) fn optional_loader<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

#[derive(Clone, Serialize)]
pub(super) struct Job {
    id: String,
    mc_version: String,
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

    /// Serialize each line claim with cancellation. Never start a new upstream
    /// request after cancel was acknowledged; keep any committed line intact.
    fn publish_sync(&self, job: &Job) -> bool {
        let mut slot = self.latest_sync.lock().unwrap();
        if slot.as_ref().is_some_and(|j| j.id == job.id && j.status == "cancelling") {
            let mut stopped = job.clone();
            stopped.status = "cancelled";
            for line in &mut stopped.lines {
                if matches!(line.status, "pending" | "running") { line.status = "cancelled"; }
            }
            *slot = Some(stopped);
            false
        } else {
            *slot = Some(job.clone());
            true
        }
    }
}

pub(super) async fn cancel(
    State(s): State<Arc<Lab>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Json<Value>, Error> {
    let mut slot = s.latest_sync.lock().unwrap();
    let job = slot.as_mut().filter(|j| j.id == id)
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "unknown_sync_job"))?;
    match job.status {
        "running" => job.status = "cancelling",
        "cancelling" | "cancelled" => (),
        _ => return Err(failure(StatusCode::CONFLICT, "sync_already_finished")),
    }
    Ok(Json(json!(job)))
}
pub(super) async fn sync(
    State(s): State<Arc<Lab>>,
    Json(q): Json<SyncRequest>,
) -> Result<(StatusCode, Json<Value>), Error> {
    if let Some(loader) = &q.loader {
        validate_line(loader, &q.mc_version)?;
    } else {
        validate_mc(&q.mc_version)?;
    }
    let slot = s
        .sync
        .clone()
        .try_acquire_owned()
        .map_err(|_| failure(StatusCode::CONFLICT, "sync_in_progress"))?;
    if let Some(loader) = q.loader {
        let count = sync_line(&s, &loader, &q.mc_version).await?;
        return Ok((StatusCode::OK, Json(json!({"count":count}))));
    }
    let mut job = Job {
        id: crate::operation_id("bridge-sync"),
        mc_version: q.mc_version,
        status: "running",
        lines: LOADERS
            .into_iter()
            .map(|loader| Line {
                loader,
                status: "pending",
                count: None,
                error: None,
            })
            .collect(),
    };
    let accepted = Json(json!(job));
    s.publish_sync(&job);
    // No await between publishing and spawning: request cancellation cannot orphan a job.
    tokio::spawn(async move {
        let _slot = slot;
        for (idx, loader) in LOADERS.into_iter().enumerate() {
            job.lines[idx].status = "running";
            if !s.publish_sync(&job) { return; }
            let lab = s.clone();
            let mc = job.mc_version.clone();
            let result = tokio::spawn(async move { sync_line(&lab, loader, &mc).await })
                .await
                .unwrap_or_else(|_| {
                    Err(failure(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "validation_sync_interrupted",
                    ))
                });
            let line = &mut job.lines[idx];
            match result {
                Ok(count) => {
                    line.status = "completed";
                    line.count = Some(count);
                }
                Err((_, body)) => {
                    line.status = "failed";
                    line.error = Some(
                        body["error"]
                            .as_str()
                            .unwrap_or("validation_sync_failed")
                            .into(),
                    );
                }
            }
        }
        let successes = job.lines.iter().filter(|line| line.count.is_some()).count();
        job.status = if successes == LOADERS.len() {
            "completed"
        } else if successes == 0 {
            "failed"
        } else {
            "partial"
        };
        s.publish_sync(&job);
    });
    Ok((StatusCode::ACCEPTED, accepted))
}

async fn sync_line(s: &Lab, loader: &str, mc: &str) -> Result<usize, Error> {
    let versions_svc = s.app.server_versions();
    let builds = if versions_svc.feature_flags().await.use_local_catalog
        && versions_svc.metadata().active_generation().is_ok()
    {
        // Align Bridge validation tree strictly with the application-layer catalog rules
        // (standard releases only, exact MC dependency, and Fabric 120-hour cutoff).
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
