//! Guided terrain installation: only the inspected root JAR in the reviewed plan
//! can authorize this attachment. The revision is never accepted from the client.
use super::{types::InternalPlan, validation::ArtifactValidation};
use crate::{application::AppError, instance_files::{squaremap_config, Root}};
use std::fs::File;

pub(super) fn authorized(plan: &InternalPlan, results: &[ArtifactValidation]) -> bool {
    let target = &plan.plan.target_mod;
    plan.source_batch_id.is_some()
        && target.provider.as_deref() == Some("modrinth")
        && target.project_id.as_deref() == Some(crate::catalog::SQUAREMAP_PROJECT)
        && results.iter().any(|r| r.file_name == target.file_name && r.metadata.mod_id.as_deref() == Some("squaremap"))
        && plan.artifacts.iter().any(|a| !a.is_dependency && a.file_name == target.file_name)
}

pub(super) fn blocked_view(reason: &str) -> serde_json::Value {
    serde_json::json!({"path":"squaremap/config.yml", "action":"blocked", "changes":[], "reason":reason})
}

pub(super) fn preview(fd: &File) -> Result<squaremap_config::Preview, String> {
    let root = Root::new(fd.try_clone().map_err(|e| e.to_string())?).map_err(|e| e.1.to_string())?;
    squaremap_config::preview(&root).map_err(|e| e.1.to_string())
}

/// Called only under mod_files_write, after a durable journal is present. Roll
/// back the configuration on *any* JAR publication/journal failure. Never remove
/// a partially installed JAR outside the existing explicit recovery policy.
pub(super) fn publish<T>(fd: &File, revision: Option<&str>, jars: impl FnOnce() -> Result<T, AppError>) -> Result<T, AppError> {
    let Some(revision) = revision else { return jars(); };
    let root = Root::new(fd.try_clone().map_err(|e| AppError::Invalid(e.to_string()))?).map_err(|e| AppError::Invalid(e.1.into()))?;
    let undo = squaremap_config::apply(&root, revision).map_err(|e| AppError::Conflict(e.1.into()))?;
    match jars() {
        Ok(value) => Ok(value),
        Err(failure) => {
            squaremap_config::rollback(&root, undo).map_err(|e| AppError::Conflict(format!("{failure}；地图配置未能回滚，请核对 squaremap/config.yml：{}", e.1)))?;
            Err(failure)
        }
    }
}
