//! Client file evidence only. In particular `provided` and `disable_graph` in
//! older reports describe the dedicated server and cannot prove client absence.
use super::*;
use modmeta::{ModDependencyRef, ModEnvironment, ProvidedId, RangeMatch::*};

#[derive(Default)]
pub(super) struct Inventory {
    pub(super) complete: bool,
    // id -> deduplicated physical file / declaration (not a chosen winner).
    providers: BTreeMap<String, BTreeSet<(String, ProvidedId)>>,
    // Server-only nested records can invalidate a claim that a root is the
    // sole candidate. They never positively establish a client provider.
    legacy_nested: BTreeSet<String>,
    disabled_ids: BTreeSet<String>,
    declarations: BTreeMap<String, Vec<(&'static str, ModDependencyRef)>>,
}

impl Inventory {
    pub(super) fn prepare(
        records: &[CachedFile],
        report: Option<&Value>,
        facts: &BTreeMap<&str, &Value>,
        visible: &BTreeSet<String>,
        graph: &mut Edges,
    ) -> Self {
        let mut index = Self::default();
        let report = report.unwrap_or(&Value::Null);
        if !records.iter().any(|r| {
            visible.contains(&r.file)
                && (r.metadata.environment == Some(ModEnvironment::Client)
                    || facts.get(r.file.as_str()).is_some_and(|f| f["metadata"]["environment"] == "client"))
        }) {
            return index;
        }
        let files = report["files"].as_array();
        let hashes: BTreeMap<_, _> =
            files.into_iter().flatten().filter_map(|f| Some((f["file"].as_str()?, f["sha512"].as_str()?))).collect();
        let manifest_ok = report["facts_context"]["loader"] == "fabric"
            && files.is_some_and(|a| a.len() == hashes.len())
            && report["local_facts"].as_array().is_some_and(|a| a.len() == facts.len());
        let trusted = |row: &CachedFile| {
            (manifest_ok
                && row.hashes.sha512.len() == 128
                && row.hashes.sha512.bytes().all(|b| b.is_ascii_hexdigit())
                && hashes.get(row.file.as_str()) == Some(&row.hashes.sha512.as_str()))
            .then(|| facts.get(row.file.as_str()).copied())
            .flatten()
        };
        // Establish the scope independently of optional projection budgets. The
        // list/drawer must remain cautious even when zero edges fit.
        for r in records.iter().filter(|r| visible.contains(&r.file)) {
            let meta = trusted(r).map(|f| &f["metadata"]);
            let client = match meta.filter(|m| m["descriptor"].is_string()) {
                Some(m) => m["descriptor"] == "fabric.mod.json" && m["environment"] == "client",
                None => {
                    r.metadata.environment == Some(ModEnvironment::Client)
                        && (r.metadata.descriptor.as_deref() == Some("fabric.mod.json")
                            || (r.metadata.descriptor.is_none() && report["facts_context"]["loader"] == "fabric"))
                }
            };
            if !client {
                continue;
            }
            graph.client_sources.insert(r.file.clone());
            let declarations = index.declarations.entry(r.file.clone()).or_default();
            for (field, k, cached) in [
                ("depends", "required", &r.metadata.depends),
                ("recommends", "optional", &r.metadata.recommends),
                ("breaks", "incompatible", &r.metadata.breaks),
            ] {
                if let Some(deps) = meta.and_then(|m| m[field].as_array()) {
                    for d in deps {
                        if !graph.step() {
                            break;
                        }
                        if let Ok(d) = serde_json::from_value(d.clone()) {
                            declarations.push((k, d));
                        }
                    }
                } else {
                    for d in cached {
                        if !graph.step() {
                            break;
                        }
                        declarations.push((k, d.clone()));
                    }
                }
            }
        }
        if graph.client_sources.is_empty() {
            return index;
        }
        index.complete = manifest_ok && hashes.len() == records.len() && facts.len() == records.len();
        for r in records {
            if !graph.step() {
                index.complete = false;
                break;
            }
            if r.missing_ms.is_some() || r.enabled != r.file.ends_with(".jar") {
                index.complete = false;
                continue;
            }
            if !r.enabled {
                // A known disabled candidate isn't an active client dependency,
                // and certainly not a reverse dependency on a disabled carrier.
                if let Some(ids) =
                    trusted(r).and_then(|f| f["metadata"]["client_provider_inventory"]["provided"].as_array())
                {
                    for p in ids {
                        if !graph.step() {
                            index.complete = false;
                            break;
                        }
                        if let Some(id) = p["id"].as_str() {
                            index.disabled_ids.insert(id.to_ascii_lowercase());
                        }
                    }
                } else if r.metadata.descriptor.as_deref() == Some("fabric.mod.json")
                    && r.metadata.environment != Some(ModEnvironment::Server)
                {
                    for id in r.metadata.mod_id.iter().chain(r.metadata.provides.iter()) {
                        if !graph.step() {
                            index.complete = false;
                            break;
                        }
                        index.disabled_ids.insert(id.to_ascii_lowercase());
                    }
                }
                continue;
            }
            if !visible.contains(&r.file) {
                index.complete = false;
                continue;
            }
            let meta = trusted(r).map(|f| &f["metadata"]);
            let inventory = meta.map(|m| &m["client_provider_inventory"]);
            if let Some(ps) = inventory.and_then(|i| i["provided"].as_array()) {
                index.complete &= inventory.is_some_and(|i| i["complete"] == true);
                for p in ps {
                    if !graph.step() {
                        index.complete = false;
                        break;
                    }
                    match serde_json::from_value::<ProvidedId>(p.clone()) {
                        Ok(p) if p.depth <= 2 && !p.id.is_empty() && !p.provider_mod_id.is_empty() => {
                            index.insert(&r.file, p)
                        }
                        _ => index.complete = false,
                    }
                }
            } else {
                index.complete = false;
                // Legacy: only the actual root descriptor, never sync's flattened
                // IDs or the server walk's nested declarations, proves a candidate.
                for id in r.provided.iter().filter(|p| p.depth >= 2).map(|p| p.id.as_str()).chain(
                    trusted(r)
                        .and_then(|f| f["provided"].as_array())
                        .into_iter()
                        .flatten()
                        .filter(|p| p["depth"].as_u64() == Some(2))
                        .filter_map(|p| p["id"].as_str()),
                ) {
                    if !graph.step() {
                        break;
                    }
                    index.legacy_nested.insert(id.to_ascii_lowercase());
                }
                let m = &r.metadata;
                if m.descriptor.as_deref() == Some("fabric.mod.json")
                    && m.parse_error.is_none()
                    && m.environment != Some(ModEnvironment::Server)
                {
                    if let Some(owner) = &m.mod_id {
                        for (depth, id) in std::iter::once((0, owner)).chain(m.provides.iter().map(|a| (1, a))) {
                            if !graph.step() {
                                break;
                            }
                            index.insert(
                                &r.file,
                                ProvidedId {
                                    id: id.clone(),
                                    provider_mod_id: owner.clone(),
                                    provider_version: m.version.clone(),
                                    depth,
                                },
                            );
                        }
                    }
                }
            }
        }
        index
    }
    fn insert(&mut self, file: &str, p: ProvidedId) {
        self.providers.entry(p.id.to_ascii_lowercase()).or_default().insert((file.into(), p));
    }

    fn check(&self, file: &str, k: &str, d: &ModDependencyRef, report: Option<&Value>, graph: &mut Edges) -> Value {
        let range = d.version_range.as_deref();
        let mut edge = relation(file, None, &d.mod_id, "file", k, range, Unknown);
        edge["verification_scope"] = json!("client_files");
        edge["declared_sides"] = json!(["client"]);
        set(&mut edge, "client_unverified", "客户端文件证据不足，尚未核验");
        let id = d.mod_id.to_ascii_lowercase();
        if runtime(&id) {
            // Minecraft is the instance's target, not an installed client.
            // A server's selected Java or loader need not be the client's.
            if id == "minecraft" {
                if let Some(v) =
                    report.and_then(|r| r["facts_context"]["mc_version"].as_str()).filter(|v| !v.is_empty())
                {
                    let status = match (k, verdict(range, Some(v))) {
                        ("incompatible", Match) => "conflict",
                        ("incompatible", NoMatch) => "no_problem",
                        (_, Match) => "satisfied",
                        (_, NoMatch) => "version_mismatch",
                        _ => return edge,
                    };
                    edge["target_version"] = json!(v);
                    set(&mut edge, status, "按实例目标 Minecraft 版本核对，未检查客户端运行时");
                }
            }
            return edge;
        }
        let Some(ps) = self.providers.get(&id) else {
            if self.disabled_ids.contains(&id) && k == "required" {
                set(&mut edge, "client_unverified", "发现停用的候选文件，未核验客户端启用状态");
            } else if self.complete {
                if k == "required" {
                    set(&mut edge, "missing", "启用的客户端候选文件未提供此标识");
                } else {
                    set(&mut edge, "no_problem", "启用的客户端候选文件未包含此可选或冲突对象");
                }
            }
            return edge;
        };
        let (mut good, mut bad, mut files) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        let mut examples = BTreeSet::new();
        let mut roots = Vec::new();
        let mut aliases = BTreeSet::new();
        let mut alias_examples = BTreeSet::new();
        let mut unknown = false;
        let mut confirmed_aliases = true;
        for (file, p) in ps {
            if !graph.step() {
                return edge;
            }
            let v = p.provider_version.as_deref();
            if !p.provider_mod_id.eq_ignore_ascii_case(&id) {
                // Alias versions belong to the declaring component. Require its
                // measured primary declaration in this very archive, not just
                // an equal version number or another component's alias.
                let own = ProvidedId {
                    id: p.provider_mod_id.clone(),
                    provider_mod_id: p.provider_mod_id.clone(),
                    provider_version: p.provider_version.clone(),
                    depth: 2,
                };
                confirmed_aliases &= p.depth == 2
                    && self
                        .providers
                        .get(&p.provider_mod_id.to_ascii_lowercase())
                        .is_some_and(|owners| owners.contains(&(file.clone(), own)));
                if v.is_none_or(|v| v.is_empty() || v == "*" || v.eq_ignore_ascii_case("unknown") || v.contains("${"))
                    || verdict(range, v) != Match
                {
                    unknown = true;
                }
                aliases.insert(file);
                alias_examples.insert((file, &p.provider_mod_id, v));
                if alias_examples.len() > 5 {
                    alias_examples.pop_last();
                }
                continue;
            }
            let mv = match range {
                None | Some("*") => Match,
                _ => verdict(
                    range,
                    v.filter(|v| !v.is_empty() && *v != "*" && !v.eq_ignore_ascii_case("unknown") && !v.contains("${")),
                ),
            };
            if p.depth == 0 {
                roots.push((file, v, mv));
            }
            files.insert(file);
            match mv {
                Match => {
                    good.insert(file);
                }
                NoMatch => {
                    bad.insert(file);
                }
                Unknown => {
                    unknown = true;
                    continue;
                }
            }
            examples.insert((mv == Match, p.depth >= 2, file, v));
            if examples.len() > 8 {
                examples.pop_last();
            }
        }
        let root = if roots.len() == 1 { roots.first().copied() } else { None };
        let target = |edge: &mut Value| {
            if let Some((f, v, _)) = root {
                edge["target_file"] = json!(f);
                edge["target_version"] = json!(v);
            }
        };
        if !aliases.is_empty() {
            if k == "required"
                && self.complete
                && confirmed_aliases
                && !unknown
                && bad.is_empty()
                && (root.is_some() && files.len() == 1 || files.is_empty())
            {
                let mut summary = json!({"primary_id":id,"alias_file_count":aliases.len(),"examples":alias_examples.into_iter().map(|(f,o,v)|json!({"file":f,"owner":o,"version":v})).collect::<Vec<_>>()});
                if let Some((f, v, Match)) = root {
                    summary["primary_file"] = json!(f);
                    summary["primary_version"] = json!(v);
                    target(&mut edge);
                    set(&mut edge, "primary_with_aliases", "独立主模组版本符合声明，其他组件仅声明此别名");
                } else {
                    set(&mut edge, "alias_only_unverified", "仅发现其他组件声明此别名，未确认所需主模组");
                }
                edge["alias_summary"] = summary;
            } else if k == "required" && self.complete && root.is_some_and(|(_, _, m)| m == NoMatch) && good.is_empty()
            {
                target(&mut edge);
                set(&mut edge, "version_mismatch", "独立主模组版本不符合声明，别名不能证明主模组版本符合要求");
            } else if k == "incompatible" && !good.is_empty() {
                set(&mut edge, "conflict", "客户端候选文件中发现声明的冲突对象");
            }
            return edge;
        }
        if k == "incompatible" {
            if !good.is_empty() {
                set(&mut edge, "conflict", "客户端候选文件中发现声明的冲突对象");
                if root.is_some_and(|(_, _, m)| m == Match) {
                    target(&mut edge);
                }
            } else if self.complete && !unknown {
                set(&mut edge, "no_problem", "候选版本均不在声明的冲突范围内");
            }
            return edge;
        }
        if !self.complete || unknown {
            if !self.legacy_nested.contains(&id) && root.is_some_and(|(_, _, m)| m == Match) {
                set(&mut edge, "satisfied", "已找到符合声明的独立客户端候选文件，未核验所有副本");
                target(&mut edge);
            }
            return edge;
        }
        if good.is_empty() {
            set(&mut edge, "version_mismatch", "已测客户端候选版本均不符合声明");
            target(&mut edge);
        } else if roots.is_empty() && bad.is_empty() {
            set(&mut edge, "embedded_providers", "内嵌客户端候选版本均符合声明，未判定实际加载副本");
        } else if roots.is_empty() {
            set(&mut edge, "client_candidates_mixed", "内嵌候选既有符合要求也有不符的版本，未判定实际加载副本");
        } else if root.is_some_and(|(_, _, m)| m == Match) {
            target(&mut edge);
            if bad.is_empty() {
                set(&mut edge, "satisfied", "客户端候选文件版本符合声明");
            } else {
                set(&mut edge, "root_matches_nested_mismatch", "独立候选版本符合要求，部分内嵌副本不符合声明");
            }
        }
        if roots.len() != ps.len() || files.len() > 1 {
            edge["provider_summary"] = json!({"owner":id,"file_count":files.len(),"matching_files":good.len(),"mismatching_files":bad.len(),
                "examples":examples.into_iter().map(|(matches,nested,file,version)|json!({"matches":matches,"nested":nested,"file":file,"version":version})).collect::<Vec<_>>()});
        }
        edge
    }

    pub(super) fn project(&self, mods: &mut [Value], report: Option<&Value>, graph: &mut Edges) {
        for m in mods {
            let file = m["file"].as_str().unwrap_or_default().to_owned();
            let Some(declarations) = self.declarations.get(&file) else {
                continue;
            };
            let mut statuses = BTreeMap::new();
            if report.is_some() {
                for (k, d) in declarations {
                    if !graph.step() {
                        break;
                    }
                    let edge = self.check(&file, k, d, report, graph);
                    statuses.insert((*k, d.mod_id.as_str(), d.version_range.as_deref()), edge["status"].clone());
                    graph.add(edge);
                }
            }
            // These rows already exist in the response. Never let truncation,
            // a missing declaration, or an old report expose a server verdict.
            for path in ["/diagnosis/dependencies", "/dependencies"] {
                for dep in m.pointer_mut(path).and_then(Value::as_array_mut).into_iter().flatten() {
                    let Some(id) = dep["mod_id"].as_str() else {
                        continue;
                    };
                    if id.starts_with("modrinth:") || id.starts_with("curseforge:") {
                        continue;
                    }
                    let key = (kind(dep["kind"].as_str().unwrap_or_default()), id, dep["version_range"].as_str());
                    let status = statuses.get(&key).cloned().unwrap_or_else(|| json!("client_unverified"));
                    dep["display_status"] = status;
                    dep["verification_scope"] = json!("client_files");
                }
            }
        }
    }
}
fn set(edge: &mut Value, status: &str, label: &str) {
    edge["status"] = json!(status);
    edge["status_label"] = json!(label);
}
