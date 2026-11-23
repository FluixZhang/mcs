use super::*;
use crate::modpack::ModLoaderType;
use serde_json::json;
use std::io::Write;

fn jar(descriptor: Value, children: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    writer.start_file("fabric.mod.json", options).unwrap();
    writer
        .write_all(&serde_json::to_vec(&descriptor).unwrap())
        .unwrap();
    for (name, bytes) in children {
        writer.start_file(*name, options).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
fn diagnostic_inventory_is_separate_and_respects_every_ancestor() {
    let child = jar(
        json!({"id":"child","version":"1","environment":"client","provides":["child_alias"],"jars":[{"file":"grand.jar"}]}),
        &[("grand.jar", jar(json!({"id":"grand","version":"2"}), &[]))],
    );
    let server = jar(
        json!({"id":"server","environment":"server","jars":[{"file":"hidden.jar"}]}),
        &[(
            "hidden.jar",
            jar(json!({"id":"hidden","environment":"*"}), &[]),
        )],
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("root.jar");
    let loader = Some(ModLoaderType::Fabric);
    for side in ["client", "*", "server"] {
        std::fs::write(&path, jar(json!({"id":"root","version":"3","environment":side,"provides":["root_alias"],"jars":[{"file":"child.jar"},{"file":"server.jar"}]}),
            &[("child.jar",child.clone()), ("server.jar",server.clone())])).unwrap();
        let policy = read_mod_metadata_for_loader(&path, loader);
        let mut diag = read_diagnostic_metadata(&path, loader);
        let inv = diag.client_provider_inventory.take().unwrap();
        assert!(inv.complete);
        let expected = if side == "server" {
            vec![]
        } else {
            vec![
                ("child", "child", Some("1"), 2),
                ("child_alias", "child", Some("1"), 2),
                ("grand", "grand", Some("2"), 2),
                ("root", "root", Some("3"), 0),
                ("root_alias", "root", Some("3"), 1),
            ]
        };
        assert_eq!(
            inv.provided
                .iter()
                .map(|p| (
                    p.id.as_str(),
                    p.provider_mod_id.as_str(),
                    p.provider_version.as_deref(),
                    p.depth
                ))
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(diag, policy);
        assert!(policy
            .server_provided
            .as_ref()
            .unwrap()
            .iter()
            .all(|p| p.id != "child"));
        let sync = json!(read_mod_info_for_loader(&path, loader));
        assert!(sync.get("client_provider_inventory").is_none());
        assert!(serde_json::from_value::<ModMetadata>(sync)
            .unwrap()
            .client_provider_inventory
            .is_none());
        assert!(read_diagnostic_metadata(&path, Some(ModLoaderType::Forge))
            .client_provider_inventory
            .is_none());
    }
}

#[test]
fn limits_and_unreadable_children_never_prove_absence() {
    let inspect = |bytes| collect(&mut zip::ZipArchive::new(Cursor::new(bytes)).unwrap());
    for desc in [
        json!({"id":"root","jars":[{"file":"missing.jar"}]}),
        json!({"id":"root","jars":[{}]}),
        json!({"id":"root","environment":"future"}),
        json!({"id":"root","provides":[null]}),
        json!({"id":"root","version":"x".repeat(257)}),
    ] {
        assert!(!inspect(jar(desc, &[])).complete);
    }
    let aliases: Vec<_> = (0..MAX_PROVIDERS + 10)
        .map(|i| format!("alias{i}"))
        .collect();
    let inv = inspect(jar(json!({"id":"root","provides":aliases}), &[]));
    assert!(!inv.complete);
    assert_eq!(inv.provided.len(), MAX_PROVIDERS);
    let chain = (0..=MAX_DEPTH).fold(jar(json!({"id":"leaf"}), &[]), |child, i| {
        jar(
            json!({"id":format!("node{i}"),"jars":[{"file":"inner.jar"}]}),
            &[("inner.jar", child)],
        )
    });
    let inv = inspect(chain);
    assert!(!inv.complete);
    assert!(!inv.provided.iter().any(|p| p.id == "leaf"));
}

#[test]
fn unreadable_root_is_not_a_known_empty_inventory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broken.jar");
    std::fs::write(&path, b"not a zip").unwrap();
    let metadata = read_diagnostic_metadata(&path, Some(ModLoaderType::Fabric));
    assert!(metadata.parse_error.is_some());
    assert_eq!(json!(metadata)["client_provider_inventory"], json!({"complete":false,"provided":[]}));
}
