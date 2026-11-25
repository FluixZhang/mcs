use super::*;
use crate::{
    bridge::artifact::{BridgeCompatibility, VerifiedTarget},
    jvm::{DefaultJvmRuleEngine, JvmRuleEngine},
    modpack::ModLoaderType,
};

impl Run {
    pub(super) fn fully_verified(&self) -> bool {
        self.status == "completed"
            && self.elapsed_ms.is_some() && self.exit_code == Some(0)
            && self.checks.len() == catalog().len()
            && catalog().iter().all(|cap| {
                self.checks.iter().any(|c| {
                    c.capability == cap.id && c.revision == cap.revision && c.status == "passed"
                })
            })
    }
}

fn unavailable(err: impl std::fmt::Display) -> Error {
    tracing::warn!(%err,"bridge relationship store unavailable");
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
        let links = tokio::task::spawn_blocking(move || store.catalog_links(&pins))
            .await
            .map_err(unavailable)?
            .map_err(unavailable)?;
        let mut index = std::collections::HashMap::<_, Vec<_>>::new();
        for (t, id) in links {
            index
                .entry((t.mc_version, t.loader, t.loader_version))
                .or_default()
                .push(id);
        }
        for t in targets {
            t.verified_artifact_ids = index
                .remove(&(
                    t.target.mc_version.clone(),
                    t.target.loader.clone(),
                    t.target.loader_version.clone(),
                ))
                .unwrap_or_default();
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
        let store = BridgeArtifactManager::existing(cfg).map_err(unavailable)?
            .ok_or_else(|| failure(StatusCode::NOT_FOUND,"unknown_validation_artifact"))?;
        Ok(Arc::new(store))
    }
    pub(super) async fn ranked_candidates(
        &self,
        t: &Target,
    ) -> Result<Vec<(Candidate, bool)>, Error> {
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
            .map(|r| {
                (
                    Candidate {
                        manifest: r.manifest,
                        source: Source::Production,
                    },
                    r.verified,
                )
            })
            .collect())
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
    let target = VerifiedTarget {
        mc_version: run.target.mc_version.clone(),
        loader: run.target.loader.clone(),
        loader_version: run.target.loader_version.clone(),
    };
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
    Ok(Json(json!({"artifact_id":id,"targets":targets})))
}
