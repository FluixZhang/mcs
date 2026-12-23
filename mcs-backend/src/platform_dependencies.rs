//! Bounded, cached-by-caller platform dependency graphs. Never picks a latest
//! version for a project link, and never downloads/executes a dependency Jar.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use serde::{Deserialize, Serialize};
use futures_util::StreamExt;
use crate::{mod_enrichment::ProviderMatch, mod_platform::{PlatformDependency, DependencyKind}};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Key { pub provider: String, pub kind: String, pub id: String }
impl Key {
    pub fn valid(&self) -> bool { matches!(self.provider.as_str(), "modrinth" | "curseforge") && matches!(self.kind.as_str(), "version" | "file" | "project") && !self.id.is_empty() && self.id.len() <= 128 && self.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub key: Key, pub project_id: Option<String>, pub version_id: Option<String>, pub file_id: Option<String>,
    pub title: Option<String>, pub dependencies: Option<Vec<PlatformDependency>>, pub status: String, pub error: Option<String>,
}
impl Node {
    pub fn from_match(m: &ProviderMatch) -> Option<Self> {
        let (kind, id) = match m.provider { crate::mod_enrichment::Provider::Modrinth => ("version", m.version_id.as_ref()?), crate::mod_enrichment::Provider::CurseForge => ("file", m.file_id.as_ref()?) };
        Some(Self { key: Key { provider: m.provider.as_str().into(), kind: kind.into(), id: id.clone() }, project_id: Some(m.project_id.clone()), version_id: m.version_id.clone(), file_id: m.file_id.clone(), title: m.title.clone(), dependencies: m.exact_file.as_ref().and_then(|f| f.dependencies.clone()), status: "resolved".into(), error: None })
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge { pub from: Key, pub to: Key, pub relation: DependencyKind, pub depth: usize }
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Graph {
    pub nodes: Vec<Node>, pub edges: Vec<Edge>, pub complete: bool, pub cycles: usize, pub queries: usize, pub warnings: Vec<String>,
    pub conflicts: usize,
}
#[async_trait::async_trait]
pub trait Lookup: Send + Sync { async fn lookup(&self, key: &Key) -> Result<Node, String>; }
#[derive(Debug, Clone)]
pub struct Budget { pub depth: usize, pub nodes: usize, pub queries: usize, pub concurrency: usize, pub report_nodes: usize, pub seconds: u64 }
impl Default for Budget { fn default() -> Self { Self { depth: 8, nodes: 2048, queries: 128, concurrency: 4, report_nodes: 64, seconds: 120 } } }
fn dependency_key(provider: &str, dep: &PlatformDependency) -> Option<Key> {
    let (kind, id) = if let Some(id) = &dep.version_id { (if provider == "curseforge" { "file" } else { "version" }, id) } else { ("project", dep.project_id.as_ref()?) };
    Some(Key { provider: provider.into(), kind: kind.into(), id: id.clone() })
}
fn canonical(key: Key, aliases: &BTreeMap<(String, String), BTreeSet<Key>>) -> Key {
    if key.kind == "project" {
        if let Some(versions) = aliases.get(&(key.provider.clone(), key.id.clone())).filter(|v| v.len() == 1) { return versions.first().unwrap().clone() }
    }
    key
}
fn outgoing(node: &Node, aliases: &BTreeMap<(String, String), BTreeSet<Key>>) -> Vec<(Key, DependencyKind)> {
    node.dependencies.iter().flatten().filter_map(|dep| dependency_key(&node.key.provider, dep).map(|key| (canonical(key, aliases), dep.kind.clone()))).collect()
}
fn count_cycles(edges: &[Edge]) -> usize {
    fn walk(key: &Key, adjacency: &BTreeMap<Key, Vec<Key>>, colors: &mut BTreeMap<Key, u8>) -> usize {
        match colors.get(key) { Some(1) => return 1, Some(2) => return 0, _ => () }
        colors.insert(key.clone(), 1);
        let count = adjacency.get(key).into_iter().flatten().map(|child| walk(child, adjacency, colors)).sum();
        colors.insert(key.clone(), 2); count
    }
    let mut adjacency: BTreeMap<Key, Vec<Key>> = BTreeMap::new();
    for edge in edges { adjacency.entry(edge.from.clone()).or_default().push(edge.to.clone()); }
    let mut colors = BTreeMap::new();
    adjacency.keys().map(|key| walk(key, &adjacency, &mut colors)).sum()
}
/// Roots come from exact installed file/version matches. Project-only references
/// may reuse a unique installed version, otherwise they remain unversioned.
pub async fn resolve(lookup: &dyn Lookup, roots: &[ProviderMatch], budget: Budget) -> BTreeMap<Key, Graph> {
    let mut nodes = BTreeMap::new();
    let mut aliases: BTreeMap<(String, String), BTreeSet<Key>> = BTreeMap::new();
    let mut root_keys = BTreeSet::new();
    for root in roots.iter().take(budget.nodes) {
        if let Some(node) = Node::from_match(root).filter(|n| n.key.valid()) {
            if let Some(project) = &node.project_id { aliases.entry((node.key.provider.clone(), project.clone())).or_default().insert(node.key.clone()); }
            root_keys.insert(node.key.clone()); nodes.insert(node.key.clone(), node);
        }
    }
    // Reuse successful node evidence from durable parent reports. Do not seed
    // errors: a later explicit refresh must be able to recover them.
    for root in roots {
        if let Some(graph) = &root.dependency_graph {
            for node in &graph.nodes {
                if nodes.len() < budget.nodes && node.error.is_none() && node.key.valid() && (node.dependencies.is_some() || node.status == "project_only") { nodes.entry(node.key.clone()).or_insert_with(|| node.clone()); }
            }
        }
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(budget.seconds);
    let mut discovered = root_keys.clone();
    let mut frontier: Vec<Key> = root_keys.iter().cloned().collect();
    let mut queries = 0;
    let mut truncated = false;
    for _ in 0..budget.depth {
        let mut next = BTreeSet::new();
        // Walk known nodes too: most CF project edges resolve to another already
        // matched installed file and require no remote request.
        for key in &frontier {
            if let Some(node) = nodes.get(key) {
                for (child, _) in outgoing(node, &aliases) {
                    if !child.valid() { truncated = true; continue }
                    if discovered.len() >= budget.nodes && !discovered.contains(&child) { truncated = true; continue }
                    if discovered.insert(child.clone()) { next.insert(child); }
                }
            }
        }
        if next.is_empty() { break }
        let wanted: Vec<_> = next.iter().filter(|k| !nodes.contains_key(*k)).cloned().collect();
        let remaining = budget.queries.saturating_sub(queries);
        truncated |= wanted.len() > remaining;
        let wanted: Vec<_> = wanted.into_iter().take(remaining).collect();
        queries += wanted.len();
        let fetched = futures_util::stream::iter(wanted.into_iter().map(|key| async move {
            // An unversioned project lookup cannot tell which dependency Jar is
            // needed. Keep the relationship and use installed/file metadata;
            // don't spend requests fetching titles that do not resolve it.
            let result = if key.kind == "project" {
                Ok(Node { key: key.clone(), project_id: Some(key.id.clone()), version_id: None, file_id: None, title: None, dependencies: None, status: "project_only".into(), error: None })
            } else { tokio::time::timeout_at(deadline, lookup.lookup(&key)).await.unwrap_or_else(|_| Err("依赖查询超时".into())) };
            let node = match result {
                Ok(node) if node.key == key => node,
                Ok(_) => Node { key: key.clone(), project_id: None, version_id: None, file_id: None, title: None, dependencies: None, status: "unavailable".into(), error: Some("平台返回了不同的项目/版本标识".into()) },
                Err(error) => Node { key: key.clone(), project_id: None, version_id: None, file_id: None, title: None, dependencies: None, status: "unavailable".into(), error: Some(error.chars().take(512).collect()) },
            }; (key, node)
        })).buffer_unordered(budget.concurrency.clamp(1, 8)).collect::<Vec<_>>().await;
        for (key, node) in fetched { nodes.insert(key, node); }
        frontier = next.into_iter().collect();
    }
    let mut reports = BTreeMap::new();
    for root in root_keys {
        let mut report = Graph { complete: !truncated, queries, ..Default::default() };
        let mut queue = VecDeque::from([(root.clone(), 0usize, vec![root.clone()])]);
        let mut visited = BTreeSet::new();
        while let Some((key, depth, path)) = queue.pop_front() {
            if !visited.insert(key.clone()) { continue }
            if report.nodes.len() >= budget.report_nodes { report.complete = false; report.warnings.push("依赖展示达到节点预算，未继续展开".into()); break }
            let Some(node) = nodes.get(&key) else { report.complete = false; report.warnings.push("依赖达到查询/节点/深度预算或暂不可用；未推断为缺失".into()); continue };
            let mut displayed = node.clone();
            if displayed.dependencies.as_ref().is_some_and(|deps| deps.len() > 16) {
                displayed.dependencies = None; report.complete = false;
                report.warnings.push("单节点依赖超过缓存展示预算；完整直接关系仍保留在精确文件事实中".into());
            }
            report.nodes.push(displayed);
            if node.status != "resolved" || node.dependencies.is_none() { report.complete = false; }
            if node.dependencies.is_none() && node.status == "resolved" { report.warnings.push("平台版本未返回完整依赖字段，未当作无依赖".into()); }
            if node.status == "project_only" { report.warnings.push("仅提供项目关系且没有唯一已安装版本：已读取项目信息，未擅自选择最新版或虚构版本约束".into()); }
            if let Some(error) = &node.error { report.warnings.push(error.clone()); }
            for (child, relation) in outgoing(node, &aliases) {
                if report.edges.len() >= 256 { report.complete = false; report.warnings.push("依赖关系达到展示预算，剩余关系保持未知".into()); break }
                report.edges.push(Edge { from: key.clone(), to: child.clone(), relation, depth: depth + 1 });
                if let Some(actual) = nodes.get(&child).and_then(|n| n.project_id.as_ref()) {
                    let conflicting = node.dependencies.iter().flatten().any(|dep| dep.version_id.as_ref() == Some(&child.id) && dep.project_id.as_ref().is_some_and(|wanted| wanted != actual));
                    if conflicting { report.complete = false; report.conflicts += 1; report.warnings.push("平台依赖的项目和精确版本归属冲突；不使用该关系判缺失或禁用".into()); continue }
                }
                if path.contains(&child) { report.cycles += 1; continue }
                if depth + 1 >= budget.depth { report.complete = false; report.warnings.push("已达到递归深度上限，剩余关系保持未知".into()); continue }
                let mut child_path = path.clone(); child_path.push(child.clone()); queue.push_back((child, depth + 1, child_path));
            }
        }
        report.cycles = count_cycles(&report.edges);
        if report.cycles > 0 { report.warnings.push("依赖图存在循环，已去重停止重复展开；循环本身不判为错误".into()); }
        report.warnings.sort(); report.warnings.dedup(); reports.insert(root, report);
    }
    reports
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, atomic::{AtomicUsize, Ordering}};
    struct Fake { rows: BTreeMap<Key, Node>, calls: Mutex<Vec<Key>>, active: AtomicUsize, peak: AtomicUsize }
    #[async_trait::async_trait]
    impl Lookup for Fake {
        async fn lookup(&self, key: &Key) -> Result<Node, String> {
            self.calls.lock().unwrap().push(key.clone());
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1; self.peak.fetch_max(active, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            self.rows.get(key).cloned().ok_or_else(|| "模拟平台不可用，不当作缺失".into())
        }
    }
    fn key(id: &str) -> Key { Key { provider: "modrinth".into(), kind: "version".into(), id: id.into() } }
    fn dep(id: &str) -> PlatformDependency { PlatformDependency { project_id: None, version_id: Some(id.into()), kind: DependencyKind::Required } }
    fn node(id: &str, dependencies: Vec<PlatformDependency>) -> Node { Node { key: key(id), project_id: Some(format!("project-{id}")), version_id: Some(id.into()), file_id: None, title: None, dependencies: Some(dependencies), status: "resolved".into(), error: None } }
    fn root(deps: Vec<PlatformDependency>) -> ProviderMatch { ProviderMatch { provider: crate::mod_enrichment::Provider::Modrinth, project_id: "root-project".into(), version_id: Some("root".into()), exact_file: Some(crate::mod_platform::ExactFileMetadata { dependencies: Some(deps), ..Default::default() }), ..Default::default() } }
    fn fake(nodes: Vec<Node>) -> Fake { Fake { rows: nodes.into_iter().map(|n| (n.key.clone(), n)).collect(), calls: Mutex::new(vec![]), active: AtomicUsize::new(0), peak: AtomicUsize::new(0) } }
    #[tokio::test]
    async fn recursive_graph_deduplicates_cycles_and_is_concurrent_bounded_and_reusable() {
        let backend = fake(vec![node("a", vec![dep("b")]), node("b", vec![dep("a")]), node("c", vec![])]);
        let mut root = root(vec![dep("a"), dep("b"), dep("c")]);
        let reports = resolve(&backend, &[root.clone()], Budget { concurrency: 2, ..Default::default() }).await;
        let graph = &reports[&key("root")];
        assert!(graph.complete); assert!(graph.cycles > 0); assert_eq!(backend.calls.lock().unwrap().len(), 3);
        assert_eq!(backend.peak.load(Ordering::SeqCst), 2);
        root.dependency_graph = Some(graph.clone());
        let cached = fake(vec![]); let reports = resolve(&cached, &[root], Budget::default()).await;
        assert!(reports[&key("root")].complete); assert!(cached.calls.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn project_only_never_selects_latest_and_failures_and_budgets_remain_unknown() {
        let project = Key { provider: "modrinth".into(), kind: "project".into(), id: "unversioned".into() };
        let backend = fake(vec![Node { key: project.clone(), project_id: Some(project.id.clone()), version_id: None, file_id: None, title: Some("Project".into()), dependencies: None, status: "project_only".into(), error: None }]);
        let root = root(vec![PlatformDependency { project_id: Some(project.id.clone()), version_id: None, kind: DependencyKind::Optional }, dep("missing")]);
        let reports = resolve(&backend, std::slice::from_ref(&root), Budget::default()).await;
        assert!(!reports[&key("root")].complete);
        assert!(reports[&key("root")].nodes.iter().find(|n| n.key == project).unwrap().version_id.is_none());
        let limited = fake(vec![]); let result = resolve(&limited, &[root], Budget { queries: 0, ..Default::default() }).await;
        assert!(!result[&key("root")].complete); assert!(limited.calls.lock().unwrap().is_empty());
    }
}
