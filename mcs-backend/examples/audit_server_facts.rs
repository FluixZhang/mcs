//! Read-only diagnostics for dependency-reader failures. Usage: MODS_DIRECTORY.
use mcs_backend::{modmeta, modpack::ModLoaderType};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::path::PathBuf::from(std::env::args().nth(1).ok_or("missing mods directory")?);
    let mut files: Vec<_> = std::fs::read_dir(root)?.collect::<Result<_, _>>()?;
    files.sort_by_key(|entry| entry.file_name());
    let mut total = 0; let mut incomplete = 0;
    for entry in files {
        if !entry.file_type()?.is_file() || entry.path().extension().is_none_or(|e| e != "jar") { continue }
        total += 1;
        let metadata = modmeta::read_mod_metadata_for_loader(&entry.path(), Some(ModLoaderType::Fabric));
        if metadata.server_facts_complete { continue }
        incomplete += 1;
        let mut archive = zip::ZipArchive::new(std::fs::File::open(entry.path())?)?;
        let nested: Vec<_> = metadata.nested_jars.iter().map(|path| serde_json::json!({"path":path,"size":archive.by_name(path).ok().map(|file| file.size())})).collect();
        println!("{}", serde_json::json!({"file":entry.file_name().to_string_lossy(),"id":metadata.mod_id,"environment":metadata.environment,"parse_error":metadata.parse_error,"issues":metadata.server_fact_issues,"nested":nested}));
    }
    eprintln!("read-only audit: {total} jars, {incomplete} incomplete");
    Ok(())
}
