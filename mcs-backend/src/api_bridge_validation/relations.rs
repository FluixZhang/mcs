use super::*;
use crate::{
    bridge::artifact::{BridgeCompatibility, EvidenceKind, VerifiedTarget},
    jvm::{DefaultJvmRuleEngine, JvmRuleEngine},
    modpack::ModLoaderType,
};

impl Run {
    pub(super) fn fully_verified(&self) -> bool {
        self.status == "completed"
            && self.elapsed_ms.is_some()
            && self.exit_code == Some(0)
            && self.checks.len() == catalog().len()
            && catalog().iter().all(|cap| {
                self.checks.iter().any(|c| {
                    c.capability == cap.id && c.revision == cap.revision && c.status == "passed"
                })
            })
    }
}

pub(super) struct RankedCandidate {
    pub(super) candidate: Candidate,
    pub(super) verified: bool,
    pub(super) optimistic_verified: bool,
}

fn unavailable(err: impl std::fmt::Display) -> Error {
    tracing::warn!(%err, "bridge relationship store unavailable");
    failure(
        StatusCode::SERVICE_UNAVAILABLE,
        "bridge_relations_unavailable",
    )
}

impl Lab {
    pub(super) async fn attach_catalog_links(
        &self,
        inventory: &[Candidate],
        targets: &mut [CatalogTarget],
    ) -> Result<(), Error> {
        let pins = inventory
            .iter()
            .filter(|c| matches!(c.source, Source::Production))
            .map(|c| (c.manifest.artifact_id.clone(), c.manifest.sha256.clone()))
            .collect();
        let store = self.app.bridge_store();
        let mut grouped = tokio::task::spawn_blocking(move || store.catalog_links_with_kind(&pins))
            .await
            .map_err(unavailable)?
            .map_err(unavailable)?;

        for t in targets {
            let key = (
                t.target.mc_version.clone(),
                t.target.loader.clone(),
                t.target.loader_version.clone(),
            );
            let links = grouped.remove(&key).unwrap_or_default();
            let mut direct_ids: Vec<String> = Vec::new();
            let mut optimistic_ids: Vec<String> = Vec::new();
            let mut optimistic_evidence: Vec<OptimisticEvidenceLink> = Vec::new();

            for link in links {
                match link.kind {
                    EvidenceKind::Direct => {
                        if !direct_ids.contains(&link.artifact_id) {
                            direct_ids.push(link.artifact_id);
                        }
                    }
                    EvidenceKind::Optimistic => {
                        if !optimistic_ids.contains(&link.artifact_id) {
                            optimistic_ids.push(link.artifact_id.clone());
                        }
                        if let Some(bounds) = link.optimistic_bounds {
                            optimistic_evidence.push(OptimisticEvidenceLink {
                                artifact_id: link.artifact_id,
                                low: bounds.low,
                                high: bounds.high,
                            });
                        }
                    }
                }
            }

            // Never conflate direct & optimistic IDs: if an artifact is directly verified,
            // omit it from optimistic lists.
            optimistic_ids.retain(|id| !direct_ids.contains(id));
            optimistic_evidence.retain(|ev| !direct_ids.contains(&ev.artifact_id));

            direct_ids.sort();
            optimistic_ids.sort();
            optimistic_evidence.sort_by(|a, b| a.artifact_id.cmp(&b.artifact_id));

            t.verified_artifact_ids = direct_ids;
            t.optimistic_artifact_ids = optimistic_ids;
            t.optimistic_evidence = optimistic_evidence;
        }
        Ok(())
    }

    async fn evidence_store(&self, source: Source) -> Result<Arc<BridgeArtifactManager>, Error> {
        if matches!(source, Source::Production) {
            return Ok(self.app.bridge_store());
        }
        let mut cfg = BridgeArtifactConfig::from_store(
            self.app.config_store().as_ref(),
            self.app.config().data_root(),
        )
        .await
        .map_err(unavailable)?;
        cfg.store_dir = Source::Lab.store(self.app.config().data_root());
        let store = BridgeArtifactManager::existing(cfg)
            .map_err(unavailable)?
            .ok_or_else(|| failure(StatusCode::NOT_FOUND, "unknown_validation_artifact"))?;
        Ok(Arc::new(store))
    }

    pub(super) async fn ranked_candidates(&self, t: &Target) -> Result<Vec<RankedCandidate>, Error> {
        let loader = match t.loader.as_str() {
            "forge" => ModLoaderType::Forge,
            "neoforge" => ModLoaderType::NeoForge,
            "fabric" => ModLoaderType::Fabric,
            _ => return Err(failure(StatusCode::BAD_REQUEST, "invalid_validation_line")),
        };
        let major = DefaultJvmRuleEngine::new()
            .resolve_requirement(&t.mc_version, Some(loader))
            .map_err(unavailable)?
            .recommended_major;
        let target = BridgeCompatibility {
            mc_version: t.mc_version.clone(),
            loader,
            loader_version: t.loader_version.clone(),
            java_major: major,
            protocol: 1,
        };
        let store = self.app.bridge_store();
        let ranked = tokio::task::spawn_blocking(move || store.ranked_files(&target))
            .await
            .map_err(unavailable)?
            .map_err(unavailable)?;
        Ok(ranked
            .into_iter()
            .map(|r| RankedCandidate {
                candidate: Candidate {
                    manifest: r.manifest,
                    source: Source::Production,
                },
                verified: r.verified,
                optimistic_verified: r.optimistic_verified,
            })
            .collect())
    }

    pub(super) async fn direct_verified_artifact(
        &self,
        t: &Target,
    ) -> Result<Option<(String, String)>, Error> {
        let store = self.app.bridge_store();
        let mc = t.mc_version.clone();
        let loader = t.loader.clone();
        let build = t.loader_version.clone();
        tokio::task::spawn_blocking(move || store.direct_verified_artifact(&mc, &loader, &build))
            .await
            .map_err(unavailable)?
            .map_err(unavailable)
    }

    pub(super) async fn has_direct_evidence(
        &self,
        id: &str,
        sha: &str,
        t: &Target,
    ) -> Result<bool, Error> {
        let store = self.app.bridge_store();
        let id = id.to_owned();
        let sha = sha.to_owned();
        let mc = t.mc_version.clone();
        let loader = t.loader.clone();
        let build = t.loader_version.clone();
        tokio::task::spawn_blocking(move || store.has_direct_evidence(&id, &sha, &mc, &loader, &build))
            .await
            .map_err(unavailable)?
            .map_err(unavailable)
    }

    pub(super) async fn record_optimistic_evidence(
        &self,
        id: &str,
        sha: &str,
        targets: &[Target],
        low: &str,
        high: &str,
    ) -> Result<usize, Error> {
        if targets.is_empty() {
            return Ok(0);
        }
        let store = self.app.bridge_store();
        let id = id.to_owned();
        let sha = sha.to_owned();
        let low = low.to_owned();
        let high = high.to_owned();
        let vt: Vec<VerifiedTarget> = targets
            .iter()
            .filter(|t| {
                !optimistic::is_known_bad_optimistic_target(
                    &t.mc_version,
                    &t.loader,
                    &t.loader_version,
                )
            })
            .map(|t| {
                VerifiedTarget::optimistic(
                    t.mc_version.clone(),
                    t.loader.clone(),
                    t.loader_version.clone(),
                    low.clone(),
                    high.clone(),
                )
            })
            .collect();
        if vt.is_empty() {
            return Ok(0);
        }
        tokio::task::spawn_blocking(move || {
            store.record_optimistic_evidence(&id, &sha, &vt, &low, &high)
        })
        .await
        .map_err(unavailable)?
        .map_err(unavailable)
    }

    pub(super) async fn replace_passed_with_optimistic_evidence(
        &self,
        id: &str,
        sha: &str,
        targets: &[Target],
        low: &str,
        high: &str,
    ) -> Result<usize, Error> {
        if targets.is_empty() {
            return Ok(0);
        }
        let store = self.app.bridge_store();
        let id = id.to_owned();
        let sha = sha.to_owned();
        let low = low.to_owned();
        let high = high.to_owned();
        let vt: Vec<VerifiedTarget> = targets
            .iter()
            .filter(|t| {
                !optimistic::is_known_bad_optimistic_target(
                    &t.mc_version,
                    &t.loader,
                    &t.loader_version,
                )
            })
            .map(|t| {
                VerifiedTarget::optimistic(
                    t.mc_version.clone(),
                    t.loader.clone(),
                    t.loader_version.clone(),
                    low.clone(),
                    high.clone(),
                )
            })
            .collect();
        if vt.is_empty() {
            return Ok(0);
        }
        tokio::task::spawn_blocking(move || {
            store.replace_passed_with_optimistic_evidence(&id, &sha, &vt, &low, &high)
        })
        .await
        .map_err(unavailable)?
        .map_err(unavailable)
    }

    pub(super) async fn remove_other_passed_evidence(
        &self,
        keep_id: &str,
        keep_sha: &str,
        t: &Target,
    ) -> Result<(), Error> {
        let store = self.app.bridge_store();
        let keep_id = keep_id.to_owned();
        let keep_sha = keep_sha.to_owned();
        let mc = t.mc_version.clone();
        let loader = t.loader.clone();
        let build = t.loader_version.clone();
        tokio::task::spawn_blocking(move || {
            store.remove_other_passed_evidence(&keep_id, &keep_sha, &mc, &loader, &build)
        })
        .await
        .map_err(unavailable)?
        .map_err(unavailable)
    }

    pub(super) async fn record_relation(&self, run: &Run) -> Result<(), Error> {
        // Seed/preparation failures, interruptions and worker panics are not observations.
        if !matches!(run.status.as_str(), "failed" | "completed") || run.elapsed_ms.is_none() {
            return Ok(());
        }
        let store = self
            .evidence_store(run.source.unwrap_or(Source::Production))
            .await?;
        publish(store, run).await
    }
}

pub(super) async fn publish(store: Arc<BridgeArtifactManager>, run: &Run) -> Result<(), Error> {
    let target = VerifiedTarget::direct(
        run.target.mc_version.clone(),
        run.target.loader.clone(),
        run.target.loader_version.clone(),
    );
    let id = run.artifact_id.clone();
    let sha = run.sha256.clone();
    let passed = run.fully_verified();
    tokio::task::spawn_blocking(move || store.record_evidence(&id, &sha, &target, passed))
        .await
        .map_err(unavailable)?
        .map_err(unavailable)
}

pub(super) async fn targets(
    State(s): State<Arc<Lab>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Json<Value>, Error> {
    if !safe_artifact_id(&id) {
        return Err(failure(StatusCode::BAD_REQUEST, "invalid_artifact_id"));
    }
    let candidate = s
        .inventory()
        .await?
        .into_iter()
        .find(|c| c.manifest.artifact_id == id)
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "unknown_validation_artifact"))?;
    let store = s.evidence_store(candidate.source).await?;
    let targets = tokio::task::spawn_blocking(move || store.verified_targets(&candidate.manifest))
        .await
        .map_err(unavailable)?
        .map_err(unavailable)?;
    Ok(Json(json!({"artifact_id": id, "targets": targets})))
}
