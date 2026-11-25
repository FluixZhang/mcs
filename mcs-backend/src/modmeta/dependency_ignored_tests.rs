//! Dependency declarations must not change any parser output, even when malformed.
use super::*;
use crate::modpack::ModLoaderType;
use std::io::{Cursor, Write};

fn jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        archive.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        archive.write_all(bytes).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

fn snapshots(path: &Path, loader: Option<ModLoaderType>) -> Vec<ModMetadata> {
    vec![
        read_mod_info_for_loader(path, loader),
        read_mod_metadata_for_loader(path, loader),
        read_diagnostic_metadata(path, loader),
    ]
}

#[test]
fn fabric_root_and_nested_dependency_declarations_cannot_change_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("root.jar");
    let root = serde_json::json!({
        "id": "root", "name": "Root", "version": "1.2.3", "environment": "*",
        "description": {"en_us": "Description"}, "authors": ["Author", {"name": "Other"}],
        "provides": ["root_alias"], "jars": [{"file": "child.jar"}]
    });
    let child = serde_json::json!({
        "id": "child", "version": "2.0", "environment": "server", "provides": ["child_alias"]
    });
    let write = |root: &serde_json::Value, child: &serde_json::Value| {
        let child = jar(&[("fabric.mod.json", &serde_json::to_vec(child).unwrap())]);
        std::fs::write(&path, jar(&[
            ("fabric.mod.json", &serde_json::to_vec(root).unwrap()), ("child.jar", &child)
        ])).unwrap();
    };
    write(&root, &child);
    let expected = snapshots(&path, Some(ModLoaderType::Fabric));
    assert!(expected[1].server_facts_complete);
    assert!(expected[1].server_provided.as_ref().unwrap().iter().any(|id| id.id == "child_alias" && id.depth == 2));
    assert_eq!(expected[1], expected[2]);
    assert!(serde_json::to_value(&expected[2]).unwrap().get("client_provider_inventory").is_none());
    assert_eq!(expected[0].description.as_deref(), Some("Description"));
    assert_eq!(expected[0].authors, ["Author", "Other"]);
    for declarations in [
        serde_json::json!({"required": ">=4", "minecraft": ">=1.21", "fabricloader": [">=0.16", "<0.15"]}),
        serde_json::json!({"malformed": {"unexpected": true}, "bad_range": 17}),
        serde_json::json!(["not", "a", "map"]),
        serde_json::Value::Null,
    ] {
        let mut root = root.clone();
        let mut child = child.clone();
        for key in ["depends", "recommends", "suggests", "breaks", "conflicts"] {
            root[key] = declarations.clone();
            child[key] = declarations.clone();
        }
        write(&root, &child);
        assert_eq!(snapshots(&path, Some(ModLoaderType::Fabric)), expected);
    }
}

#[test]
fn forge_and_neoforge_ignore_dependency_and_language_declarations_but_keep_nested_ids() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("root.jar");
    for (loader, descriptor) in [
        (ModLoaderType::Forge, "META-INF/mods.toml"),
        (ModLoaderType::NeoForge, "META-INF/neoforge.mods.toml"),
    ] {
        let write = |declarations: &str, markers: &[(&str, &[u8])]| {
            let root = format!("{declarations}\n[[mods]]\nmodId='root'\nversion='1.2.3'\ndisplayName='Root'\nauthors='Author, Other'\ndescription='Description'\nside='SERVER'\n");
            let child = format!("{declarations}\n[[mods]]\nmodId='child'\nversion='2.0'\n");
            let mut entries = vec![(descriptor, child.as_bytes())];
            entries.extend_from_slice(markers);
            let child = jar(&entries);
            std::fs::write(&path, jar(&[
                (descriptor, root.as_bytes()),
                ("META-INF/jarjar/metadata.json", br#"{"jars":[{"path":"child.jar"}]}"#),
                ("child.jar", &child),
            ])).unwrap();
        };
        write("", &[]);
        let expected = snapshots(&path, Some(loader));
        let full = &expected[1];
        assert_eq!(full.name.as_deref(), Some("Root"));
        assert_eq!(full.description.as_deref(), Some("Description"));
        assert_eq!(full.authors, ["Author", "Other"]);
        assert_eq!(full.environment, Some(ModEnvironment::Server));
        assert!(full.server_facts_complete);
        let mut legacy = serde_json::to_value(full).unwrap();
        for key in ["language_requirements", "server_language_requirements", "server_has_language_providers"] {
            assert!(legacy.get(key).is_none());
            legacy[key] = serde_json::json!(true);
        }
        assert_eq!(&serde_json::from_value::<ModMetadata>(legacy).unwrap(), full);
        assert!(full.server_provided.as_ref().unwrap().iter().any(|id| id.id == "child" && id.depth == 2));
        write("", &[
            ("META-INF/MANIFEST.MF", b"FMLModType: LANGPROVIDER\n\n"),
            ("META-INF/services/net.minecraftforge.forgespi.language.IModLanguageProvider", b"example.Custom"),
            ("module-info.class", b"not a module descriptor"),
        ]);
        assert_eq!(snapshots(&path, Some(loader)), expected);
        for declarations in [
            "modLoader='custom'\nloaderVersion='[5,)'\n",
            "modLoader=17\n",
            "loaderVersion=false\n",
            "[[dependencies.root]]\nmodId='needed'\nmandatory=true\ntype='required'\nversionRange='[4,)'\nside='BOTH'\n[[dependencies.child]]\nmodId='conflict'\ntype='incompatible'\nside='CLIENT'\n",
            "[[dependencies.root]]\nmodId=17\nmandatory='invalid'\ntype=['unexpected']\nversionRange=false\nside=42\n",
            "dependencies='not a table'\n",
        ] {
            write(declarations, &[]);
            assert_eq!(snapshots(&path, Some(loader)), expected, "{loader:?}: {declarations}");
        }
    }
}

#[test]
fn diagnostics_do_not_walk_client_archives_or_fabricate_client_inventory() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("client.jar");
    let loader = Some(ModLoaderType::Fabric);
    std::fs::write(&path, jar(&[("fabric.mod.json", br#"{"id":"client","environment":"client","jars":[{"file":"missing-client.jar"}]}"#)])).unwrap();
    let metadata = read_diagnostic_metadata(&path, loader);
    assert_eq!(metadata, read_mod_metadata_for_loader(&path, loader));
    assert!(metadata.server_facts_complete);
    assert!(metadata.server_fact_issues.is_empty());
    assert!(serde_json::to_value(metadata).unwrap().get("client_provider_inventory").is_none());

    std::fs::write(&path, b"not a zip").unwrap();
    let metadata = read_diagnostic_metadata(&path, loader);
    assert_eq!(metadata, read_mod_metadata_for_loader(&path, loader));
    assert!(metadata.parse_error.is_some());
    assert!(serde_json::to_value(metadata).unwrap().get("client_provider_inventory").is_none());
}

#[test]
fn dependency_tombstones_are_not_serialized_even_if_an_old_caller_populates_them() {
    let mut metadata = ModMetadata {
        mod_id: Some("kept".into()), name: Some("Kept".into()), version: Some("1.0".into()),
        authors: vec!["Author".into()], description: Some("Description".into()),
        environment: Some(ModEnvironment::Both), provides: vec!["alias".into()],
        nested_jars: vec!["child.jar".into()], mc_range: Some("1.7.10".into()),
        ..Default::default()
    };
    let expected = metadata.clone();
    let edge = ModDependencyRef { mod_id: "ignored".into(), version_range: Some("*".into()) };
    metadata.depends = vec![edge.clone()];
    metadata.recommends = vec![edge.clone()];
    metadata.breaks = vec![edge.clone()];
    metadata.server_dependencies = Some(vec![edge]);
    metadata.display_dependencies = Some(vec![DisplayDependency {
        mod_id: "ignored".into(), version_range: None, kind: "required".into(), side: Some(ModEnvironment::Both)
    }]);
    metadata.nested_dependency_declarers = Some(vec![NestedDependencyDeclarer {
        mod_id: "ignored".into(), version_range: None, declarer_mod_id: "child".into()
    }]);
    let json = serde_json::to_value(metadata).unwrap();
    for key in ["depends", "recommends", "breaks", "server_dependencies", "display_dependencies", "nested_dependency_declarers"] {
        assert!(json.get(key).is_none(), "{key} must not enter the cache or reports");
    }
    assert_eq!(serde_json::from_value::<ModMetadata>(json).unwrap(), expected);
}
