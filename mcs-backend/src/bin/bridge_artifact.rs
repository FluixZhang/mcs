//! Administrator-only local release import/selection. No HTTP or instance mutation.
use mcs_backend::{
    bridge::artifact::{BridgeArtifactConfig, BridgeArtifactManager, BridgeCompatibility},
    config::{ConfigStore, ConfigValue, InMemoryConfigStore},
    modpack::ModLoaderType,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let config = InMemoryConfigStore::new();
    config.register_schema(BridgeArtifactConfig::NAMESPACE, BridgeArtifactConfig::schema()).await?;
    if args.first().map(String::as_str) == Some("--store") {
        if args.len() < 3 { return Err("--store needs an absolute private directory and a command".into()); }
        let root = args.remove(1);
        if !std::path::Path::new(&root).is_absolute() { return Err("store must be absolute".into()); }
        args.remove(0);
        config.set(BridgeArtifactConfig::NAMESPACE, "store_dir", ConfigValue::String(root)).await?;
    }
    let manager = BridgeArtifactManager::new(BridgeArtifactConfig::from_store(&config).await?)?;
    let manifest = match args.first().map(String::as_str) {
        Some("import") if args.len() == 3 => manager.import(&args[1], &args[2])?,
        Some("select") if args.len() == 4 => manager.select(&BridgeCompatibility {
            mc_version: args[1].clone(), loader: ModLoaderType::NeoForge,
            loader_version: args[2].clone(), java_major: args[3].parse()?, protocol: 1,
        })?,
        Some("select-loader" | "select-preferred") if args.len() == 5 => {
            let loader_type = match args[1].to_lowercase().as_str() {
                "neoforge" => ModLoaderType::NeoForge,
                "fabric" => ModLoaderType::Fabric,
                "forge" => ModLoaderType::Forge,
                other => return Err(format!("unsupported loader: {other}").into()),
            };
            let target = BridgeCompatibility {
                mc_version: args[2].clone(), loader: loader_type,
                loader_version: args[3].clone(), java_major: args[4].parse()?, protocol: 1,
            };
            if args[0] == "select-preferred" { manager.select_preferred(&target)? } else { manager.select(&target)? }
        },
        _ => return Err("usage: bridge-artifact [--store ABSOLUTE_DIR] import MANIFEST JAR | {select-loader|select-preferred} LOADER MC_VERSION LOADER_VERSION JAVA_MAJOR".into()),
    };
    println!("{}", serde_json::to_string_pretty(&manifest)?);
    Ok(())
}
