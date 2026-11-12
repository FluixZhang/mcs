//! Read-only side-policy audit: VERSION_JSON_DIR JAR [JAR ...]. Never starts Java.
use mcs_backend::{mod_enrichment::{Provider, ProviderMatch}, mod_platform::{InventoryFile, assess_inventory, modrinth_file_facts}, modmeta, modpack::ModLoaderType};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let versions = std::path::PathBuf::from(args.next().ok_or("missing saved version directory")?);
    let mut rows = Vec::new();
    for path in args.map(std::path::PathBuf::from) {
        let hashes = mcs_backend::mod_scanner::hash_file(&path)?;
        let size = std::fs::metadata(&path)?.len();
        let version: serde_json::Value = serde_json::from_slice(&std::fs::read(versions.join(format!("{}.json", hashes.sha1)))?)?;
        let matched = ProviderMatch { provider: Provider::Modrinth, project_id: version["project_id"].as_str().ok_or("missing project")?.into(), version_id: Some(version["id"].as_str().ok_or("missing version")?.into()), exact_file: modrinth_file_facts(&version, "sha1", &hashes.sha1), ..Default::default() };
        assert!(mcs_backend::mod_platform::verified_file_facts(&matched, &hashes.sha1, &hashes.sha512, size).is_some(), "saved API response must identify these physical bytes");
        let metadata = modmeta::read_mod_metadata_for_loader(&path, Some(ModLoaderType::Fabric));
        let provided = modmeta::read_mod_provided_ids_for_loader(&path, Some(ModLoaderType::Fabric));
        rows.push((path.file_name().ok_or("missing filename")?.to_string_lossy().into_owned(), hashes, size, metadata, provided, matched));
    }
    let inventory: Vec<_> = rows.iter().map(|(file, hashes, size, metadata, provided, matched)| InventoryFile { file, sha1: &hashes.sha1, sha512: &hashes.sha512, size: *size, metadata, provided, matches: vec![matched], enabled: true }).collect();
    let decisions = assess_inventory(&inventory, "1.20.1", Some(ModLoaderType::Fabric), None);
    for (row, decision) in rows.iter().zip(&decisions) {
        match row.3.mod_id.as_deref() {
            Some("athena") => { assert!(!decision.auto_disable); assert!(!decision.required_by.is_empty()); assert_eq!(decision.environment, Some(modmeta::ModEnvironment::Client)); },
            Some("skinlayers3d") => { assert!(decision.auto_disable); assert!(decision.required_by.is_empty()); },
            Some("chipped") => assert!(!decision.auto_disable), _ => (),
        }
        println!("{}", serde_json::json!({"file":row.0,"sha1":row.1.sha1,"platform_side":row.5.exact_file.as_ref().and_then(|f| f.environment.as_deref()),"classification":decision.environment,"auto_disable":decision.auto_disable,"retained_by":decision.required_by,"filter_deferred":decision.filter_deferred,"server_facts_complete":row.3.server_facts_complete}));
    }
    Ok(())
}
