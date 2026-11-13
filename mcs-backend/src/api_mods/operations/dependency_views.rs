//! Read-only relationship projection. Never feeds compatibility or mutation plans.
//! Local declarations and verified direct platform facts coexist even when the
//! recursive platform graph is incomplete and diagnosis uses jar_fallback.
use crate::{mod_scanner::CachedFile, mod_platform::{verified_file_facts, DependencyKind}, modmeta};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
const MAX_WORK: usize = 131_072;
const MAX_EDGES: usize = 8192;
const MAX_BYTES: usize = 2 * 1024 * 1024;
const PER_DIRECTION: usize = 100;
#[derive(Clone)]
struct Target { file: String, version: Option<String>, enabled: bool }
#[derive(Clone)]
struct PlatformTarget { target: Target, project: String, version: Option<String>, file_id: Option<String> }
#[derive(Default)]
struct Edges { rows: Vec<Value>, keys: BTreeSet<String>, local_pairs: BTreeSet<(String,String,String)>, local_ids: BTreeSet<(String,String)>, work: usize, bytes: usize, partial: bool }
impl Edges {
    fn step(&mut self) -> bool {
        self.work += 1;
        if self.work > MAX_WORK { self.partial = true; false } else { true }
    }
    fn add(&mut self, edge: Value) {
        if !self.step() { return; }
        let key = json!([edge["source_file"],edge["target_file"],edge["dependency_id"],edge["source"],edge["kind"],edge["version_range"],edge["target_version"]]).to_string();
        if self.keys.contains(&key) { return; }
        // Reserve both serialized directions before publishing either of them.
        let bytes = edge.to_string().len().saturating_mul(2);
        if self.rows.len() >= MAX_EDGES || self.bytes + bytes > MAX_BYTES { self.partial = true; return; }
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
        None if matches!(kind,"optional"|"embedded"|"tool"|"include"|"incompatible") => ("no_problem","未匹配已安装提供者；非必需关系"),
        None => ("unknown","未匹配已安装提供者；可能嵌入或信息不全"),
        Some(_) if kind == "unknown" => ("unknown","关系类型不明"),
        Some(_) if verdict == Unknown => ("unknown","存在提供者，版本是否满足尚不确定"),
        Some(_) if kind == "incompatible" && verdict == NoMatch => ("no_problem","提供者不在声明的不兼容版本范围内"),
        Some(_) if verdict == NoMatch => ("version_mismatch","存在提供者，但声明的版本不匹配"),
        Some(t) if kind == "incompatible" && t.enabled => ("conflict","声明与该已启用提供者不兼容"),
        Some(t) if !t.enabled => ("disabled","已匹配提供者，但当前已停用"),
        Some(_) => ("satisfied","已匹配已安装提供者（不代表兼容性已确认）"),
    };
    json!({"source_file":from,"target_file":target.map(|t|&t.file),"dependency_id":id,"source":source,
        "kind":kind,"status":status,"status_label":label,"version_range":range,"target_version":target.and_then(|t|t.version.as_deref())})
}
fn verdict(range: Option<&str>, version: Option<&str>) -> modmeta::RangeMatch {
    match (range,version) { (None,_) => modmeta::RangeMatch::Match,
        (Some(r),Some(v)) => modmeta::version_range_verdict(r,v), _ => modmeta::RangeMatch::Unknown }
}
fn runtime(id: &str) -> bool { matches!(id.to_ascii_lowercase().as_str(),"minecraft"|"java"|"fabricloader"|"forge"|"neoforge") }
#[cfg(test)]
mod tests;

pub(super) fn attach(mods: &mut [Value], records: &[CachedFile], report: Option<&Value>) {
    let available = report.is_some();
    let visible: BTreeSet<String> = mods.iter().filter_map(|m|m["file"].as_str().map(str::to_owned)).collect();
    let mut graph = Edges::default();
    let mut local: BTreeMap<String,Vec<Target>> = BTreeMap::new();
    let mut projects: BTreeMap<(String,String),Vec<PlatformTarget>> = BTreeMap::new();
    let mut versions: BTreeMap<(String,String),Vec<PlatformTarget>> = BTreeMap::new();
    let rows: Vec<_> = records.iter().filter(|r|visible.contains(&r.file)).collect();
    if available {
        for row in &rows {
            if !graph.step() { break; }
            for provided in &row.provided {
                if !graph.step() { break; }
                local.entry(provided.id.to_ascii_lowercase()).or_default().push(Target {
                    file:row.file.clone(),version:provided.provider_version.clone(),enabled:row.enabled });
            }
            for matched in &row.enrichment.file_metadata {
                if !graph.step() { break; }
                if verified_file_facts(matched,&row.hashes.sha1,&row.hashes.sha512,row.size).is_none() { graph.partial=true; continue; }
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
            graph.partial |= row.metadata.parse_error.is_some();
            // Cached sync facts do not fully describe nested declarations; the
            // retained mandatory graph only covers enabled server participants.
            graph.partial |= !row.metadata.nested_jars.is_empty() && row.metadata.server_dependencies.is_none();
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
                let Some(facts) = verified_file_facts(matched,&row.hashes.sha1,&row.hashes.sha512,row.size) else { graph.partial=true; continue; };
                let Some(deps) = &facts.dependencies else { graph.partial=true; continue; };
                for dep in deps {
                    if !graph.step() { break; }
                    let source = matched.provider.as_str();
                    graph.partial |= dep.kind == DependencyKind::Unknown;
                    let k = match dep.kind { DependencyKind::Required=>"required",DependencyKind::Optional=>"optional",
                        DependencyKind::Incompatible=>"incompatible",DependencyKind::Embedded=>"embedded",DependencyKind::Tool=>"tool",
                        DependencyKind::Include=>"include",DependencyKind::Unknown=>"unknown" };
                    let id = format!("{source}:{}{}",dep.project_id.as_deref().unwrap_or("version"),dep.version_id.as_ref().map(|v|format!("@{v}")).unwrap_or_default());
                    let candidates: Vec<_> = if let Some(project) = &dep.project_id {
                        projects.get(&(source.into(),project.clone())).into_iter().flatten().collect()
                    } else {
                        dep.version_id.as_ref().and_then(|id|versions.get(&(source.into(),id.clone()))).into_iter().flatten().collect()
                    };
                    if candidates.is_empty() { graph.add(relation(&row.file,None,&id,source,k,None,modmeta::RangeMatch::Unknown)); }
                    for t in candidates {
                        if !graph.step() { break; }
                        if t.target.file==row.file { continue; }
                        let valid = dep.project_id.as_ref().is_none_or(|p|p==&t.project) && dep.version_id.as_ref().is_none_or(|v|t.version.as_ref()==Some(v)||(source=="curseforge"&&t.file_id.as_ref()==Some(v)));
                        graph.add(relation(&row.file,Some(&t.target),&id,source,k,None,
                            if valid {modmeta::RangeMatch::Match} else {modmeta::RangeMatch::NoMatch}));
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
    }
    let mut outgoing: BTreeMap<&str,Vec<&Value>> = BTreeMap::new();
    let mut incoming: BTreeMap<&str,Vec<&Value>> = BTreeMap::new();
    for edge in &graph.rows {
        if let Some(from)=edge["source_file"].as_str() { outgoing.entry(from).or_default().push(edge); }
        if let Some(to)=edge["target_file"].as_str() { incoming.entry(to).or_default().push(edge); }
    }
    for m in mods {
        let file=m["file"].as_str().unwrap_or_default();
        let out=outgoing.get(file).map(Vec::as_slice).unwrap_or(&[]);
        let inc=incoming.get(file).map(Vec::as_slice).unwrap_or(&[]);
        m["dependency_relations"]=json!({"available":available,"partial":graph.partial||out.len()>PER_DIRECTION||inc.len()>PER_DIRECTION,
            "outgoing_total":out.len(),"incoming_total":inc.len(),
            "outgoing":out.iter().take(PER_DIRECTION).collect::<Vec<_>>(),"incoming":inc.iter().take(PER_DIRECTION).collect::<Vec<_>>()});
    }
}
