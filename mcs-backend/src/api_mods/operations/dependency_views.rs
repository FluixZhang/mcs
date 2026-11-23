//! Read-only relationship projection. Never feeds compatibility or mutation plans.
//! Local declarations and verified direct platform facts coexist even when the
//! recursive platform graph is incomplete and diagnosis uses jar_fallback.
use crate::{mod_scanner::CachedFile, mod_platform::{verified_file_facts, DependencyKind}, modmeta};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use crate::relation_settings::RelationSettings;
#[derive(Clone)]
struct Target { file: String, version: Option<String>, enabled: bool }
#[derive(Clone)]
struct PlatformTarget { target: Target, project: String, version: Option<String>, file_id: Option<String> }
#[derive(Default)]
struct Edges { client_sources: BTreeSet<String>, settings: RelationSettings, rows: Vec<Value>, keys: BTreeSet<String>, local_pairs: BTreeSet<(String,String,String)>, local_ids: BTreeSet<(String,String)>, work: usize, bytes: usize, partial: bool, issues: BTreeMap<String,BTreeSet<String>> }
impl Edges {
    fn note(&mut self, file: &str, reason: &str) {
        let issues = self.issues.entry(file.to_owned()).or_default();
        if issues.len() < 6 { issues.insert(reason.chars().take(200).collect()); }
    }
    fn step(&mut self) -> bool {
        if self.work >= self.settings.max_work { self.partial = true; false } else { self.work += 1; true }
    }
    fn add(&mut self, edge: Value) {
        // A client-only root never inherits dedicated-server local verdicts. This
        // guard holds even if a later projection exhausts its work budget.
        if edge["source"] == "file" && edge["verification_scope"] != "client_files"
            && edge["source_file"].as_str().is_some_and(|f| self.client_sources.contains(f)) { return; }
        if !self.step() { return; }
        let key = json!([edge["source_file"],edge["target_file"],edge["dependency_id"],edge["source"],edge["kind"],edge["version_range"],edge["target_version"]]).to_string();
        if self.keys.contains(&key) { return; }
        // Reserve both serialized directions before publishing either of them.
        let bytes = edge.to_string().len().saturating_mul(2);
        if self.rows.len() >= self.settings.max_edges || self.bytes.saturating_add(bytes) > self.settings.max_bytes { self.partial = true; return; }
        self.bytes += bytes;
        self.keys.insert(key);
        if edge["source"] == "file" {
            if let (Some(from),Some(id)) = (edge["source_file"].as_str(),edge["dependency_id"].as_str()) {
                self.local_ids.insert((from.into(),id.into()));
            }
        }
        if edge["source"] == "file" && edge["kind"] == "required" {
            if let (Some(from),Some(to),Some(id)) = (edge["source_file"].as_str(),edge["target_file"].as_str(),edge["dependency_id"].as_str()) {
                self.local_pairs.insert((from.into(),to.into(),id.into()));
            }
        }
        self.rows.push(edge);
    }
}
fn kind(k: &str) -> &str {
    match k { "depends" => "required", "recommends" => "optional", "breaks" => "incompatible", k => k }
}
fn relation(from: &str, target: Option<&Target>, id: &str, source: &str, kind: &str,
    range: Option<&str>, verdict: modmeta::RangeMatch) -> Value {
    use modmeta::RangeMatch::*;
    let (status,label) = match target {
        None if kind == "optional" => ("no_problem","暂未找到对应模组，此项为可选依赖"),
        None if kind == "incompatible" => ("no_problem","暂未匹配到声明的冲突对象"),
        None if matches!(kind,"embedded"|"include") => ("no_problem","未匹配到独立文件，是否随包提供尚未确认"),
        None if kind == "tool" => ("no_problem","暂未匹配到对应工具文件"),
        None => ("unknown","暂未找到对应模组，是否已提供尚不确定"),
        Some(_) if kind == "unknown" => ("unknown","依赖关系类型尚不明确"),
        Some(_) if verdict == Unknown => ("unknown","已找到对应模组，版本是否符合要求尚不确定"),
        Some(_) if kind == "incompatible" && verdict == NoMatch => ("no_problem","对应模组的版本不在声明的冲突范围内"),
        Some(_) if verdict == NoMatch => ("version_mismatch","已找到对应模组，但版本不符合要求"),
        Some(t) if kind == "incompatible" && t.enabled => ("conflict","与已启用的对应模组存在声明冲突"),
        Some(t) if !t.enabled => ("disabled","已找到对应模组，但当前已停用"),
        Some(_) => ("satisfied","已找到对应模组，实际兼容性仍需核对"),
    };
    json!({"source_file":from,"target_file":target.map(|t|&t.file),"dependency_id":id,"source":source,
        "kind":kind,"status":status,"status_label":label,"version_range":range,"target_version":target.and_then(|t|t.version.as_deref())})
}
fn verdict(range: Option<&str>, version: Option<&str>) -> modmeta::RangeMatch {
    match (range,version) { (None,_) => modmeta::RangeMatch::Match,
        (Some(r),Some(v)) => modmeta::version_range_verdict(r,v), _ => modmeta::RangeMatch::Unknown }
}
fn runtime(id: &str) -> bool { matches!(id.to_ascii_lowercase().as_str(),"minecraft"|"java"|"fabricloader"|"forge"|"neoforge") }
mod grouping;
mod names;
mod scopes;
mod shared;
mod nested;
mod direct;
mod client;
#[cfg(test)]
mod tests;

pub(super) fn attach(mods: &mut [Value], records: &[CachedFile], report: Option<&Value>, settings: RelationSettings) {
    let available = report.is_some();
    let visible: BTreeSet<String> = mods.iter().filter_map(|m|m["file"].as_str().map(str::to_owned)).collect();
    let per_direction = settings.per_direction;
    let mut graph = Edges { settings, ..Default::default() };
    let mut names = names::Names::default();
    let mut local: BTreeMap<String,Vec<Target>> = BTreeMap::new();
    let mut projects: BTreeMap<(String,String),Vec<PlatformTarget>> = BTreeMap::new();
    let mut versions: BTreeMap<(String,String),Vec<PlatformTarget>> = BTreeMap::new();
    let rows: Vec<_> = records.iter().filter(|r|visible.contains(&r.file)).collect();
    let facts: BTreeMap<&str,&Value> = report.into_iter().flat_map(|r|r["local_facts"].as_array().into_iter().flatten())
        .filter_map(|r|r["file"].as_str().map(|f|(f,r))).collect();
    let client = client::Inventory::prepare(records, report, &facts, &visible, &mut graph);
    let mut shared = report.and_then(|r| shared::Index::build(records, r, &facts, &visible, &mut graph)).unwrap_or_default();
    shared.annotate(mods, &mut graph);
    if available {
        for row in &rows {
            if !graph.step() { break; }
            for provided in &row.provided {
                if !graph.step() { break; }
                local.entry(provided.id.to_ascii_lowercase()).or_default().push(Target {
                    file:row.file.clone(),version:provided.provider_version.clone(),enabled:row.enabled });
            }
            if let Some(fact) = facts.get(row.file.as_str()) {
                for p in fact["provided"].as_array().into_iter().flatten() {
                    if !graph.step() { break; }
                    if let Some(id) = p["id"].as_str() {
                        local.entry(id.to_ascii_lowercase()).or_default().push(Target {
                            file:row.file.clone(), version:p["provider_version"].as_str().map(str::to_owned),enabled:row.enabled });
                    }
                }
            }
            for matched in &row.enrichment.file_metadata {
                if !graph.step() { break; }
                if verified_file_facts(matched,&row.hashes.sha1,&row.hashes.sha512,row.size).is_none() { graph.note(&row.file,"平台文件证据未通过校验，相关匹配待确认"); continue; }
                names.verified_match(matched,&mut graph);
                let target = PlatformTarget {
                    target:Target {file:row.file.clone(),version:row.metadata.version.clone(),enabled:row.enabled},
                    project:matched.project_id.clone(),version:matched.version_id.clone(),file_id:matched.file_id.clone() };
                projects.entry((matched.provider.as_str().into(),matched.project_id.clone())).or_default().push(target.clone());
                for id in matched.version_id.iter().chain(matched.file_id.iter().filter(|_|matched.provider.as_str()=="curseforge")) {
                    if !graph.step() { break; }
                    versions.entry((matched.provider.as_str().into(),id.clone())).or_default().push(target.clone());
                }
            }
        }
        // Preserve measured runtime/local diagnostic statuses, without treating
        // a platform's opaque project ID as a local loader mod ID.
        for m in mods.iter() {
            if !graph.step() { break; }
            let Some(file) = m["file"].as_str() else { continue; };
            let diagnosis = &m["diagnosis"];
            if let Some(deps) = diagnosis["dependencies"].as_array() {
                for dep in deps {
                    if !graph.step() { break; }
                    let Some(id) = dep["mod_id"].as_str() else { continue; };
                    if diagnosis["metadata_assessment"]["dependency_source"] != "jar_fallback"
                        && (id.starts_with("modrinth:")||id.starts_with("curseforge:")) { continue; }
                    let target = dep["provider_file"].as_str().filter(|f|visible.contains(*f));
                    graph.add(json!({"source_file":file,"target_file":target,"dependency_id":id,"source":"file",
                        "kind":kind(dep["kind"].as_str().unwrap_or("unknown")),"status":dep["status"],"status_label":dep["status_label"],
                        "version_range":dep["version_range"],"target_version":dep["provider_version"]}));
                }
            }
        }
        for row in &rows {
            if !graph.step() { break; }
            let parse_failed = facts.get(row.file.as_str()).and_then(|f|f.get("parse_error"))
                .map(|error|!error.is_null()).unwrap_or(row.metadata.parse_error.is_some());
            if parse_failed { graph.note(&row.file,"本地描述文件读取失败"); }
            if let Some(fact) = facts.get(row.file.as_str()) {
                if fact["complete"] != true {
                    let message = fact["issues"].as_array().and_then(|a|a.first()).and_then(Value::as_str)
                        .unwrap_or("本地嵌套依赖读取未完成");
                    graph.note(&row.file,message);
                }
                for dep in fact["dependencies"].as_array().into_iter().flatten() {
                    if !graph.step() { break; }
                    let Some(id) = dep["mod_id"].as_str() else { continue; };
                    if runtime(id) { continue; }
                    let range = dep["version_range"].as_str();
                    let targets = local.get(&id.to_ascii_lowercase()).map(Vec::as_slice).unwrap_or(&[]);
                    if targets.is_empty() { graph.add(relation(&row.file,None,id,"file","required",range,modmeta::RangeMatch::Unknown)); }
                    for target in targets {
                        if !graph.step() { break; }
                        if target.file != row.file { graph.add(relation(&row.file,Some(target),id,"file","required",range,verdict(range,target.version.as_deref()))); }
                    }
                }
            } else if !row.metadata.nested_jars.is_empty() {
                graph.note(&row.file,"旧报告未记录嵌套读取状态，请重新运行依赖分析");
            }
            // Direct local declarations are evidence in their own right, even
            // if the compatibility policy selected a platform relation source.
            for (deps,k) in [(&row.metadata.depends,"required"),(&row.metadata.recommends,"optional"),(&row.metadata.breaks,"incompatible")] {
                for dep in deps {
                    if !graph.step() { break; }
                    if runtime(&dep.mod_id) { continue; } // Already measured in diagnosis.
                    let targets = local.get(&dep.mod_id.to_ascii_lowercase()).map(Vec::as_slice).unwrap_or(&[]);
                    if targets.is_empty() { graph.add(relation(&row.file,None,&dep.mod_id,"file",k,dep.version_range.as_deref(),modmeta::RangeMatch::Unknown)); }
                    for t in targets {
                        if !graph.step() { break; }
                        if t.file != row.file { graph.add(relation(&row.file,Some(t),&dep.mod_id,"file",k,
                            dep.version_range.as_deref(),verdict(dep.version_range.as_deref(),t.version.as_deref()))); }
                    }
                }
            }
            for matched in &row.enrichment.file_metadata {
                if !graph.step() { break; }
                let Some(facts) = verified_file_facts(matched,&row.hashes.sha1,&row.hashes.sha512,row.size) else { graph.note(&row.file,"平台文件证据未通过校验，相关匹配待确认"); continue; };
                let Some(deps) = &facts.dependencies else { graph.note(&row.file,"平台未提供直接关系字段"); continue; };
                for dep in deps {
                    if !graph.step() { break; }
                    let source = matched.provider.as_str();
                    if dep.kind == DependencyKind::Unknown { graph.note(&row.file,"平台关系类型待确认"); }
                    let k = match dep.kind { DependencyKind::Required=>"required",DependencyKind::Optional=>"optional",
                        DependencyKind::Incompatible=>"incompatible",DependencyKind::Embedded=>"embedded",DependencyKind::Tool=>"tool",
                        DependencyKind::Include=>"include",DependencyKind::Unknown=>"unknown" };
                    let id = format!("{source}:{}{}",dep.project_id.as_deref().unwrap_or("version"),dep.version_id.as_ref().map(|v|format!("@{v}")).unwrap_or_default());
                    let candidates: Vec<_> = if let Some(project) = &dep.project_id {
                        projects.get(&(source.into(),project.clone())).into_iter().flatten().collect()
                    } else {
                        dep.version_id.as_ref().and_then(|id|versions.get(&(source.into(),id.clone()))).into_iter().flatten().collect()
                    };
                    if candidates.is_empty() { graph.add(names.annotate(relation(&row.file,None,&id,source,k,None,modmeta::RangeMatch::Unknown),source,dep)); }
                    for t in candidates {
                        if !graph.step() { break; }
                        if t.target.file==row.file { continue; }
                        let valid = dep.project_id.as_ref().is_none_or(|p|p==&t.project) && dep.version_id.as_ref().is_none_or(|v|t.version.as_ref()==Some(v)||(source=="curseforge"&&t.file_id.as_ref()==Some(v)));
                        graph.add(names.annotate(relation(&row.file,Some(&t.target),&id,source,k,None,
                            if valid {modmeta::RangeMatch::Match} else {modmeta::RangeMatch::NoMatch}),source,dep));
                    }
                }
            }
        }
        // Include server/nested mandatory declarations captured by the diagnostic
        // graph, without using its candidate-retention list as a reverse index.
        if let Some(files) = report.and_then(|r|r["disable_graph"].as_array()) {
            for row in files {
                if !graph.step() { break; }
                let Some(from) = row["file"].as_str().filter(|f|visible.contains(*f)) else { continue; };
                for dep in row["dependencies"].as_array().into_iter().flatten() {
                    if !graph.step() { break; }
                    let Some(id) = dep["dependency"].as_str() else { continue; };
                    // Platform facts above are stronger, typed, and hash-verified.
                    if id.starts_with("modrinth:")||id.starts_with("curseforge:") { continue; }
                    if dep["providers"].as_array().is_none_or(Vec::is_empty)
                        && dep["uncertain_providers"].as_array().is_none_or(Vec::is_empty)
                        && !graph.local_ids.contains(&(from.into(),id.into())) {
                        graph.add(relation(from,None,id,"file","required",None,modmeta::RangeMatch::Unknown));
                    }
                    for (field,known) in [("providers",true),("uncertain_providers",false)] {
                        for file in dep[field].as_array().into_iter().flatten().filter_map(Value::as_str) {
                            if !graph.step() { break; }
                            if file==from || !visible.contains(file) { continue; }
                            if graph.local_pairs.contains(&(from.into(),file.into(),id.into())) { continue; }
                            let target = Target {file:file.into(),version:None,enabled:true};
                            graph.add(relation(from,Some(&target),id,"file","required",None,
                                if known {modmeta::RangeMatch::Match} else {modmeta::RangeMatch::Unknown}));
                        }
                    }
                }
            }
        }
        scopes::attach(&mut graph, &rows, &facts, &local);
    }
    // Provider ambiguity is a dependency question, not a duplicate archive warning.
    // Count distinct enabled physical files (not repeated cache/report evidence).
    let ambiguous_ids: BTreeSet<_> = local.iter().filter_map(|(id, targets)| {
        let mut active = targets.iter().filter(|t| t.enabled).map(|t| &t.file);
        active.next().is_some_and(|first| active.any(|file| file != first)).then_some(id.as_str())
    }).collect();
    let ambiguous_edges: BTreeSet<_> = graph.rows.iter().filter(|e| e["status"] == "ambiguous_provider")
        .map(|e| (e["source_file"].as_str().unwrap_or_default().to_string(), e["dependency_id"].as_str().unwrap_or_default().to_string())).collect();
    for edge in &mut graph.rows {
        if edge["status"] != "satisfied" { continue; }
        let id = edge["dependency_id"].as_str().unwrap_or_default();
        if (edge["source"] == "file" && !runtime(id) && ambiguous_ids.contains(id.to_ascii_lowercase().as_str()))
            || ambiguous_edges.contains(&(edge["source_file"].as_str().unwrap_or_default().to_string(), id.to_owned())) {
            edge["status"] = json!("ambiguous_provider"); edge["status_label"] = json!("多个文件提供此模组");
        }
    }
    nested::project(mods, &mut graph, &mut shared, &rows, &facts);
    shared.normalize(&mut graph);
    direct::project(mods, &mut graph, &shared, &rows, &facts);
    client.project(mods, report, &mut graph);
    let grouped = grouping::group(&graph.rows, &mut graph.partial, graph.settings.max_bytes);
    let mut outgoing: BTreeMap<&str,Vec<&Value>> = BTreeMap::new();
    let mut incoming: BTreeMap<&str,Vec<std::borrow::Cow<'_, Value>>> = BTreeMap::new();
    for edge in &grouped {
        if let Some(from)=edge["source_file"].as_str() { outgoing.entry(from).or_default().push(edge); }
        if edge["provided_in_source"] != true {
            if let Some(to)=edge["target_file"].as_str() {
                if let Some(row) = shared.incoming(&mut graph, to, edge) { incoming.entry(to).or_default().push(row); }
            }
        }
    }
    for m in mods {
        let file=m["file"].as_str().unwrap_or_default();
        let out=outgoing.get(file).map(Vec::as_slice).unwrap_or(&[]);
        let inc=incoming.get(file).map(Vec::as_slice).unwrap_or(&[]);
        let mut out_issues: Vec<String> = graph.issues.get(file).into_iter().flatten().cloned().collect();
        let mut in_issues = Vec::new();
        if graph.partial {
            out_issues.push("关系构建达到预算，仅展示已读取部分；展示预算见全局「配置管理 → 模组依赖关系」".into());
            in_issues.push("关系构建达到预算，反向关系可能缺项；展示预算见全局「配置管理 → 模组依赖关系」".into());
        }
        if !graph.issues.is_empty() {
            let examples = graph.issues.keys().take(2).cloned().collect::<Vec<_>>().join("、");
            in_issues.push(format!("{} 个模组的依赖来源待确认，反向关系可能缺项（如 {examples}）",graph.issues.len()));
        }
        if out.len()>per_direction { out_issues.push(format!("正向共 {} 项，本次仅返回前 {per_direction} 项",out.len())); }
        if inc.len()>per_direction { in_issues.push(format!("反向共 {} 项，本次仅返回前 {per_direction} 项",inc.len())); }
        let fact=facts.get(file).copied();
        let client_scoped = graph.client_sources.contains(file);
        m["dependency_relations"]=json!({"available":available,"partial":!out_issues.is_empty()||!in_issues.is_empty(),
            "outgoing_partial":!out_issues.is_empty(),"incoming_partial":!in_issues.is_empty(),
            "outgoing_issues":out_issues,"incoming_issues":in_issues,
            "outgoing_total":out.len(),"incoming_total":inc.len(),
            "outgoing":out.iter().take(per_direction).collect::<Vec<_>>(),"incoming":inc.iter().take(per_direction).collect::<Vec<_>>()});
        if client_scoped {
            m["dependency_relations"]["verification_scope"] = json!("client_files");
            m["dependency_relations"]["client_inventory_complete"] = json!(client.complete);
        }
        // A matching explicit report can have newer parser facts than sync;
        // update display only, never rewrite the cache or infer a library role.
        if let Some(fact)=fact {
            if let Some(error)=fact.get("parse_error") { m["parse_error"]=error.clone(); }
            if let Some(role)=fact.get("archive_kind") { m["archive_kind"]=role.clone(); }
        }
    }
}
