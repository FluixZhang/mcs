//! Evidence for a presentation-only Fabric relationship. Never resolve a
//! dependency by picking a winner from the (possibly truncated) edge list.
use super::*;

pub(super) struct Shared {
    pub(super) by_file: BTreeMap<String, BTreeSet<String>>,
    pub(super) standalone_shared: bool,
    pub(super) owner: String,
    pub(super) root: String,
    pub(super) version: String,
    // Kept separate from homogeneous shared copies: a nested `provides`
    // establishes an advertised name, not that the canonical library is bundled.
    pub(super) aliases: bool,
    pub(super) alias_files: BTreeSet<String>,
    pub(super) alias_examples: BTreeSet<(String, String, String)>,
    pub(super) root_primary: bool,
    nested_primary: bool,
    mixed_owners: bool,
    aliases_confirmed: bool,
    versions: BTreeSet<String>,
    nested_examples: BTreeSet<(String, String)>,
}

#[derive(Default)]
pub(super) struct Index {
    pub(super) ids: BTreeMap<String, Shared>,
    pub(super) fabric: BTreeSet<String>,
    // A reverse relationship names the outer archive. This directional proof
    // is per target and does not require resolving the requested loader ID.
    nested_aliases: BTreeMap<String, BTreeSet<String>>,
    matches: BTreeMap<(String, String), bool>,
}

impl Index {
    pub(super) fn build(records: &[CachedFile], report: &Value, facts: &BTreeMap<&str, &Value>, visible: &BTreeSet<String>, graph: &mut Edges) -> Option<Self> {
        if report["facts_context"]["loader"] != "fabric" { return None; }
        // Verify coverage, not just visible/successfully enriched files. A
        // missing fact could conceal another root owner in any enabled jar.
        let manifest = report["files"].as_array()?;
        if manifest.len() != records.len() || facts.len() != records.len() || report["local_facts"].as_array()?.len() != facts.len() { return None; }
        let mut hashes = BTreeMap::new();
        for entry in manifest {
            if !graph.step() { return None; }
            if hashes.insert(entry["file"].as_str()?, entry["sha512"].as_str()?).is_some() { return None; }
        }
        let mut index = Self::default();
        let mut blocked = BTreeSet::new();
        for row in records {
            if !graph.step() { return None; }
            if row.hashes.sha512.len() != 128 || !row.hashes.sha512.bytes().all(|b| b.is_ascii_hexdigit())
                || hashes.remove(row.file.as_str())? != row.hashes.sha512 || row.missing_ms.is_some() || row.enabled != row.file.ends_with(".jar") { return None; }
            if !row.enabled { continue; }
            let fact = facts.get(row.file.as_str())?;
            if fact["complete"] != true || !fact.get("parse_error")?.is_null() || !fact["issues"].as_array()?.is_empty() { return None; }
            let metadata = fact["metadata"].as_object()?;
            let fabric = metadata.get("descriptor").and_then(Value::as_str) == Some("fabric.mod.json");
            if fabric { index.fabric.insert(row.file.clone()); }
            let mut measured = BTreeSet::new();
            for raw in fact["provided"].as_array()? {
                if !graph.step() { return None; }
                let p: modmeta::ProvidedId = serde_json::from_value(raw.clone()).ok()?;
                let id = p.id.to_ascii_lowercase();
                let version = p.provider_version.as_deref().unwrap_or_default();
                if !fabric || p.provider_mod_id.trim().is_empty() || p.provider_mod_id.len() > 128 || version.len() > 256 || version.trim().is_empty() || version == "*" || version.contains("${") || version.eq_ignore_ascii_case("unknown") || p.depth > 2 {
                    blocked.insert(id);
                } else {
                    let shared = index.ids.entry(id.clone()).or_insert_with(|| Shared {
                        by_file: BTreeMap::new(), standalone_shared: false, owner: p.provider_mod_id.clone(), root: String::new(), version: String::new(), aliases: false, alias_files: BTreeSet::new(), alias_examples: BTreeSet::new(),
                        root_primary: false, nested_primary: false, mixed_owners: false, aliases_confirmed: true,
                        versions: BTreeSet::new(), nested_examples: BTreeSet::new(),
                    });
                    shared.by_file.entry(row.file.clone()).or_default().insert(version.into());
                    shared.versions.insert(version.into());
                    shared.mixed_owners |= shared.owner != p.provider_mod_id;
                    if p.id != p.provider_mod_id {
                        shared.alias_files.insert(row.file.clone());
                        shared.alias_examples.insert((row.file.chars().take(255).collect(), p.provider_mod_id.clone(), version.into()));
                        if shared.alias_examples.len() > 8 { shared.alias_examples.pop_last(); }
                    }
                    if p.depth <= 1 {
                        if (!shared.root.is_empty() && (shared.root != row.file || shared.version != version))
                            || fact["metadata"]["mod_id"] != p.provider_mod_id || fact["metadata"]["version"] != version
                            || (p.depth == 0 && p.id != p.provider_mod_id) {
                            blocked.insert(id.clone());
                        }
                        shared.root_primary |= p.depth == 0;
                        shared.root = row.file.clone();
                        shared.version = version.into();
                    } else {
                        shared.nested_primary |= p.id == p.provider_mod_id;
                        // Installed filenames are filesystem components; cap both
                        // count and text even if presented with a malformed cache.
                        let file: String = row.file.chars().take(255).collect();
                        shared.nested_examples.insert((file, version.into()));
                        if shared.nested_examples.len() > 3 { shared.nested_examples.pop_last(); }
                    }
                }
                measured.insert(p);
            }
            // Confirm actual nested-only alias declarations per archive, separately
            // from whether any particular provider qualifies for the outgoing view.
            let mut nested_only = BTreeSet::new();
            let mut other = BTreeSet::new();
            for p in &measured {
                if !graph.step() { return None; }
                let id = p.id.to_ascii_lowercase();
                if matches!(p.depth, 1 | 2) && p.id != p.provider_mod_id {
                    let primary = modmeta::ProvidedId { id: p.provider_mod_id.clone(), depth: if p.depth == 1 { 0 } else { 2 }, ..p.clone() };
                    if measured.contains(&primary) {
                        if p.depth == 2 && fabric { nested_only.insert(id.clone()); }
                    } else {
                        if let Some(s) = index.ids.get_mut(&id) { s.aliases_confirmed = false; }
                        other.insert(id.clone());
                    }
                }
                if p.depth != 2 || p.id == p.provider_mod_id { other.insert(id); }
            }
            // Sync-only declarations (including client-only alternatives) veto proof.
            for p in &row.provided {
                if !graph.step() { return None; }
                if !measured.contains(p) {
                    let id = p.id.to_ascii_lowercase();
                    other.insert(id.clone()); blocked.insert(id);
                }
            }
            if let Some(id) = fact["metadata"]["mod_id"].as_str() { other.insert(id.to_ascii_lowercase()); }
            if let Some(id) = &row.metadata.mod_id { other.insert(id.to_ascii_lowercase()); }
            nested_only.retain(|id| !other.contains(id));
            if !nested_only.is_empty() { index.nested_aliases.insert(row.file.clone(), nested_only); }
        }
        index.ids.retain(|id, p| {
            p.standalone_shared = p.by_file.len() > 1 && visible.contains(&p.root);
            p.aliases = !p.alias_files.is_empty() && !p.nested_primary && p.aliases_confirmed
                && (p.root.is_empty() || p.root_primary || p.mixed_owners);
            !blocked.contains(id) && (p.aliases || (!p.mixed_owners && (p.alias_files.is_empty() || !p.root.is_empty())))
        });
        Some(index)
    }

    /// A nested component is not the target archive's identity. Remove only
    /// candidate evidence in this direction; preserve explicit outer-file
    /// requirements (and their own status, range, name and attribution).
    pub(super) fn incoming<'a>(&self, graph: &mut Edges, target: &str, group: &'a Value) -> Option<std::borrow::Cow<'a, Value>> {
        use std::borrow::Cow;
        if graph.partial || (self.ids.is_empty() && self.nested_aliases.is_empty()) { return Some(Cow::Borrowed(group)); }
        let evidence = group["evidence"].as_array()?;
        if evidence.len() > graph.settings.max_work.saturating_sub(graph.work) {
            graph.partial = true;
            return Some(Cow::Borrowed(group));
        }
        graph.work += evidence.len();
        let carrier = |e: &Value| {
            if e["source"] != "file" { return false; }
            let Some(id) = e["dependency_id"].as_str() else { return false; };
            let id = id.to_ascii_lowercase();
            if self.nested_aliases.get(target).is_some_and(|ids| ids.contains(&id)) { return true; }
            let Some(p) = self.ids.get(&id) else { return false; };
            p.by_file.len() > 1 && p.root != target
                && p.by_file.get(target).is_some_and(|vs| e["target_version"].as_str().is_some_and(|v| vs.contains(v)))
                && (p.root.is_empty() || verdict(e["version_range"].as_str(), Some(&p.version)) == modmeta::RangeMatch::Match)
        };
        let kept: Vec<_> = evidence.iter().filter(|e| !carrier(e)).collect();
        if kept.len() == evidence.len() { return Some(Cow::Borrowed(group)); }
        let (first, others) = kept.split_first()?;
        Some(Cow::Owned(grouping::regroup_target(group, first, others.iter().map(|e| (*e).clone()))))
    }

    pub(super) fn providers(&mut self, graph: &mut Edges, file: &str, id: &str, k: &str, range: Option<&str>) -> Option<&Shared> {
        if !matches!(k, "required" | "optional") || runtime(id) || !self.fabric.contains(file) { return None; }
        let id = id.to_ascii_lowercase();
        let p = self.ids.get(&id)?;
        if p.aliases { return None; } // alias carriers are not shared/bundled copies
        if let Some(r) = range.filter(|r| r.trim() != "*") {
            // Evaluate each distinct range only once; never infer a match from
            // the prefix checked before the work limit.
            let matched = self.matches.entry((id, r.to_owned())).or_insert_with(||
                p.versions.iter().all(|v| graph.step() && verdict(Some(r), Some(v)) == modmeta::RangeMatch::Match));
            if !*matched { return None; }
        }
        Some(p)
    }

    fn matching(&mut self, graph: &mut Edges, file: &str, id: &str, k: &str, range: Option<&str>) -> Option<&Shared> {
        if !self.ids.get(&id.to_ascii_lowercase()).is_some_and(|p| p.standalone_shared) { return None; }
        self.providers(graph, file, id, k, range)
    }

    pub(super) fn annotate(&mut self, mods: &mut [Value], graph: &mut Edges) {
        if self.ids.is_empty() { return; }
        for m in mods {
            let file = m["file"].as_str().unwrap_or_default().to_owned();
            if let Some(deps) = m.pointer_mut("/diagnosis/dependencies").and_then(Value::as_array_mut) {
                for dep in deps {
                    if !graph.step() { return; }
                    if dep["status"] == "ambiguous_provider" && dep.get("version_range").is_some_and(|v| v.is_string() || v.is_null()) && self.matching(graph, &file, dep["mod_id"].as_str().unwrap_or_default(),
                        kind(dep["kind"].as_str().unwrap_or_default()), dep["version_range"].as_str()).is_some() {
                        dep["display_status"] = json!("shared_provider");
                    }
                }
            }
        }
    }

    pub(super) fn normalize(&mut self, graph: &mut Edges) {
        if self.ids.is_empty() { return; }
        let mut rows = std::mem::take(&mut graph.rows);
        let mut seen = BTreeSet::new();
        rows.retain_mut(|edge| {
            if edge["source"] != "file" || !matches!(edge["status"].as_str(), Some("satisfied" | "ambiguous_provider")) { return true; }
            let file = edge["source_file"].as_str().unwrap_or_default();
            let id = edge["dependency_id"].as_str().unwrap_or_default();
            let k = edge["kind"].as_str().unwrap_or_default();
            let range = edge["version_range"].as_str();
            let Some(p) = self.matching(graph, file, id, k, range) else { return true; };
            if !edge["target_file"].as_str().map_or(edge["status"] == "ambiguous_provider", |f| edge["target_version"].is_string() && p.by_file.contains_key(f)) { return true; }
            if !seen.insert((file.to_owned(), id.to_owned(), k.to_owned(), range.map(str::to_owned))) { return false; }
            edge["status"] = json!("shared_provider");
            edge["status_label"] = json!("独立文件与内嵌副本提供同一模组，版本均符合声明");
            edge["target_file"] = json!(p.root);
            edge["target_version"] = json!(p.version);
            edge["shared_provider"] = json!({"provider_mod_id":p.owner,"file_count":p.by_file.len(),
                "nested_examples":p.nested_examples.iter().map(|(f,v)|json!({"file":f,"version":v})).collect::<Vec<_>>()});
            true
        });
        graph.rows = rows;
    }
}
