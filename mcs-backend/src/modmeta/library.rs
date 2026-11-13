//! Explicit Forge/NeoForge library roles, not inferred from filenames or APIs.
use super::*;
const MANIFEST: &str = "META-INF/MANIFEST.MF";
const JARJAR: &str = "META-INF/jarjar/metadata.json";

pub(super) fn read<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, path: &Path, loader: Option<crate::modpack::ModLoaderType>) -> Option<ModMetadata> {
    use crate::modpack::ModLoaderType::{Forge,NeoForge};
    if !matches!(loader,Some(Forge|NeoForge)) { return None; }
    // An unreadable/oversized real descriptor must not be disguised as a library.
    if ["fabric.mod.json","META-INF/mods.toml","META-INF/neoforge.mods.toml","mcmod.info"].iter().any(|p|archive.by_name(p).is_ok()) { return None; }
    // Signed JARs can have large per-entry digest sections. Validate the whole
    // bounded ZIP member (including CRC), but only interpret its small main section.
    let bytes=read_bounded_entry(archive,MANIFEST)?;
    let text=std::str::from_utf8(&bytes).ok()?;
    let mut lines:Vec<String>=Vec::new();
    let mut main_bytes=0usize;
    for line in text.lines() {
        if line.is_empty() { break; } // Only the manifest main section.
        main_bytes=main_bytes.checked_add(line.len()+2)?;
        if main_bytes>64*1024 { return None; }
        if let Some(rest)=line.strip_prefix(' ') { lines.last_mut()?.push_str(rest); }
        else { lines.push(line.into()); }
    }
    let mut roles=lines.iter().filter_map(|line|line.split_once(':'))
        .filter(|(key,_)|key.eq_ignore_ascii_case("FMLModType"));
    let role=roles.next()?.1.trim();
    if roles.next().is_some() || !matches!(role,"LIBRARY"|"GAMELIBRARY"|"LANGPROVIDER") { return None; }
    let mut metadata=ModMetadata {descriptor:Some(MANIFEST.into()),name:jar_stem(path),..Default::default()};
    metadata.version=lines.iter().filter_map(|line|line.split_once(':'))
        .find(|(key,_)|key.eq_ignore_ascii_case("Implementation-Version"))
        .map(|(_,value)|value.trim().to_owned());
    if archive.by_name(JARJAR).is_ok() {
        let nested=(|| -> Option<Vec<String>> {
            let bytes=read_bounded_entry(archive,JARJAR)?;
            let value:serde_json::Value=serde_json::from_slice(&bytes).ok()?;
            let jars=value.get("jars")?.as_array()?;
            if jars.len()>512 { return None; }
            jars.iter().map(|jar| {
                let path=jar.get("path")?.as_str()?;
                if path.is_empty() || path.len()>4096 || path.starts_with('/') || path.contains('\\')
                    || path.chars().any(char::is_control) || path.split('/').any(|p|p.is_empty()||p=="."||p=="..") { return None; }
                Some(path.to_owned())
            }).collect()
        })();
        match nested {
            Some(paths)=>metadata.nested_jars=paths,
            None=>metadata.parse_error=Some("库声明的嵌套归档清单无效或超过预算".into()),
        }
    }
    Some(metadata)
}

#[cfg(test)]
mod tests;
