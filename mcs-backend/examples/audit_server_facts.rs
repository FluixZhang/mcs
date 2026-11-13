//! Read-only dependency-reader audit. Usage: MODS_DIRECTORY_OR_JAR [fabric|forge|neoforge].
use mcs_backend::{modmeta, modpack::ModLoaderType};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::path::PathBuf::from(std::env::args().nth(1).ok_or("missing mods directory or jar")?);
    let loader = match std::env::args().nth(2).as_deref().unwrap_or("fabric") {
        "fabric" => ModLoaderType::Fabric, "forge" => ModLoaderType::Forge,
        "neoforge" => ModLoaderType::NeoForge, _ => return Err("unsupported loader".into()),
    };
    let single = std::fs::symlink_metadata(&root)?.file_type().is_file();
    let mut files = if single { vec![root] } else {
        std::fs::read_dir(root)?.filter_map(|entry| match entry {
            Ok(entry) if entry.file_type().is_ok_and(|t|t.is_file()) => Some(Ok(entry.path())),
            Ok(_) => None, Err(e) => Some(Err(e)),
        }).collect::<Result<Vec<_>,_>>()?
    };
    files.sort(); let mut total = 0; let mut incomplete = 0;
    for path in files {
        if path.extension().is_none_or(|e| e != "jar") { continue }
        total += 1;
        let metadata = modmeta::read_mod_metadata_for_loader(&path, Some(loader));
        if !metadata.server_facts_complete { incomplete += 1; }
        if metadata.server_facts_complete && !single { continue }
        println!("{}", serde_json::json!({"file":path.file_name().unwrap().to_string_lossy(),"complete":metadata.server_facts_complete,
            "declared_loader_library":modmeta::is_declared_library(&metadata),
            "id":metadata.mod_id,"parse_error":metadata.parse_error,"issues":metadata.server_fact_issues,
            "nested_count":metadata.nested_jars.len(),"dependency_count":metadata.server_dependencies.as_ref().map(Vec::len)}));
    }
    eprintln!("read-only audit: {total} jars, {incomplete} incomplete");
    Ok(())
}
