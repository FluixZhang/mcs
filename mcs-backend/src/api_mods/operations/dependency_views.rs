//! Read-only projection of direct relations declared by hash-verified Modrinth releases.
use crate::relation_settings::RelationSettings;
use crate::{
    mod_platform::{verified_file_facts, DependencyKind},
    mod_scanner::CachedFile,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Clone)]
struct Target {
    file: String,
    version: Option<String>,
    enabled: bool,
}
#[derive(Clone)]
struct PlatformTarget<'a> {
    row: &'a CachedFile,
    matched: &'a crate::mod_enrichment::ProviderMatch,
    target: Target,
    project: String,
    version: Option<String>,
}
#[derive(Default)]
struct Edges {
    settings: RelationSettings,
    rows: Vec<Value>,
    keys: BTreeSet<String>,
    work: usize,
    bytes: usize,
    partial: bool,
    issues: BTreeMap<String, BTreeSet<String>>,
}
impl Edges {
    fn note(&mut self, file: &str, reason: &str) {
        let issues = self.issues.entry(file.to_owned()).or_default();
        if issues.len() < 6 {
            issues.insert(reason.chars().take(200).collect());
        }
    }
    fn step(&mut self) -> bool {
        if self.work >= self.settings.max_work {
            self.partial = true;
            false
        } else {
            self.work += 1;
            true
        }
    }
    fn add(&mut self, edge: Value) {
        if !self.step() {
            return;
        }
        let key = json!([
            edge["source_file"],
            edge["target_file"],
            edge["dependency_id"],
            edge["source"],
            edge["kind"],
            edge["version_range"],
            edge["target_version"],
            edge["target_release_id"]
        ])
        .to_string();
        if self.keys.contains(&key) {
            return;
        }
        // Reserve both serialized directions before publishing either of them.
        let bytes = edge.to_string().len().saturating_mul(2);
        if self.rows.len() >= self.settings.max_edges
            || self.bytes.saturating_add(bytes) > self.settings.max_bytes
        {
            self.partial = true;
            return;
        }
        self.bytes += bytes;
        self.keys.insert(key);
        self.rows.push(edge);
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pin {
    Project,
    Exact,
    DifferentId,
    DifferentFile,
    Unknown,
}

// Another release may publish the same bytes. Only compare with verified
// witnesses of the requested release, never its title or loader version.
fn pin_status(
    target: &PlatformTarget,
    pin: Option<&str>,
    witnesses: &[PlatformTarget],
    graph: &mut Edges,
) -> Pin {
    let Some(pin) = pin else { return Pin::Project };
    if target.version.as_deref() == Some(pin) {
        return Pin::Exact;
    }
    let mut same = false;
    let mut different = false;
    for w in witnesses {
        if !graph.step() {
            return Pin::Unknown;
        }
        if w.project != target.project {
            return Pin::Unknown;
        }
        let cmp = compare_files(target.row, w.row);
        if cmp == Some(true) {
            same = true;
        } else if cmp == Some(false)
            && w.matched
                    .exact_file
                    .as_ref()
                    .and_then(|f| f.release_file_count)
                    == Some(1)
        {
            different = true;
        }
    }
    match (same, different) {
        (true, false) => Pin::Exact,
        (false, true) => Pin::DifferentFile,
        (true, true) => Pin::Unknown,
        (false, false) => Pin::DifferentId,
    }
}
// Both rows have independently passed verified_file_facts. Check every
// common strong digest (including a locally available stronger digest).
fn compare_files(a: &CachedFile, b: &CachedFile) -> Option<bool> {
    if a.size != b.size {
        return Some(false);
    }
    let mut common = false;
    for (x, y, len) in [
        (&a.hashes.sha512, &b.hashes.sha512, 128),
        (&a.hashes.sha256, &b.hashes.sha256, 64),
        (&a.hashes.sha1, &b.hashes.sha1, 40),
    ] {
        if x.is_empty() || y.is_empty() {
            continue;
        }
        if ![x, y]
            .iter()
            .all(|h| h.len() == len && h.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            return None;
        }
        if !x.eq_ignore_ascii_case(y) {
            return Some(false);
        }
        common = true;
    }
    common.then_some(true)
}
fn relation(
    from: &str,
    source_enabled: bool,
    target: Option<&Target>,
    id: &str,
    source: &str,
    kind: &str,
    pin: Pin,
) -> Value {
    let (status, label) = match target {
        _ if kind == "incompatible" && !source_enabled => ("no_problem", "声明冲突的模组已停用"),
        None if kind == "optional" => ("no_problem", "暂未找到对应模组，此项为可选依赖"),
        None if kind == "incompatible" => ("no_problem", "暂未匹配到声明的冲突对象"),
        None if matches!(kind, "embedded" | "include") => {
            ("no_problem", "未匹配到独立文件，是否随包提供尚未确认")
        }
        None if kind == "tool" => ("no_problem", "暂未匹配到对应工具文件"),
        None => ("unknown", "暂未找到对应模组，是否已提供尚不确定"),
        Some(t) if kind == "incompatible" && !t.enabled => ("no_problem", "声明的冲突对象已停用"),
        Some(_) if kind == "incompatible" && pin == Pin::DifferentId => ("no_problem", "未匹配到声明的冲突发布版本"),
        Some(_) if kind == "unknown" => ("unknown", "依赖关系类型尚不明确"),
        Some(_) if pin == Pin::Unknown => ("unknown", "平台文件证据不足或不一致"),
        Some(_) if pin == Pin::DifferentId => (
            "release_id_mismatch",
            "本地文件对应的是另一个发布版本",
        ),
        Some(_) if pin == Pin::DifferentFile && kind == "incompatible" => {
            ("no_problem", "本地文件与声明的冲突文件不同")
        }
        Some(_) if pin == Pin::DifferentFile => {
            ("version_mismatch", "本地文件不是指定版本的文件")
        }
        Some(t) if kind == "incompatible" && t.enabled => {
            ("conflict", "已启用声明中列出的冲突模组")
        }
        Some(t) if !t.enabled => ("disabled", "已找到对应模组，但当前已停用"),
        Some(_) if pin == Pin::Exact => ("exact_match", "已安装指定版本"),
        Some(_) => ("project_match", "已安装；未指定版本"),
    };
    json!({"source_file":from,"target_file":target.map(|t|&t.file),"dependency_id":id,"source":source,
        "kind":kind,"status":status,"status_label":label,"version_range":null,"target_version":target.and_then(|t|t.version.as_deref())})
}
mod release_labels;
mod grouping;
mod names;
#[cfg(test)]
mod tests;

pub(super) fn attach(
    mods: &mut [Value],
    records: &[CachedFile],
    report: Option<&Value>,
    settings: RelationSettings,
) {
    // The caller supplies only a current diagnostic report. Reading this view
    // never rescans archives, refreshes providers, or resurrects stale diagnoses.
    let available = report.is_some();
    let visible: BTreeSet<String> = mods
        .iter()
        .filter_map(|m| m["file"].as_str().map(str::to_owned))
        .collect();
    let per_direction = settings.per_direction;
    let mut graph = Edges {
        settings,
        ..Default::default()
    };
    let mut names = names::Names::default();
    let mut projects: BTreeMap<(String, String), Vec<PlatformTarget>> = BTreeMap::new();
    let mut versions: BTreeMap<(String, String), Vec<PlatformTarget>> = BTreeMap::new();
    let rows: Vec<_> = records
        .iter()
        .filter(|r| visible.contains(&r.file))
        .collect();
    let facts: BTreeMap<&str, &Value> = report
        .into_iter()
        .flat_map(|r| r["local_facts"].as_array().into_iter().flatten())
        .filter_map(|r| r["file"].as_str().map(|f| (f, r)))
        .collect();
    if available {
        for row in &rows {
            if !graph.step() {
                break;
            }
            if !row.enrichment.file_metadata.iter().any(|m| m.provider == crate::mod_enrichment::Provider::Modrinth) {
                graph.note(&row.file, "未找到已验证的 Modrinth 文件依赖信息");
            }
            for matched in row.enrichment.file_metadata.iter().filter(|m| m.provider == crate::mod_enrichment::Provider::Modrinth) {
                if !graph.step() {
                    break;
                }
                if verified_file_facts(matched, &row.hashes.sha1, &row.hashes.sha512, row.size)
                    .is_none()
                {
                    graph.note(&row.file, "平台文件证据未通过校验，相关匹配待确认");
                    continue;
                }
                names.verified_match(matched, &mut graph);
                let target = PlatformTarget {
                    row,
                    matched,
                    target: Target {
                        file: row.file.clone(),
                        version: row.metadata.version.clone(),
                        enabled: row.enabled,
                    },
                    project: matched.project_id.clone(),
                    version: matched.version_id.clone(),
                };
                projects
                    .entry((matched.provider.as_str().into(), matched.project_id.clone()))
                    .or_default()
                    .push(target.clone());
                if let Some(id) = &target.version {
                    if !graph.step() {
                        break;
                    }
                    versions
                        .entry((matched.provider.as_str().into(), id.clone()))
                        .or_default()
                        .push(target.clone());
                }
            }
        }
        for row in &rows {
            if !graph.step() {
                break;
            }
            for matched in row.enrichment.file_metadata.iter().filter(|m| m.provider == crate::mod_enrichment::Provider::Modrinth) {
                if !graph.step() {
                    break;
                }
                let Some(facts) =
                    verified_file_facts(matched, &row.hashes.sha1, &row.hashes.sha512, row.size)
                else {
                    graph.note(&row.file, "平台文件证据未通过校验，相关匹配待确认");
                    continue;
                };
                let Some(deps) = &facts.dependencies else {
                    graph.note(&row.file, "平台未提供直接关系字段");
                    continue;
                };
                for dep in deps {
                    if !graph.step() {
                        break;
                    }
                    let source = matched.provider.as_str();
                    if dep.kind == DependencyKind::Unknown {
                        graph.note(&row.file, "平台关系类型待确认");
                    }
                    let k = match dep.kind {
                        DependencyKind::Required => "required",
                        DependencyKind::Optional => "optional",
                        DependencyKind::Incompatible => "incompatible",
                        DependencyKind::Embedded => "embedded",
                        DependencyKind::Tool => "tool",
                        DependencyKind::Include => "include",
                        DependencyKind::Unknown => "unknown",
                    };
                    let id = format!(
                        "{source}:{}{}",
                        dep.project_id.as_deref().unwrap_or("version"),
                        dep.version_id
                            .as_ref()
                            .map(|v| format!("@{v}"))
                            .unwrap_or_default()
                    );
                    let candidates: Vec<_> = if let Some(project) = &dep.project_id {
                        projects
                            .get(&(source.into(), project.clone()))
                            .into_iter()
                            .flatten()
                            .collect()
                    } else {
                        dep.version_id
                            .as_ref()
                            .and_then(|id| versions.get(&(source.into(), id.clone())))
                            .into_iter()
                            .flatten()
                            .collect()
                    };
                    if candidates.is_empty() {
                        graph.add(names.annotate(
                            release_labels::annotate(relation(&row.file, row.enabled, None, &id, source, k, Pin::Unknown), matched, dep, None),
                            source,
                            dep,
                        ));
                    }
                    for t in candidates {
                        if !graph.step() {
                            break;
                        }
                        if t.target.file == row.file {
                            continue;
                        }
                        let pin = dep.version_id.as_deref();
                        let witnesses = pin
                            .and_then(|id| versions.get(&(source.into(), id.into())))
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);
                        // Conflict checks use the declared release identity, not a similar
                        // release, even if a disabled witness happens to share its bytes.
                        let result = if dep.kind == DependencyKind::Incompatible && pin.is_some() && pin != t.version.as_deref() {
                            Pin::DifferentId
                        } else { pin_status(t, pin, witnesses, &mut graph) };
                        let mut edge = relation(&row.file, row.enabled, Some(&t.target), &id, source, k, result);
                        edge["target_release_id"] = json!(t.version);
                        graph.add(names.annotate(release_labels::annotate(edge, matched, dep, Some(t)), source, dep));
                    }
                }
            }
        }
    }
    let grouped = grouping::group(&graph.rows, &mut graph.partial, graph.settings.max_bytes);
    let mut outgoing: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    let mut incoming: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for edge in &grouped {
        if let Some(from) = edge["source_file"].as_str() {
            outgoing.entry(from).or_default().push(edge);
        }
        if let Some(to) = edge["target_file"].as_str() {
            incoming.entry(to).or_default().push(edge);
        }
    }
    for m in mods {
        let file = m["file"].as_str().unwrap_or_default();
        let out = outgoing.get(file).map(Vec::as_slice).unwrap_or(&[]);
        let inc = incoming.get(file).map(Vec::as_slice).unwrap_or(&[]);
        let mut out_issues: Vec<String> = graph
            .issues
            .get(file)
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        let mut in_issues = Vec::new();
        if graph.partial {
            out_issues.push(
                "关系构建达到预算，仅展示已读取部分；展示预算见全局「配置管理 → 模组依赖关系」"
                    .into(),
            );
            in_issues.push(
                "关系构建达到预算，反向关系可能缺项；展示预算见全局「配置管理 → 模组依赖关系」"
                    .into(),
            );
        }
        if !graph.issues.is_empty() {
            let examples = graph
                .issues
                .keys()
                .take(2)
                .cloned()
                .collect::<Vec<_>>()
                .join("、");
            in_issues.push(format!(
                "{} 个模组的依赖来源待确认，反向关系可能缺项（如 {examples}）",
                graph.issues.len()
            ));
        }
        if out.len() > per_direction {
            out_issues.push(format!(
                "正向共 {} 项，本次仅返回前 {per_direction} 项",
                out.len()
            ));
        }
        if inc.len() > per_direction {
            in_issues.push(format!(
                "反向共 {} 项，本次仅返回前 {per_direction} 项",
                inc.len()
            ));
        }
        let fact = facts.get(file).copied();
        m["dependency_relations"] = json!({"available":available,"partial":!out_issues.is_empty()||!in_issues.is_empty(),
            "outgoing_partial":!out_issues.is_empty(),"incoming_partial":!in_issues.is_empty(),
            "outgoing_issues":out_issues,"incoming_issues":in_issues,
            "outgoing_total":out.len(),"incoming_total":inc.len(),
            "outgoing":out.iter().take(per_direction).collect::<Vec<_>>(),"incoming":inc.iter().take(per_direction).collect::<Vec<_>>()});
        // A matching explicit report can have newer parser facts than sync;
        // update display only, never rewrite the cache or infer a library role.
        if let Some(fact) = fact {
            if let Some(error) = fact.get("parse_error") {
                m["parse_error"] = error.clone();
            }
            if let Some(role) = fact.get("archive_kind") {
                m["archive_kind"] = role.clone();
            }
        }
    }
}
