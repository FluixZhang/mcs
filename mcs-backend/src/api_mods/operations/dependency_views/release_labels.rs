use super::*;
// Display-only: pin_status, candidate selection and verdicts never consult labels.
pub(super) fn annotate(
    mut edge: Value,
    root: &crate::mod_enrichment::ProviderMatch,
    dep: &crate::mod_platform::PlatformDependency,
    target: Option<&PlatformTarget>,
) -> Value {
    use crate::mod_enrichment::{ProjectName, Provider};
    let pin = dep.version_id.as_deref();
    let local_id = target.and_then(|t| t.version.as_deref());
    let project = dep
        .project_id
        .as_deref()
        .or_else(|| target.map(|t| t.project.as_str()));
    let mr = root.provider == Provider::Modrinth && ProjectName::valid_root(root);
    let requested = pin
        .filter(|_| mr)
        .and_then(|id| root.release_labels.get(id)?.number(id, project));
    let local = target.filter(|_| mr).and_then(|t| t.matched.modrinth_release_number());
    let safe = |text: &&str| {
        ![pin, local_id, project, edge["dependency_id"].as_str()].contains(&Some(text.trim()))
    };
    let fields = (
        json!(requested.filter(safe)),
        json!(local.filter(safe)),
        json!(edge["target_version"].as_str().filter(safe)),
    );
    edge["requested_version"] = fields.0;
    edge["local_release_version"] = fields.1;
    edge["target_version"] = fields.2;
    edge
}
