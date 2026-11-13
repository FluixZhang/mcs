use super::*;
use std::io::{Cursor,Write};
fn jar(entries: &[(&str,Vec<u8>)]) -> Vec<u8> {
    let mut out=zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name,body) in entries { out.start_file(*name,zip::write::SimpleFileOptions::default()).unwrap(); out.write_all(body).unwrap(); }
    out.finish().unwrap().into_inner()
}
fn parse(entries: &[(&str,Vec<u8>)]) -> ModMetadata {
    let temp=tempfile::tempdir().unwrap(); let path=temp.path().join("kotlinforforge.jar");
    std::fs::write(&path,jar(entries)).unwrap();
    read_mod_metadata_for_loader(&path,Some(crate::modpack::ModLoaderType::NeoForge))
}
#[test]
fn explicit_library_roles_are_not_missing_mod_descriptors() {
    for role in ["LIBRARY","GAMELIBRARY","LANGPROVIDER","LIBRA\r\n RY"] {
        let m=parse(&[(MANIFEST,format!("Manifest-Version: 1.0\r\nFMLModType: {role}\r\n\r\n").into_bytes())]);
        assert!(is_declared_library(&m)); assert!(m.parse_error.is_none()); assert!(m.mod_id.is_none());
        assert!(m.server_facts_complete); assert!(m.server_dependencies.unwrap().is_empty());
    }
}
#[test]
fn library_jarjar_is_traversed_and_provider_facts_retained() {
    let child=jar(&[("META-INF/neoforge.mods.toml",b"[[mods]]\nmodId='nested'\nversion='1'\n[[dependencies.nested]]\nmodId='needed'\ntype='required'\n".to_vec())]);
    let m=parse(&[(MANIFEST,b"FMLModType: LIBRARY\n\n".to_vec()),
        (JARJAR,br#"{"jars":[{"path":"META-INF/jars/child.jar"}]}"#.to_vec()),("META-INF/jars/child.jar",child)]);
    assert!(m.server_facts_complete,"{:?}",m.server_fact_issues);
    assert!(m.server_provided.unwrap().iter().any(|p|p.id=="nested"&&p.depth==2));
    assert!(m.server_dependencies.unwrap().iter().any(|p|p.mod_id=="needed"));
}
#[test]
fn names_nonmain_attributes_and_invalid_descriptors_never_prove_a_library() {
    for text in ["Manifest-Version: 1.0\n\nName: child\nFMLModType: LIBRARY\n",
        "FMLModType: MOD\n","FMLModType: LIBRARY\nFMLModType: GAMELIBRARY\n", "Manifest-Version: 1.0\n"] {
        let m=parse(&[(MANIFEST,text.as_bytes().to_vec())]);
        assert!(!is_declared_library(&m)); assert!(m.parse_error.is_some());
    }
    let m=parse(&[(MANIFEST,b"FMLModType: LIBRARY\n".to_vec()),("META-INF/neoforge.mods.toml",b"[[invalid".to_vec())]);
    assert!(m.parse_error.is_some()); assert!(!is_declared_library(&m));
}
#[test]
fn broken_or_unsafe_library_jarjar_stays_incomplete() {
    for body in [br#"{"jars":[{"path":"../escape.jar"}]}"#.as_slice(),br#"{"jars":[{}]}"#.as_slice(),b"{"] {
        let m=parse(&[(MANIFEST,b"FMLModType: LIBRARY\n".to_vec()),(JARJAR,body.to_vec())]);
        assert!(is_declared_library(&m)); assert!(m.parse_error.is_some()); assert!(!m.server_facts_complete);
    }
    let m=parse(&[(MANIFEST,b"FMLModType: LIBRARY\n".to_vec()),(JARJAR,br#"{"jars":[{"path":"missing.jar"}]}"#.to_vec())]);
    assert!(!m.server_facts_complete); assert!(!m.server_fact_issues.is_empty());
}
#[test]
fn library_role_is_not_applied_to_fabric() {
    let bytes=jar(&[(MANIFEST,b"FMLModType: LIBRARY\n".to_vec())]);
    let mut archive=zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    assert!(read(&mut archive,Path::new("library.jar"),Some(crate::modpack::ModLoaderType::Fabric)).is_none());
}
#[test]
fn signed_manifest_sections_do_not_consume_the_main_section_budget() {
    let mut text=String::from("Manifest-Version: 1.0\r\nFMLModType: LIBRARY\r\n\r\n");
    for i in 0..10000 { text.push_str(&format!("Name: some/Class{i}.class\r\nSHA-256-Digest: abcdefghijklmnopqrstuvwxyz\r\n\r\n")); }
    assert!(text.len()>64*1024);
    let m=parse(&[(MANIFEST,text.into_bytes())]);
    assert!(is_declared_library(&m)); assert!(m.parse_error.is_none());
    let m=parse(&[(MANIFEST,format!("FMLModType: LIBRARY\nHuge: {}\n\n","x".repeat(65536)).into_bytes())]);
    assert!(!is_declared_library(&m)); assert!(m.parse_error.is_some());
}
