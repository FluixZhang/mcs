//! Pure, physical-file-keyed upgrade simulation. No implicit installs/removals:
//! shared requirements and every selected edit are evaluated in the same snapshot.
mod platform;
use crate::mod_scanner::CachedFile;
use crate::modmeta::{version_range_verdict, ModEnvironment, ModMetadata, RangeMatch};
pub use platform::Release;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub struct Edit {
    pub source: Option<String>,
    pub file: String,
    pub sha512: String,
    pub enabled: bool,
    pub metadata: ModMetadata,
    pub releases: Vec<Release>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Change {
    pub source: Option<String>,
    pub file: String,
    pub sha512: String,
    pub enabled: bool,
    pub old_version: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct Provider {
    pub file: String,
    pub sha512: String,
    pub version: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Issue {
    pub id: String,
    pub code: String,
    pub direction: String,
    pub file: String,
    pub dependency: String,
    pub range: String,
    pub providers: Vec<Provider>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previous_providers: Vec<Provider>,
    pub message: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Relation {
    pub file: String,
    pub dependency: String,
    pub range: String,
    pub kind: String,
    pub providers: Vec<Provider>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Analysis {
    pub changes: Vec<Change>,
    pub issues: Vec<Issue>,
    pub baseline: Vec<Issue>,
    pub resolved: Vec<Issue>,
    pub relations: Vec<Relation>,
    pub cycles: Vec<Vec<String>>,
    pub required_acceptances: Vec<String>,
    pub requires_review: bool,
}

#[derive(Clone, Copy)]
struct Jar<'a> {
    sha: &'a str,
    releases: &'a [Release],
    meta: &'a ModMetadata,
    enabled: bool,
}
type Inventory<'a> = BTreeMap<&'a str, Jar<'a>>;
type Adj = BTreeMap<String, BTreeSet<String>>;
type Runtime = BTreeMap<String, Option<String>>;
const GRAPH_BUDGET: usize = 32_768;

pub fn analyze(
    installed: &[CachedFile],
    edits: &[Edit],
    runtime: &Runtime,
) -> Result<Analysis, String> {
    let releases: BTreeMap<_, _> = installed
        .iter()
        .filter(|r| r.missing_ms.is_none())
        .map(|r| (r.file.as_str(), platform::installed(r)))
        .collect();
    let mut inventory = Inventory::new();
    for row in installed.iter().filter(|r| r.missing_ms.is_none()) {
        if inventory
            .insert(
                &row.file,
                Jar {
                    sha: &row.hashes.sha512,
                    releases: &releases[row.file.as_str()],
                    meta: &row.metadata,
                    enabled: row.enabled,
                },
            )
            .is_some()
        {
            return Err("清单文件名重复，请重新同步".into());
        }
    }
    simulate(inventory, edits, runtime)
}

fn simulate<'a>(
    before: Inventory<'a>,
    edits: &'a [Edit],
    runtime: &Runtime,
) -> Result<Analysis, String> {
    if edits.is_empty() {
        return Err("升级计划为空".into());
    }
    let mut after = before.clone();
    let mut touched = BTreeSet::new();
    let mut changes = Vec::new();
    for edit in edits {
        let mut old_version = None;
        if let Some(source) = edit.source.as_deref() {
            if !touched.insert(source.to_owned()) {
                return Err("同一来源文件不能重复变更".into());
            }
            let old = before.get(source).ok_or("来源文件不存在，请重新分析")?;
            old_version = old.meta.version.clone();
            after.remove(source);
        }
        if Some(edit.file.as_str()) != edit.source.as_deref()
            && before.contains_key(edit.file.as_str())
        {
            return Err("目标路径已存在".into());
        }
        if after
            .insert(
                &edit.file,
                Jar {
                    sha: &edit.sha512,
                    releases: &edit.releases,
                    meta: &edit.metadata,
                    enabled: edit.enabled,
                },
            )
            .is_some()
        {
            return Err("目标路径冲突".into());
        }
        touched.insert(edit.file.clone());
        changes.push(Change {
            source: edit.source.clone(),
            file: edit.file.clone(),
            enabled: edit.enabled,
            sha512: edit.sha512.clone(),
            old_version,
            version: edit.metadata.version.clone(),
        });
    }
    // Compare identical bytes at their planned path. This also normalizes the
    // provider names in reverse evidence; hashes, release pins and enabled
    // state are still checked independently in each snapshot.
    let mut before = before;
    for e in edits {
        if let Some(src) = e.source.as_deref() {
            if src != e.file && before[src].sha == e.sha512 {
                let jar = before.remove(src).expect("validated source");
                before.insert(&e.file, jar);
            }
        }
    }
    let mut old = inspect(&before, runtime)?;
    platform::inspect(&before, &[], &mut old)?;
    let mut new = inspect(&after, runtime)?;
    platform::inspect(&after, edits, &mut new)?;
    // Evaluate the full inventories, but project review evidence onto the
    // edited files. Two mods using Fabric API aren't dependencies of each other.
    let incident = |r: &Relation| {
        touched.contains(&r.file) || r.providers.iter().any(|p| touched.contains(&p.file))
    };
    let old_providers: BTreeMap<_, _> = old
        .relations
        .iter()
        .chain(&old.internal_requirements)
        .filter(|r| r.kind == "required")
        .map(|r| {
            (
                (r.file.as_str(), r.dependency.as_str(), r.range.as_str()),
                &r.providers,
            )
        })
        .collect();
    let replacements: BTreeMap<_, _> = edits
        .iter()
        .filter_map(|e| {
            e.source.as_deref().map(|src| {
                let old_path = if before.contains_key(src) {
                    src
                } else {
                    e.file.as_str()
                };
                (old_path, e)
            })
        })
        .collect();
    let issues: Vec<_> = new
        .issues
        .iter()
        .filter(|(id, _)| !old.issues.contains_key(*id))
        .map(|(_, issue)| {
            let mut i = issue.clone();
            if matches!(
                i.code.as_str(),
                "missing_required" | "platform_required_unknown" | "platform_missing_required"
            ) {
                // A disappearing alias has no provider in the new graph. Bind
                // consent to the replacement(s) responsible, not just the old
                // consumer, so picking another version prompts a fresh decision.
                let before_file = replacements
                    .iter()
                    .find(|(_, e)| e.file == i.file)
                    .map_or(i.file.as_str(), |(path, _)| *path);
                if let Some(previous) =
                    old_providers.get(&(before_file, i.dependency.as_str(), i.range.as_str()))
                {
                    i.previous_providers = previous.to_vec();
                    let causes: Vec<_> = previous
                        .iter()
                        .filter_map(|p| {
                            replacements.get(p.file.as_str()).map(|e| {
                                (
                                    &p.file,
                                    &e.file,
                                    &e.sha512,
                                    e.enabled,
                                    e.releases.iter().map(Release::pin).collect::<Vec<_>>(),
                                )
                            })
                        })
                        .collect();
                    if !causes.is_empty() {
                        i.id = format!(
                            "{:x}",
                            Sha256::digest(
                                serde_json::to_vec(&(&i.id, causes))
                                    .expect("serializable replacement pins")
                            )
                        );
                    }
                }
            }
            i.direction = if touched.contains(&i.file) {
                "forward"
            } else {
                "reverse"
            }
            .into();
            i
        })
        .collect();
    // Preserve evidence for a reverse edge even if its provider disappeared.
    let edge_key = |r: &Relation| (r.file.clone(), r.dependency.clone(), r.range.clone());
    let direct: BTreeSet<_> = old
        .relations
        .iter()
        .chain(&new.relations)
        .filter(|r| incident(r))
        .map(edge_key)
        .collect();
    let direct_deps: BTreeSet<_> = direct.iter().map(|(_, d, _)| d.as_str()).collect();
    let relevant = |i: &Issue| {
        touched.contains(&i.file)
            || i.providers.iter().any(|p| touched.contains(&p.file))
            || direct.contains(&(i.file.clone(), i.dependency.clone(), i.range.clone()))
            || (i.code == "duplicate_provider" && direct_deps.contains(i.dependency.as_str()))
    };
    let resolved = old
        .issues
        .iter()
        .filter(|(id, i)| {
            let after_file = replacements
                .get(i.file.as_str())
                .map_or(i.file.as_str(), |e| e.file.as_str());
            relevant(i)
                && !new.issues.contains_key(*id)
                && !after.get(after_file).is_some_and(|jar| {
                    jar.enabled
                        && (!jar.meta.server_facts_complete
                            || jar.meta.server_dependencies.is_none()
                            || jar.meta.parse_error.is_some())
                })
        })
        .map(|(_, i)| i.clone())
        .collect();
    let requires_review = !issues.is_empty() || !direct.is_empty();
    let cycles = cycles(&new.relations)
        .into_iter()
        .filter(|group| group.iter().any(|f| touched.contains(f)))
        .collect();
    let issue_edges: BTreeSet<_> = issues
        .iter()
        .map(|i| (i.file.clone(), i.dependency.clone(), i.range.clone()))
        .collect();
    let relations = new
        .relations
        .into_iter()
        .filter(|r| {
            let key = edge_key(r);
            direct.contains(&key) || issue_edges.contains(&key)
        })
        .collect();
    Ok(Analysis {
        changes,
        required_acceptances: issues.iter().map(|i| i.id.clone()).collect(),
        issues,
        baseline: old.issues.into_values().filter(relevant).collect(),
        resolved,
        relations,
        cycles,
        requires_review,
    })
}

#[derive(Default)]
struct Snapshot {
    issues: BTreeMap<String, Issue>,
    relations: Vec<Relation>,
    // Not review edges, but may explain which provider disappeared in an edit.
    internal_requirements: Vec<Relation>,
}
impl Snapshot {
    fn relation(&mut self, internal: bool, relation: Relation) {
        if !internal {
            self.relations.push(relation);
        } else if relation.kind == "required" {
            self.internal_requirements.push(relation);
        }
    }

    fn issue(
        &mut self,
        file: &str,
        sha: &str,
        code: &str,
        dep: &str,
        range: &str,
        providers: &[Provider],
        label: &str,
    ) {
        // Length-delimited structured data; never key consent on a label, a mod
        // ID alone, or traversal order. Unrelated choices preserve an acceptance.
        let key = serde_json::to_vec(&(file, sha, code, dep, range, providers))
            .expect("serializable evidence");
        let id = format!("{:x}", Sha256::digest(key));
        self.issues.entry(id.clone()).or_insert_with(|| Issue {
            id,
            file: file.into(),
            code: code.into(),
            dependency: dep.into(),
            range: range.into(),
            providers: providers.to_vec(),
            previous_providers: Vec::new(),
            direction: "baseline".into(),
            message: format!("{file}：{label} {dep} {range}").trim_end().into(),
        });
    }
}

fn inspect(inv: &Inventory<'_>, runtime: &Runtime) -> Result<Snapshot, String> {
    let mut out = Snapshot::default();
    // Different nested modules may expose the same alias at the same version.
    // Preserve the declaring module until ambiguity has been checked.
    let mut by_id: BTreeMap<String, BTreeSet<(Provider, &str)>> = BTreeMap::new();
    let active = || inv.iter().filter(|(_, j)| j.enabled);
    let ambiguous_languages = active().any(|(_, j)| j.meta.server_has_language_providers);
    let loader = [
        ("forge", crate::modpack::ModLoaderType::Forge),
        ("neoforge", crate::modpack::ModLoaderType::NeoForge),
        ("fabricloader", crate::modpack::ModLoaderType::Fabric),
        ("fabric", crate::modpack::ModLoaderType::Fabric),
    ]
    .into_iter()
    .find(|(k, _)| runtime.contains_key(*k))
    .map(|(_, v)| v);
    // Content duplicates can include libraries with no primary mod ID. Keep
    // these distinct from ID collisions; neither risk silently removes a file.
    let mut content: BTreeMap<&str, Vec<Provider>> = BTreeMap::new();
    let mut work = 0usize;
    let mut charge = |n: usize| {
        work = work.saturating_add(n);
        if work > GRAPH_BUDGET {
            Err("依赖分析超出预算，不能确认完整影响".to_owned())
        } else {
            Ok(())
        }
    };
    for (&file, j) in active() {
        charge(1)?;
        content.entry(j.sha).or_default().push(Provider {
            file: file.into(),
            sha512: j.sha.into(),
            version: j.meta.version.clone(),
        });
        if !j.meta.server_facts_complete
            || j.meta.server_dependencies.is_none()
            || j.meta.server_provided.is_none()
            || j.meta.server_language_requirements.is_none()
            || j.meta.parse_error.is_some()
            || !j.meta.server_fact_issues.is_empty()
        {
            out.issue(
                file,
                j.sha,
                "metadata_unknown",
                "",
                "",
                &[],
                "依赖元数据不完整",
            );
        }
        if j.meta.environment == Some(ModEnvironment::Client) {
            out.issue(file, j.sha, "client_only", "", "", &[], "仅支持客户端");
            continue;
        }
        if loader.is_some()
            && !crate::modmeta::descriptor_matches_loader(j.meta, loader)
            && !crate::modmeta::is_declared_library(j.meta)
        {
            out.issue(
                file,
                j.sha,
                "loader_mismatch",
                "",
                "",
                &[],
                "没有适用于当前加载器的描述文件",
            );
            continue;
        }
        for (language, range) in j.meta.server_language_requirements.iter().flatten() {
            charge(1)?;
            let key = format!("language:{language}");
            let actual = if ambiguous_languages {
                None
            } else {
                runtime
                    .get(&key)
                    .or_else(|| {
                        matches!(language.as_str(), "javafml" | "lowcodefml")
                            .then(|| runtime.get("forge"))
                            .flatten()
                    })
                    .and_then(Option::as_ref)
            };
            let verdict = actual
                .map(|v| version_range_verdict(range, v))
                .unwrap_or(RangeMatch::Unknown);
            if verdict != RangeMatch::Match {
                let ps: Vec<_> = actual
                    .into_iter()
                    .map(|version| Provider {
                        file: key.clone(),
                        sha512: String::new(),
                        version: Some(version.clone()),
                    })
                    .collect();
                let code = if verdict == RangeMatch::Unknown {
                    "language_unknown"
                } else {
                    "language_mismatch"
                };
                out.issue(
                    file,
                    j.sha,
                    code,
                    language,
                    range,
                    &ps,
                    "无法确认满足语言加载器约束",
                );
            }
        }
        for p in j.meta.server_provided.iter().flatten() {
            charge(1)?;
            by_id.entry(p.id.to_ascii_lowercase()).or_default().insert((
                Provider {
                    file: file.into(),
                    sha512: j.sha.into(),
                    version: p.provider_version.clone(),
                },
                p.provider_mod_id.as_str(),
            ));
        }
    }
    for ps in content.into_values().filter(|ps| ps.len() > 1) {
        let first = &ps[0];
        out.issue(
            &first.file,
            &first.sha512,
            "duplicate_content",
            "",
            "",
            &ps,
            "多个启用文件内容相同",
        );
    }
    for (id, ps) in &by_id {
        if ps.len() > 1 {
            let providers: Vec<_> = ps.iter().map(|(p, _)| p.clone()).collect();
            let first = &providers[0];
            out.issue(
                &first.file,
                &first.sha512,
                "duplicate_provider",
                id,
                "",
                &providers,
                "多个启用模块提供",
            );
        }
    }
    for (&file, j) in active().filter(|(_, j)| j.meta.environment != Some(ModEnvironment::Client)) {
        let mut declarations = BTreeSet::new();
        for (kind, deps) in [
            (
                "required",
                j.meta
                    .server_dependencies
                    .as_deref()
                    .unwrap_or(&j.meta.depends),
            ),
            ("incompatible", j.meta.breaks.as_slice()),
            ("optional", j.meta.recommends.as_slice()),
        ] {
            for dep in deps {
                charge(1)?;
                declarations.insert((
                    kind,
                    dep.mod_id.to_ascii_lowercase(),
                    dep.version_range.as_deref().unwrap_or("*"),
                ));
            }
        }
        // mcmod.info records its Minecraft requirement separately; Forge TOML's
        // summary range may instead be optional/incompatible and isn't authoritative.
        if j.meta.descriptor.as_deref() == Some("mcmod.info") {
            if let Some(range) = j.meta.mc_range.as_deref() {
                declarations.insert(("required", "minecraft".to_owned(), range));
            }
        }
        for (kind, id, range) in declarations {
            let builtin = matches!(
                id.as_str(),
                "java"
                    | "minecraft"
                    | "forge"
                    | "neoforge"
                    | "fabricloader"
                    | "fabric-loader"
                    | "quilt_loader"
                    | "quiltloader"
            );
            let env = runtime.get(&id).or_else(|| match id.as_str() {
                "fabricloader" | "fabric-loader" => runtime
                    .get("fabricloader")
                    .or_else(|| runtime.get("fabric")),
                "quiltloader" | "quilt_loader" => runtime.get("quilt"),
                // A running Minecraft installation has these even when the version is unknown.
                "java" | "minecraft" => Some(&None),
                _ => None,
            });
            let ps = by_id.get(&id);
            charge(ps.map_or(0, |ps| ps.len()))?;
            let providers: Vec<_> = if builtin {
                env.into_iter()
                    .map(|v| Provider {
                        file: id.clone(),
                        sha512: String::new(),
                        version: v.clone(),
                    })
                    .collect()
            } else {
                ps.into_iter().flatten().map(|(p, _)| p.clone()).collect()
            };
            let verdict = |p: &Provider| {
                if range == "*" {
                    RangeMatch::Match
                } else {
                    p.version
                        .as_deref()
                        .map(|v| version_range_verdict(range, v))
                        .unwrap_or(RangeMatch::Unknown)
                }
            };
            let duplicate = providers.len() > 1;
            let reason = match kind {
                "required" if providers.is_empty() => Some(("missing_required", "缺少必需依赖")),
                "required" if duplicate => Some(("ambiguous_provider", "有多个可能的提供者")),
                "required" if verdict(&providers[0]) == RangeMatch::Unknown => {
                    Some(("version_unknown", "无法核对依赖版本"))
                }
                "required" if verdict(&providers[0]) == RangeMatch::NoMatch => {
                    Some(("version_mismatch", "不满足依赖版本"))
                }
                "incompatible" if providers.iter().any(|p| verdict(p) == RangeMatch::Match) => {
                    Some(("incompatible", "声明不兼容"))
                }
                "incompatible" if providers.iter().any(|p| verdict(p) == RangeMatch::Unknown) => {
                    Some(("conflict_unknown", "无法核对不兼容声明"))
                }
                _ => None,
            };
            if let Some((code, label)) = reason {
                out.issue(file, j.sha, code, &id, range, &providers, label);
            }
            // The physical file (not the root mod ID/version) owns nested aliases.
            // A negative constraint is satisfied only on a definite non-match.
            let internal = matches!(providers.as_slice(), [p] if p.file == file &&
                matches!((kind, verdict(p)), ("required" | "optional", RangeMatch::Match)
                    | ("incompatible", RangeMatch::NoMatch)));
            if !builtin {
                out.relation(
                    internal,
                    Relation {
                        file: file.into(),
                        dependency: id,
                        range: range.into(),
                        kind: kind.into(),
                        providers,
                    },
                );
            }
        }
    }
    Ok(out)
}

// Iterative Kosaraju over physical files. A self constraint may be an issue,
// but cannot form a cycle between installed files.
fn cycles(relations: &[Relation]) -> Vec<Vec<String>> {
    let mut graph = Adj::new();
    let mut reverse = Adj::new();
    for r in relations.iter().filter(|r| r.kind == "required") {
        for p in r.providers.iter().filter(|p| p.file != r.file) {
            graph
                .entry(r.file.clone())
                .or_default()
                .insert(p.file.clone());
            reverse
                .entry(p.file.clone())
                .or_default()
                .insert(r.file.clone());
        }
    }
    let mut seen = BTreeSet::new();
    let mut finish = Vec::new();
    for start in graph.keys() {
        let mut stack = vec![(start, false)];
        while let Some((node, done)) = stack.pop() {
            if done {
                finish.push(node);
                continue;
            }
            if !seen.insert(node) {
                continue;
            }
            stack.push((node, true));
            stack.extend(
                graph
                    .get(node)
                    .into_iter()
                    .flatten()
                    .map(|child| (child, false)),
            );
        }
    }
    let mut seen = BTreeSet::new();
    let mut groups = Vec::new();
    for start in finish.into_iter().rev() {
        if seen.contains(start) {
            continue;
        }
        let mut group = Vec::new();
        let mut stack = vec![start];
        while let Some(n) = stack.pop() {
            if !seen.insert(n) {
                continue;
            }
            group.push(n.clone());
            stack.extend(reverse.get(n).into_iter().flatten());
        }
        if group.len() > 1 {
            group.sort();
            groups.push(group);
        }
    }
    groups.sort();
    groups
}
#[cfg(test)]
mod tests;
