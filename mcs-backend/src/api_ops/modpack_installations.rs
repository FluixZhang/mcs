//! Read-only installed modpack inventory, deliberately independent of update checks.
use super::{ApiError, OpsState};
use crate::application::AppError;
use crate::instance::{InstanceMetadata, InstanceState, ModpackOriginInfo};
use crate::modpack::ModLoaderType;
#[cfg(test)]
use crate::modpack::ModpackProvider;
use axum::{extract::{Path, State}, Json};
use serde::Serialize;
use std::sync::Arc;

#[derive(Debug, Serialize)]
pub(super) struct InstalledModpack {
    instance_id: String,
    instance_name: String,
    version_id: String,
    version_name: String,
    mc_version: String,
    loader: Option<ModLoaderType>,
    loader_version: Option<String>,
    state: InstanceState,
    current: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct Installations {
    /// Local archives without a verified platform identity cannot be grouped by name.
    scope: &'static str,
    installations: Vec<InstalledModpack>,
}


fn select_installations(current: &InstanceMetadata, instances: &[&InstanceMetadata]) -> Installations {
    let origin = current.modpack_info.as_ref().filter(|origin| !origin.disabled);
    let project_scope = origin.is_some_and(ModpackOriginInfo::has_project_identity);
    let mut installations: Vec<_> = instances.iter().filter_map(|metadata| {
        let installed = metadata.modpack_info.as_ref().filter(|origin| !origin.disabled)?;
        let origin = origin?;
        let matches = if project_scope {
            origin.same_project(installed)
        } else {
            metadata.id == current.id
        };
        matches.then(|| InstalledModpack {
            instance_id: metadata.id.clone(),
            instance_name: metadata.name.clone(),
            version_id: installed.version_id.clone(),
            version_name: installed.version_name.clone(),
            mc_version: metadata.mc_version.clone(),
            loader: metadata.loader.clone(),
            loader_version: metadata.loader_version.clone(),
            state: metadata.state,
            current: metadata.id == current.id,
        })
    }).collect();
    // One row per instance, not per version. Never deduplicate equal version IDs.
    installations.sort_by(|a, b| b.current.cmp(&a.current)
        .then_with(|| a.instance_name.cmp(&b.instance_name))
        .then_with(|| a.instance_id.cmp(&b.instance_id)));
    Installations { scope: if project_scope { "project" } else { "current_instance" }, installations }
}

pub(super) async fn handler(
    State(state): State<Arc<OpsState>>,
    Path(id): Path<String>,
) -> Result<Json<Installations>, ApiError> {
    // Use one inventory snapshot. No platform fetch, archive inspection or update operation.
    let instances = state.app.list().await?;
    let current = instances.iter().find(|row| row.metadata.id == id).ok_or(AppError::NotFound)?;
    let metadata: Vec<_> = instances.iter().map(|row| &row.metadata).collect();
    Ok(Json(select_installations(&current.metadata, &metadata)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::types::LaunchSpec;
    use std::collections::HashMap;

    fn instance(id: &str, provider: ModpackProvider, project: &str, version: &str) -> InstanceMetadata {
        InstanceMetadata {
            id: id.into(), name: id.into(), mc_version: "1.20.1".into(),
            loader: Some(ModLoaderType::Forge), loader_version: Some("47.4.0".into()),
            instance_dir: "/unused".into(),
            launch_spec: LaunchSpec {
                working_dir: "/unused".into(), java_path: "/unused/java".into(),
                jvm_args: vec![], env: HashMap::new(),
            },
            jvm_options: None, state: InstanceState::Stopped, pid: None,
            modpack_info: Some(ModpackOriginInfo {
                provider, project_id: project.into(), project_name: "Same display name".into(),
                project_slug: None, version_id: version.into(), version_name: version.into(),
                icon_url: None, summary: None, website_url: None,
                file_hashes: HashMap::new(), disabled: false,
            }),
            created_at: "1".into(), updated_at: "1".into(),
        }
    }

    #[test]
    fn retains_every_version_and_duplicate_version_instances_only_for_exact_project() {
        let current = instance("current", ModpackProvider::CurseForge, "42", "v1");
        let duplicate = instance("duplicate", ModpackProvider::CurseForge, "42", "v1");
        let other_version = instance("older", ModpackProvider::CurseForge, "42", "v0");
        let other_provider = instance("other-provider", ModpackProvider::Modrinth, "42", "v1");
        let other_project = instance("other-project", ModpackProvider::CurseForge, "43", "v1");
        let mut disabled = instance("disabled", ModpackProvider::CurseForge, "42", "v1");
        disabled.modpack_info.as_mut().unwrap().disabled = true;
        let result = select_installations(&current, &[&other_version, &other_provider, &duplicate, &current, &disabled, &other_project]);
        assert_eq!(result.scope, "project");
        assert_eq!(result.installations.len(), 3);
        assert_eq!(result.installations[0].instance_id, "current");
        assert_eq!(result.installations.iter().filter(|row| row.version_id == "v1").count(), 2);
        let json = serde_json::to_value(result).unwrap();
        assert!(json["installations"][0].get("instance_dir").is_none());
        assert!(json["installations"][0].get("launch_spec").is_none());
    }

    #[test]
    fn unverified_local_and_missing_project_identity_do_not_merge_instances() {
        for (provider, project) in [(ModpackProvider::Local, "local"), (ModpackProvider::Modrinth, "")] {
            let current = instance("current", provider.clone(), project, "v1");
            let same_name = instance("another", provider, project, "v1");
            let result = select_installations(&current, &[&current, &same_name]);
            assert_eq!(result.scope, "current_instance");
            assert_eq!(result.installations.len(), 1);
        }
        let mut base = instance("base", ModpackProvider::Local, "vanilla", "1.20.1");
        base.modpack_info.as_mut().unwrap().disabled = true;
        assert!(select_installations(&base, &[&base]).installations.is_empty());
        base.modpack_info = None;
        assert!(select_installations(&base, &[&base]).installations.is_empty());
    }
}
