//! Bounded, content-deduplicated server-visible jar-in-jar facts.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};

pub(super) struct Facts {
    pub dependencies: Vec<ModDependencyRef>,
    pub provided: Vec<ProvidedId>,
    pub complete: bool,
    pub issues: Vec<String>,
}
struct Budget { unique_bytes: u64, read_bytes: u64, jars: usize, members: usize }
struct Pending { bytes: Vec<u8>, depth: usize, scope: String }

pub(super) fn collect<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, metadata: &ModMetadata, loader: Option<crate::modpack::ModLoaderType>) -> Facts {
    let mut out = Facts { dependencies: Vec::new(), provided: Vec::new(), complete: true, issues: Vec::new() };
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
    out.dependencies.sort_by(|a, b| (&a.mod_id, &a.version_range).cmp(&(&b.mod_id, &b.version_range)));
    out.dependencies.dedup(); dedup_provided(&mut out.provided);
    out
}
fn issue(out: &mut Facts, scope: &str, message: impl AsRef<str>) {
    out.complete = false;
    if out.issues.len() < 8 { out.issues.push(format!("{scope}: {}", message.as_ref()).chars().take(768).collect()); }
}
fn declarations<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, metadata: &ModMetadata, loader: Option<crate::modpack::ModLoaderType>, depth: usize, scope: &str, out: &mut Facts) -> bool {
    if !descriptor_matches_loader(metadata, loader) {
        use crate::modpack::ModLoaderType::*;
        let expected: &[&str] = match loader { Some(Fabric) => &["fabric.mod.json"], Some(Forge) => &["META-INF/mods.toml", "mcmod.info"], Some(NeoForge) => &["META-INF/neoforge.mods.toml", "META-INF/mods.toml"], _ => &[] };
        if expected.iter().any(|name| archive.by_name(name).is_ok()) { issue(out, scope, metadata.parse_error.as_deref().unwrap_or("当前 Loader 元数据无效")); }
        return false;
    }
    if metadata.environment == Some(ModEnvironment::Client) { return false }
    if out.dependencies.len() + metadata.depends.len() > 2048 { issue(out, scope, "依赖条目超过2048"); return false }
    out.dependencies.extend(metadata.depends.iter().cloned());
    let descriptor = metadata.descriptor.as_deref().unwrap_or_default();
    if descriptor == "fabric.mod.json" {
        if let Some(value) = read_bounded_entry(archive, descriptor).and_then(|bytes| parse_fabric_mod_json(&bytes)) {
            collect_fabric_provided(&value, if depth == 0 { 0 } else { 2 }, None, &mut out.provided);
        } else { issue(out, scope, "Fabric 描述文件无法完整读取"); }
    } else if descriptor.ends_with(".toml") {
        if let Some(mut value) = read_bounded_entry(archive, descriptor).and_then(|bytes| std::str::from_utf8(&bytes).ok().and_then(|text| toml::from_str::<toml::Value>(text).ok())) {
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
        let limit = budget.read_bytes.min(8 * 1024 * 1024);
        let bytes = (|| -> Result<Vec<u8>, String> {
            let file = archive.by_name(path).map_err(|e| format!("找不到嵌套 Jar {path}: {e}"))?;
            if file.size() > limit { return Err(format!("{path} 大小 {} 超过读取上限 {limit}", file.size())) }
            let mut bytes = Vec::new(); file.take(limit + 1).read_to_end(&mut bytes).map_err(|e| format!("{path} 读取失败: {e}"))?;
            if bytes.len() as u64 > limit { return Err(format!("{path} 实际字节超过读取上限")) }
            Ok(bytes)
        })();
        let bytes = match bytes { Ok(bytes) => bytes, Err(error) => { issue(out, scope, error); continue } };
        budget.read_bytes -= bytes.len() as u64;
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        if seen.contains(&hash) { continue }
        if depth >= 8 { issue(out, scope, format!("{path} 超过嵌套深度上限")); continue }
        if budget.jars == 0 || bytes.len() as u64 > budget.unique_bytes { issue(out, scope, format!("{path} 超过唯一嵌套 Jar 的数量/字节预算")); continue }
        budget.jars -= 1; budget.unique_bytes -= bytes.len() as u64; seen.insert(hash);
        queue.push_back(Pending { bytes, depth: depth + 1, scope: format!("{scope}/{path}") });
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
    #[test]
    fn nested_server_dependencies_and_aliases_are_collected_without_client_only_children() {
        let server = jar(&[("fabric.mod.json", br#"{"id":"serverchild","version":"2.0","provides":["alias"],"depends":{"athena":">=3.1.1"}}"#.to_vec())]);
        let client = jar(&[("fabric.mod.json", br#"{"id":"clientchild","version":"1","environment":"client","depends":{"skinlayers3d":"*"}}"#.to_vec())]);
        let root = jar(&[("fabric.mod.json", br#"{"id":"root","version":"1","environment":"*","jars":[{"file":"server.jar"},{"file":"client.jar"}]}"#.to_vec()), ("server.jar", server), ("client.jar", client)]);
        let temp = tempfile::tempdir().unwrap(); let path = temp.path().join("root.jar"); std::fs::write(&path, root).unwrap();
        let metadata = read_mod_metadata_for_loader(&path, Some(crate::modpack::ModLoaderType::Fabric));
        assert!(metadata.server_facts_complete);
        assert!(metadata.server_dependencies.as_ref().unwrap().iter().any(|d| d.mod_id == "athena"));
        assert!(!metadata.server_dependencies.as_ref().unwrap().iter().any(|d| d.mod_id == "skinlayers3d"));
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
    fn missing_nested_jars_and_invalid_environment_are_not_complete_server_facts() {
        let temp = tempfile::tempdir().unwrap(); let path = temp.path().join("root.jar");
        std::fs::write(&path, jar(&[("fabric.mod.json", br#"{"id":"root","environment":"*","jars":[{"file":"missing.jar"}]}"#.to_vec())])).unwrap();
        let metadata = read_mod_metadata_for_loader(&path, Some(crate::modpack::ModLoaderType::Fabric));
        assert!(!metadata.server_facts_complete);
        std::fs::write(&path, jar(&[("fabric.mod.json", br#"{"id":"root","environment":"both"}"#.to_vec())])).unwrap();
        let metadata = read_mod_metadata_for_loader(&path, Some(crate::modpack::ModLoaderType::Fabric));
        assert!(metadata.parse_error.is_some()); assert!(!metadata.server_facts_complete);
    }
}
