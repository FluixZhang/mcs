//! Display-only canonical labels. Never adds an installed target or policy edge.
use super::*;
use crate::{mod_enrichment::ProviderMatch, mod_platform::PlatformDependency, platform_dependencies::Node};

#[derive(Default)]
pub(super) struct Names {
    // None is a conflict, not permission for a later title to win.
    projects: BTreeMap<(String,String),Option<String>>,
    versions: BTreeMap<(String,String),Option<String>>,
}
fn canonical(provider: &str, id: &str) -> bool {
    if id.len() > 32 { return false; }
    crate::catalog::Provider::parse(provider).ok().is_some_and(|p| crate::catalog::query::id(p,id).is_ok())
        && (provider != "curseforge" || id.parse::<u64>().ok().is_some_and(|n| n.to_string() == id))
}
fn title(value: Option<&str>) -> Option<String> {
    let value = value.filter(|v| v.len() <= 512)?.trim();
    (!value.is_empty() && !value.chars().any(char::is_control)).then(||value.to_owned())
}
fn insert(map: &mut BTreeMap<(String,String),Option<String>>, key: (String,String), value: String, graph: &mut Edges) {
    if let Some(old) = map.get_mut(&key) {
        if old.as_ref() != Some(&value) { *old = None; }
    } else if map.len() < graph.settings.max_label_keys { map.insert(key,Some(value)); }
    else { graph.partial = true; }
}
fn node_identity(node: &Node) -> Option<(&str,Option<&str>)> {
    if node.error.is_some() || !matches!(node.status.as_str(),"resolved"|"project_only") { return None; }
    let project = node.project_id.as_deref()?;
    let provider = node.key.provider.as_str();
    if !canonical(provider,project) || !canonical(provider,&node.key.id) { return None; }
    match (provider,node.key.kind.as_str()) {
        (_,"project") if node.key.id == project && node.version_id.is_none() && node.file_id.is_none() => Some((project,None)),
        ("modrinth","version") if node.status == "resolved" && node.version_id.as_deref() == Some(&node.key.id) && node.file_id.is_none() => Some((project,Some(&node.key.id))),
        ("curseforge","file") if node.status == "resolved" && node.file_id.as_deref() == Some(&node.key.id)
            && node.version_id.as_deref().is_none_or(|id| id == node.key.id) => Some((project,Some(&node.key.id))),
        _ => None,
    }
}
impl Names {
    fn add(&mut self, provider: &str, project: &str, version: Option<&str>, name: Option<&str>, graph: &mut Edges) {
        if !canonical(provider,project) { return; }
        if let Some(name) = title(name) { insert(&mut self.projects,(provider.into(),project.into()),name,graph); }
        if let Some(version) = version.filter(|id| canonical(provider,id)) {
            insert(&mut self.versions,(provider.into(),version.into()),project.into(),graph);
        }
    }
    // Caller has already verified this cached match against the row's digest/size.
    pub(super) fn verified_match(&mut self, matched: &ProviderMatch, graph: &mut Edges) {
        let provider = matched.provider.as_str();
        let version = if provider == "curseforge" { matched.file_id.as_deref() } else { matched.version_id.as_deref() };
        self.add(provider,&matched.project_id,version,matched.title.as_deref(),graph);
        if !matched.dependency_names.is_empty() && crate::mod_enrichment::ProjectName::valid_root(matched) {
            let mut direct = std::collections::BTreeSet::new();
            for dep in matched.exact_file.as_ref().and_then(|f| f.dependencies.as_ref()).into_iter().flatten() {
                if !graph.step() { return; }
                if let Some(id) = dep.project_id.as_ref().filter(|id| canonical(provider,id)) { direct.insert(id.as_str()); }
            }
            if matched.dependency_names.len() > crate::mod_enrichment::MAX_NAMES_PER_FILE { graph.partial = true; }
            for name in matched.dependency_names.iter().take(crate::mod_enrichment::MAX_NAMES_PER_FILE) {
                if !graph.step() { return; }
                if name.provider == matched.provider && direct.contains(name.project_id.as_str()) {
                    self.add(provider,&name.project_id,None,name.name.as_deref(),graph);
                }
            }
        }
        let Some(cached) = &matched.dependency_graph else { return; };
        if cached.nodes.len() > graph.settings.max_graph_nodes { graph.partial = true; return; }
        // A graph attached to another root/version cannot supply our display data.
        let mut rooted = false;
        for node in cached.nodes.iter().take(graph.settings.max_graph_nodes) {
            if !graph.step() { return; }
            if node.key.provider == provider && node_identity(node).is_some_and(|(p,v)| p == matched.project_id && v == version && v.is_some()) { rooted = true; }
        }
        if !rooted { return; }
        for node in cached.nodes.iter().take(graph.settings.max_graph_nodes) {
            if !graph.step() { return; }
            if node.key.provider != provider { continue; }
            if let Some((project,version)) = node_identity(node) { self.add(provider,project,version,node.title.as_deref(),graph); }
        }
    }
    pub(super) fn annotate(&self, mut edge: Value, provider: &str, dep: &PlatformDependency) -> Value {
        let project = dep.project_id.as_deref().filter(|id| canonical(provider,id)).or_else(|| {
            // A version-only reference needs a unique, coherent canonical parent.
            if dep.project_id.is_some() { return None; }
            self.versions.get(&(provider.into(),dep.version_id.clone()?)).and_then(Option::as_deref)
        });
        let name = project.and_then(|id| self.projects.get(&(provider.into(),id.into()))).and_then(Option::as_deref);
        let url = project.and_then(|id| match provider {
            "modrinth" => Some(format!("https://modrinth.com/mod/{id}")),
            "curseforge" => Some(format!("https://www.curseforge.com/projects/{id}")),
            _ => None,
        });
        // Internal grouping input: a direct canonical project or a uniquely verified version parent.
        if edge["target_file"].is_null() {
            if let Some(id) = project { edge["_project_id"] = json!(id); }
        }
        edge["dependency_name"] = json!(name);
        edge["dependency_url"] = json!(url);
        edge
    }
}
