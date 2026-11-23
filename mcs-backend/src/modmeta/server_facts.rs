//! Bounded, content-deduplicated server-visible jar-in-jar facts.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};

pub(super) struct Facts {
    pub dependencies: Vec<ModDependencyRef>,
    pub nested_declarers: Option<Vec<NestedDependencyDeclarer>>,
    pub provided: Vec<ProvidedId>,
    pub languages: Vec<(String, String)>,
    pub has_language_providers: bool,
    pub complete: bool,
    pub issues: Vec<String>,
}
// Archive payloads include ordinary libraries/models, not just small descriptors.
// Descriptor reads retain MAX_MOD_METADATA_BYTES (8 MiB).
const MAX_NESTED_ARCHIVE_BYTES: u64 = 32 * 1024 * 1024;
struct Budget { unique_bytes: u64, read_bytes: u64, jars: usize, members: usize }
struct Pending { bytes: Vec<u8>, depth: usize, scope: String }

pub(super) fn collect<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, metadata: &ModMetadata, loader: Option<crate::modpack::ModLoaderType>) -> Facts {
    let mut out = Facts { dependencies: Vec::new(), nested_declarers: Some(Vec::new()), provided: Vec::new(), languages: Vec::new(), has_language_providers: false, complete: true, issues: Vec::new() };
    let mut budget = Budget { unique_bytes: 64 * 1024 * 1024, read_bytes: 128 * 1024 * 1024, jars: 256, members: 512 };
    let mut seen = HashSet::new(); let mut queue = VecDeque::new();
    if declarations(archive, metadata, loader, 0, "root", &mut out) {
        enqueue(archive, metadata, 0, "root", &mut budget, &mut seen, &mut queue, &mut out);
    }
    // Breadth first: identical bytes are first seen at their shallowest depth.
    // Shared Porting Lib modules in Create must not exhaust the budget repeatedly.
    while let Some(node) = queue.pop_front() {
        let Ok(mut nested) = zip::ZipArchive::new(std::io::Cursor::new(node.bytes)) else { issue(&mut out, &node.scope, "嵌套 Jar 归档无效"); continue };
        let child = parse_archive(&mut nested, Path::new(&node.scope), loader);
        if declarations(&mut nested, &child, loader, node.depth, &node.scope, &mut out) {
            enqueue(&mut nested, &child, node.depth, &node.scope, &mut budget, &mut seen, &mut queue, &mut out);
        }
    }
    if !out.complete { out.nested_declarers = None; }
    if let Some(edges) = &mut out.nested_declarers { edges.sort(); edges.dedup(); }
    out.languages.sort(); out.languages.dedup();
    out.dependencies.sort_by(|a, b| (&a.mod_id, &a.version_range).cmp(&(&b.mod_id, &b.version_range)));
    out.dependencies.dedup(); dedup_provided(&mut out.provided);
    out
}
// Attribution is optional display evidence; an oversized descriptor must not
// inflate the report or change authoritative dependency/installation policy.
fn record_declarer(out: &mut Facts, owner: &str, id: &str, range: Option<&str>) {
    let Some(edges) = &mut out.nested_declarers else { return };
    if edges.len() >= 256 || owner.is_empty() || owner.len() > 128 || id.len() > 128 || range.is_some_and(|v| v.len() > 256) {
        out.nested_declarers = None;
        return;
    }
    edges.push(NestedDependencyDeclarer { mod_id: id.into(), version_range: range.map(str::to_owned), declarer_mod_id: owner.into() });
}
fn issue(out: &mut Facts, scope: &str, message: impl AsRef<str>) {
    out.complete = false;
    if out.issues.len() < 8 { out.issues.push(format!("{scope}: {}", message.as_ref()).chars().take(768).collect()); }
}
fn declarations<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, metadata: &ModMetadata, loader: Option<crate::modpack::ModLoaderType>, depth: usize, scope: &str, out: &mut Facts) -> bool {
    out.has_language_providers |= module_declares_language_provider(archive);
    out.has_language_providers |= ["META-INF/services/net.neoforged.neoforgespi.language.IModLanguageLoader", "META-INF/services/net.minecraftforge.forgespi.language.IModLanguageProvider"]
        .iter().any(|name| archive.by_name(name).is_ok());
    if let Some(bytes) = read_bounded_entry(archive, "META-INF/MANIFEST.MF") {
        if let Ok(text) = std::str::from_utf8(&bytes) {
            let main = text.split("\n\n").next().unwrap_or(text).replace("\r", "").replace("\n ", "");
            out.has_language_providers |= main.lines().take_while(|line| !line.is_empty()).filter_map(|line| line.split_once(':'))
                .any(|(key, value)| key.eq_ignore_ascii_case("FMLModType") && value.trim() == "LANGPROVIDER");
        }
    }
    if is_declared_library(metadata) {
        if let Some(error)=&metadata.parse_error { issue(out,scope,error); return false; }
        // Libraries may contain declared language/mod providers. Traverse them
        // under the same budgets rather than treating missing mods.toml as failure.
        return true;
    }
    if !descriptor_matches_loader(metadata, loader) {
        use crate::modpack::ModLoaderType::*;
        let expected: &[&str] = match loader { Some(Fabric) => &["fabric.mod.json"], Some(Forge) => &["META-INF/mods.toml", "mcmod.info"], Some(NeoForge) => &["META-INF/neoforge.mods.toml", "META-INF/mods.toml"], _ => &[] };
        if expected.iter().any(|name| archive.by_name(name).is_ok()) { issue(out, scope, metadata.parse_error.as_deref().unwrap_or("当前 Loader 元数据无效")); }
        return false;
    }
    if metadata.environment == Some(ModEnvironment::Client) { return false }
    if let Some(languages) = &metadata.language_requirements {
        out.languages.extend(languages.iter().cloned());
    } else { issue(out, scope, "语言 Loader 声明不可用"); }
    if out.dependencies.len() + metadata.depends.len() > 2048 { issue(out, scope, "依赖条目超过2048"); return false }
    out.dependencies.extend(metadata.depends.iter().cloned());
    let descriptor = metadata.descriptor.as_deref().unwrap_or_default();
    if depth != 0 && !descriptor.ends_with(".toml") {
        if let Some(owner) = &metadata.mod_id {
            for dep in &metadata.depends { record_declarer(out, owner, &dep.mod_id, dep.version_range.as_deref()); }
        }
    }
    if descriptor == "fabric.mod.json" {
        if let Some(value) = read_bounded_entry(archive, descriptor).and_then(|bytes| parse_fabric_mod_json(&bytes)) {
            collect_fabric_provided(&value, if depth == 0 { 0 } else { 2 }, None, &mut out.provided);
        } else { issue(out, scope, "Fabric 描述文件无法完整读取"); }
    } else if descriptor.ends_with(".toml") {
        if let Some(mut value) = read_bounded_entry(archive, descriptor).and_then(|bytes| std::str::from_utf8(&bytes).ok().and_then(|text| toml::from_str::<toml::Value>(text).ok())) {
            if depth != 0 && out.nested_declarers.is_some() {
                // A multi-mod jar declares edges under dependencies.<owner>, not
                // necessarily under its primary ID. An undeclared owner is not proof.
                let owners: HashSet<_> = value.get("mods").and_then(toml::Value::as_array).into_iter().flatten()
                    .filter_map(|m| m.get("modId").and_then(toml::Value::as_str)).collect();
                visit_forge_dependencies(&value, |owner, id, range, kind, _, server_visible| {
                    if server_visible && kind == "required" {
                        if owners.contains(owner) { record_declarer(out, owner, id, range); }
                        else { out.nested_declarers = None; }
                    }
                });
            }
            if let Some(mods) = value.get_mut("mods").and_then(toml::Value::as_array_mut) { mods.retain(|entry| forge_environment(std::slice::from_ref(entry)) != ModEnvironment::Client); }
            out.provided.extend(forge_provided(&value, if depth == 0 { 0 } else { 2 }));
        } else { issue(out, scope, "Forge 描述文件无法完整读取"); }
    } else if let Some(id) = &metadata.mod_id {
        out.provided.push(ProvidedId { id: id.clone(), provider_mod_id: id.clone(), provider_version: metadata.version.clone(), depth: if depth == 0 { 0 } else { 2 } });
    }
    true
}
fn enqueue<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, metadata: &ModMetadata, depth: usize, scope: &str, budget: &mut Budget, seen: &mut HashSet<[u8; 32]>, queue: &mut VecDeque<Pending>, out: &mut Facts) {
    for path in metadata.nested_jars.iter().collect::<std::collections::BTreeSet<_>>() {
        if budget.members == 0 { issue(out, scope, "嵌套读取次数达到上限"); return }
        budget.members -= 1;
        let limit = budget.read_bytes.min(MAX_NESTED_ARCHIVE_BYTES);
        let bytes = (|| -> Result<Vec<u8>, String> {
            let file = archive.by_name(path).map_err(|e| format!("找不到嵌套 Jar {path}: {e}"))?;
            if file.size() > limit { return Err(format!("{path} 大小 {} 超过读取上限 {limit}", file.size())) }
            let size = file.size();
            read_nested_bytes(file, size, &mut budget.read_bytes).map_err(|e| format!("{path} 读取失败: {e}"))
        })();
        let bytes = match bytes { Ok(bytes) => bytes, Err(error) => { issue(out, scope, error); continue } };
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        if seen.contains(&hash) { continue }
        if depth >= 8 { issue(out, scope, format!("{path} 超过嵌套深度上限")); continue }
        if budget.jars == 0 || bytes.len() as u64 > budget.unique_bytes { issue(out, scope, format!("{path} 超过唯一嵌套 Jar 的数量/字节预算")); continue }
        budget.jars -= 1; budget.unique_bytes -= bytes.len() as u64; seen.insert(hash);
        queue.push_back(Pending { bytes, depth: depth + 1, scope: format!("{scope}/{path}") });
    }
}

// A fixed, declared-size allocation avoids read_to_end's geometric growth and
// EOF-probe reallocation. The extra byte detects dishonest sizes; even that byte
// is charged. Failed/CRC-invalid reads do not refund bytes already returned.
pub(super) fn read_nested_bytes(mut reader: impl Read, size: u64, remaining: &mut u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Error, ErrorKind};
    if size > MAX_NESTED_ARCHIVE_BYTES || size > *remaining {
        return Err(Error::new(ErrorKind::InvalidData, "nested archive exceeds byte budget"));
    }
    let mut bytes = vec![0; size as usize + 1];
    let mut used = 0;
    loop {
        if *remaining == 0 {
            return Err(Error::new(ErrorKind::InvalidData, "nested archive read budget exhausted before EOF"));
        }
        let end = bytes.len().min(used + (*remaining).min(bytes.len() as u64) as usize);
        let count = match reader.read(&mut bytes[used..end]) {
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            // A decoder may consume bytes before reporting a CRC/error without
            // returning a count. Charge the entire requested slice conservatively.
            Err(error) => { *remaining -= (end - used) as u64; return Err(error); }
            Ok(count) => count,
        };
        *remaining -= count as u64;
        used += count;
        if used as u64 > size {
            return Err(Error::new(ErrorKind::InvalidData, "nested archive exceeds declared size"));
        }
        if count == 0 {
            if used as u64 != size {
                return Err(Error::new(ErrorKind::UnexpectedEof, "truncated nested archive"));
            }
            bytes.truncate(used);
            return Ok(bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    fn jar(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries { archive.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap(); archive.write_all(bytes).unwrap(); }
        archive.finish().unwrap().into_inner()
    }
    fn padded_library(size: usize, descriptor: Option<&[u8]>, marker: u8) -> Vec<u8> {
        let build = |padding: usize| {
            let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
            let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            if let Some(text) = descriptor {
                archive.start_file("META-INF/neoforge.mods.toml", options).unwrap();
                archive.write_all(text).unwrap();
            }
            archive.start_file("model.bin", options).unwrap();
            archive.write_all(&vec![marker; padding]).unwrap();
            archive.finish().unwrap().into_inner()
        };
        let overhead = build(0).len();
        let bytes = build(size - overhead);
        assert_eq!(bytes.len(), size);
        bytes
    }
    fn neoforge_facts(children: Vec<(&str, Vec<u8>)>) -> Facts {
        let declarations: Vec<_> = children.iter().map(|(path, _)| serde_json::json!({"path":path})).collect();
        let mut entries = vec![
            ("META-INF/neoforge.mods.toml", b"[[mods]]\nmodId=\"oracle_index\"\nversion=\"1\"\n".to_vec()),
            ("META-INF/jarjar/metadata.json", serde_json::to_vec(&serde_json::json!({"jars":declarations})).unwrap()),
        ];
        entries.extend(children);
        let mut archive = zip::ZipArchive::new(Cursor::new(jar(&entries))).unwrap();
        let loader = Some(crate::modpack::ModLoaderType::NeoForge);
        let metadata = parse_archive(&mut archive, Path::new("oracle_index.jar"), loader);
        collect(&mut archive, &metadata, loader)
    }
    #[test]
    fn atm10_sized_ordinary_library_and_nested_mod_are_both_accepted() {
        assert_eq!(MAX_MOD_METADATA_BYTES, 8 * 1024 * 1024);
        for descriptor in [None, Some(&b"[[mods]]\nmodId=\"child\"\nversion=\"1\"\n[[dependencies.child]]\nmodId=\"actual_dependency\"\ntype=\"required\"\nside=\"BOTH\"\n"[..])] {
            let child = padded_library(16_430_936, descriptor, 0);
            let facts = neoforge_facts(vec![("langchain4j-embeddings-all-minilm-l6-v2-q-1.0.0-beta5.jar", child)]);
            assert!(facts.complete, "{:?}", facts.issues);
            assert_eq!(facts.dependencies.iter().any(|d| d.mod_id == "actual_dependency"), descriptor.is_some());
            assert_eq!(facts.provided.iter().any(|p| p.id == "child" && p.depth == 2), descriptor.is_some());
        }
    }
    #[test]
    fn nested_archive_above_32_mib_is_rejected() {
        let facts = neoforge_facts(vec![("oversized.jar", padded_library(MAX_NESTED_ARCHIVE_BYTES as usize + 1, None, 0))]);
        assert!(!facts.complete);
        assert!(facts.issues.iter().any(|s| s.contains("33554433") && s.contains("33554432")), "{:?}", facts.issues);
    }
    #[test]
    fn unique_64_mib_budget_still_rejects_distinct_libraries() {
        let facts = neoforge_facts((0..3).map(|i| (["a.jar", "b.jar", "c.jar"][i], padded_library(24 * 1024 * 1024, None, i as u8))).collect());
        assert!(!facts.complete);
        assert!(facts.issues.iter().any(|s| s.contains("唯一嵌套 Jar")), "{:?}", facts.issues);
    }
    #[test]
    fn repeated_libraries_still_exhaust_128_mib_read_budget() {
        let child = padded_library(16_430_936, None, 0);
        let names: Vec<_> = (0..9).map(|i| format!("{i}.jar")).collect();
        let facts = neoforge_facts(names.iter().map(|name| (name.as_str(), child.clone())).collect());
        assert!(!facts.complete);
        assert!(facts.issues.iter().any(|s| s.contains("超过读取上限")), "{:?}", facts.issues);
        assert!(!facts.issues.iter().any(|s| s.contains("唯一嵌套 Jar")));
    }
    #[test]
    fn failed_reads_charge_delivered_bytes_and_reject_dishonest_sizes() {
        struct FailsAfterPrefix(bool);
        impl Read for FailsAfterPrefix {
            fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
                if self.0 { return Err(std::io::Error::other("CRC/read failure")) }
                self.0 = true;
                bytes[..3].copy_from_slice(b"abc");
                Ok(3)
            }
        }
        let mut remaining = 100;
        assert!(read_nested_bytes(FailsAfterPrefix(false), 10, &mut remaining).is_err());
        assert_eq!(remaining, 89);
        assert!(read_nested_bytes(Cursor::new(b"abc"), 2, &mut remaining).is_err());
        assert_eq!(remaining, 86);
        assert!(read_nested_bytes(Cursor::new(b"abc"), 4, &mut remaining).is_err());
        assert_eq!(remaining, 83);
        let bytes = read_nested_bytes(Cursor::new(b"abc"), 3, &mut remaining).unwrap();
        assert_eq!(bytes.capacity(), 4);
        assert_eq!(remaining, 80);
    }
    #[test]
    fn nested_server_dependencies_and_aliases_are_collected_without_client_only_children() {
        let server = jar(&[("fabric.mod.json", br#"{"id":"serverchild","version":"2.0","provides":["alias"],"depends":{"athena":">=3.1.1"}}"#.to_vec())]);
        let client = jar(&[("fabric.mod.json", br#"{"id":"clientchild","version":"1","environment":"client","depends":{"skinlayers3d":"*"}}"#.to_vec())]);
        let root = jar(&[("fabric.mod.json", br#"{"id":"root","version":"1","environment":"*","depends":{"athena":">=3.1.1"},"jars":[{"file":"server.jar"},{"file":"client.jar"}]}"#.to_vec()), ("server.jar", server), ("client.jar", client)]);
        let temp = tempfile::tempdir().unwrap(); let path = temp.path().join("root.jar"); std::fs::write(&path, root).unwrap();
        let metadata = read_mod_metadata_for_loader(&path, Some(crate::modpack::ModLoaderType::Fabric));
        assert!(metadata.server_facts_complete);
        assert!(metadata.server_dependencies.as_ref().unwrap().iter().any(|d| d.mod_id == "athena"));
        assert!(!metadata.server_dependencies.as_ref().unwrap().iter().any(|d| d.mod_id == "skinlayers3d"));
        // The merged policy fact alone cannot tell that the *same* dependency
        // and version range was also declared by a nested descriptor.
        assert_eq!(metadata.depends, metadata.server_dependencies.clone().unwrap());
        let json = serde_json::to_value(&metadata).unwrap();
        assert_eq!(json["nested_dependency_declarers"], serde_json::json!([
            {"mod_id":"athena", "version_range":">=3.1.1", "declarer_mod_id":"serverchild"}
        ]));
        let sync = read_mod_info_for_loader(&path, Some(crate::modpack::ModLoaderType::Fabric));
        assert!(serde_json::to_value(sync).unwrap().get("nested_dependency_declarers").is_none());
        let mut legacy = json;
        legacy.as_object_mut().unwrap().remove("nested_dependency_declarers");
        assert!(serde_json::from_value::<ModMetadata>(legacy).unwrap().nested_dependency_declarers.is_none());
        let provided = metadata.server_provided.unwrap();
        assert!(provided.iter().any(|p| p.id == "alias" && p.provider_mod_id == "serverchild" && p.depth == 2 && p.provider_version.as_deref() == Some("2.0")));
        assert!(!provided.iter().any(|p| p.id == "clientchild"));
    }
    #[test]
    fn repeated_physical_libraries_are_deduplicated_by_content_not_counted_as_new_budget() {
        let mut child = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        child.start_file("fabric.mod.json", options).unwrap(); child.write_all(br#"{"id":"shared","version":"1","depends":{"needed":"*"}}"#).unwrap();
        child.start_file("padding.bin", options).unwrap(); child.write_all(&vec![0; 1024 * 1024]).unwrap();
        let child = child.finish().unwrap().into_inner();
        let declarations: Vec<_> = (0..24).map(|i| serde_json::json!({"file":format!("lib-{i}.jar")})).collect();
        let root = serde_json::to_vec(&serde_json::json!({"id":"root","environment":"*","jars":declarations})).unwrap();
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new())); archive.start_file("fabric.mod.json", options).unwrap(); archive.write_all(&root).unwrap();
        for i in 0..24 { archive.start_file(format!("lib-{i}.jar"), options).unwrap(); archive.write_all(&child).unwrap(); }
        let temp = tempfile::tempdir().unwrap(); let path = temp.path().join("root.jar"); std::fs::write(&path, archive.finish().unwrap().into_inner()).unwrap();
        let metadata = read_mod_metadata_for_loader(&path, Some(crate::modpack::ModLoaderType::Fabric));
        assert!(metadata.server_facts_complete, "{:?}", metadata.server_fact_issues);
        assert_eq!(metadata.server_provided.as_ref().unwrap().iter().filter(|p| p.id == "shared").count(), 1);
        assert_eq!(metadata.server_dependencies.as_ref().unwrap().iter().filter(|d| d.mod_id == "needed").count(), 1);
    }
    #[test]
    fn forge_client_side_and_client_owner_dependencies_do_not_protect_server_libraries() {
        let text = br#"
[[mods]]
modId="serverroot"
[[mods]]
modId="clientpart"
side="CLIENT"
[[dependencies.serverroot]]
modId="serverlib"
type="required"
side="BOTH"
[[dependencies.serverroot]]
modId="skinlayers3d"
type="required"
side="CLIENT"
[[dependencies.clientpart]]
modId="otherclient"
type="required"
side="BOTH"
"#;
        let temp = tempfile::tempdir().unwrap(); let path = temp.path().join("root.jar");
        std::fs::write(&path, jar(&[("META-INF/neoforge.mods.toml", text.to_vec())])).unwrap();
        let metadata = read_mod_metadata_for_loader(&path, Some(crate::modpack::ModLoaderType::NeoForge));
        assert!(metadata.server_facts_complete);
        assert_eq!(metadata.server_dependencies.unwrap().iter().map(|d| d.mod_id.as_str()).collect::<Vec<_>>(), vec!["serverlib"]);
        assert!(!metadata.server_provided.unwrap().iter().any(|p| p.id == "clientpart"));
    }
    #[test]
    fn forge_nested_dependency_owners_are_selected_from_each_filtered_table() {
        let descriptor = br#"
[[mods]]
modId="first"
[[mods]]
modId="other"
[[mods]]
modId="client"
side="CLIENT"
[[dependencies.first]]
modId="dep"
mandatory=true
[[dependencies.other]]
modId="dep"
type="required"
versionRange="[2,)"
[[dependencies.other]]
modId="dep"
type="required"
side="CLIENT"
[[dependencies.client]]
modId="dep"
type="required"
[[dependencies.other]]
modId="optional"
type="optional"
"#;
        let child = jar(&[("META-INF/neoforge.mods.toml", descriptor.to_vec())]);
        let facts = neoforge_facts(vec![("unrelated-filename.jar", child)]);
        assert!(facts.complete);
        let edges = serde_json::to_value(facts.nested_declarers).unwrap();
        assert_eq!(edges, serde_json::json!([
            {"mod_id":"dep", "version_range":null, "declarer_mod_id":"first"},
            {"mod_id":"dep", "version_range":"[2,)", "declarer_mod_id":"other"}
        ]));
    }
    #[test]
    fn optional_provenance_budget_does_not_weaken_or_invalidate_policy_facts() {
        let mut descriptor = "[[mods]]\nmodId=\"child\"\n".to_string();
        for i in 0..257 {
            descriptor.push_str(&format!("[[dependencies.child]]\nmodId=\"dep_{i}\"\ntype=\"required\"\n"));
        }
        let child = jar(&[("META-INF/neoforge.mods.toml", descriptor.into_bytes())]);
        let facts = neoforge_facts(vec![("child.jar", child)]);
        assert!(facts.complete && facts.issues.is_empty());
        assert_eq!(facts.dependencies.len(), 257);
        assert_eq!(facts.nested_declarers, None);
    }
    #[test]
    fn missing_nested_jars_and_invalid_environment_are_not_complete_server_facts() {
        let temp = tempfile::tempdir().unwrap(); let path = temp.path().join("root.jar");
        std::fs::write(&path, jar(&[("fabric.mod.json", br#"{"id":"root","environment":"*","jars":[{"file":"missing.jar"}]}"#.to_vec())])).unwrap();
        let metadata = read_mod_metadata_for_loader(&path, Some(crate::modpack::ModLoaderType::Fabric));
        assert!(!metadata.server_facts_complete);
        assert_eq!(metadata.nested_dependency_declarers, None);
        std::fs::write(&path, jar(&[("fabric.mod.json", br#"{"id":"root","environment":"both"}"#.to_vec())])).unwrap();
        let metadata = read_mod_metadata_for_loader(&path, Some(crate::modpack::ModLoaderType::Fabric));
        assert!(metadata.parse_error.is_some()); assert!(!metadata.server_facts_complete);
    }
    #[test]
    fn language_declarations_survive_info_full_nested_and_serde_without_turning_legacy_unknown_into_empty() {
        let language = |id: &str, range: &str| format!("modLoader=\"javafml\"\nloaderVersion=\"{range}\"\n[[mods]]\nmodId=\"{id}\"\nversion=\"1\"\n").into_bytes();
        let child = jar(&[("META-INF/neoforge.mods.toml", language("child", "[3,)"))]);
        let root = jar(&[("META-INF/neoforge.mods.toml", language("root", "[2,)")),
            ("META-INF/jarjar/metadata.json", br#"{"jars":[{"path":"child.jar"}]}"#.to_vec()), ("child.jar", child)]);
        let temp = tempfile::tempdir().unwrap(); let path = temp.path().join("root.jar");
        std::fs::write(&path, root).unwrap();
        let loader = Some(crate::modpack::ModLoaderType::NeoForge);
        let info = read_mod_info_for_loader(&path, loader);
        assert_eq!(info.language_requirements, Some(vec![("javafml".into(), "[2,)".into())]));
        assert!(info.server_language_requirements.is_none());
        let full = read_mod_metadata_for_loader(&path, loader);
        assert!(full.server_facts_complete);
        assert_eq!(full.server_language_requirements, Some(vec![("javafml".into(), "[2,)".into()), ("javafml".into(), "[3,)".into())]));
        let mut json = serde_json::to_value(&full).unwrap();
        assert_eq!(serde_json::from_value::<ModMetadata>(json.clone()).unwrap(), full);
        json.as_object_mut().unwrap().remove("language_requirements");
        json.as_object_mut().unwrap().remove("server_language_requirements");
        let legacy: ModMetadata = serde_json::from_value(json).unwrap();
        assert!(legacy.language_requirements.is_none() && legacy.server_language_requirements.is_none());
        std::fs::write(&path, jar(&[("META-INF/neoforge.mods.toml", b"modLoader=\"javafml\"\n[[mods]]\nmodId=\"broken\"\n".to_vec())])).unwrap();
        let malformed = read_mod_metadata_for_loader(&path, loader);
        assert!(malformed.parse_error.is_some() && !malformed.server_facts_complete);
    }
}
