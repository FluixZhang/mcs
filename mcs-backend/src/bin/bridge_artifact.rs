//! Administrator-only local release import, selection and offline retirement. No HTTP or game launch.
#[path = "bridge_artifact/retire.rs"]
mod retire;

use mcs_backend::{
    bridge::artifact::{BridgeArtifactConfig, BridgeArtifactManager, BridgeCompatibility},
    application::ApplicationConfig,
    modpack::ModLoaderType,
};

/// A CLI pointed at a service data root must enforce the same durable limit as
/// the supervisor. An explicit --store has no associated service configuration.
async fn managed_config(root: &std::path::Path) -> Result<BridgeArtifactConfig, Box<dyn std::error::Error>> {
    use mcs_backend::config::{ConfigStore, FileConfigStore};
    if !root.join("config/overrides.json").try_exists()? {
        return Ok(BridgeArtifactConfig::new(root.join("bridge-artifacts")));
    }
    let store = FileConfigStore::open(root)?;
    store.register_schema(BridgeArtifactConfig::NAMESPACE, BridgeArtifactConfig::schema()).await?;
    Ok(BridgeArtifactConfig::from_store(&store, root).await?)
}

#[cfg(test)]
#[tokio::test]
async fn cli_uses_managed_size_but_never_legacy_store_dir() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    assert_eq!(managed_config(root).await.unwrap().max_jar_bytes, BridgeArtifactConfig::default().max_jar_bytes);
    assert!(!root.join("config").exists());
    std::fs::create_dir(root.join("config")).unwrap();
    std::fs::write(root.join("config/overrides.json"),
        br#"{"bridge_artifacts":{"max_jar_bytes":2048,"store_dir":"/ignored"}}"#).unwrap();
    let config = managed_config(root).await.unwrap();
    assert_eq!(config.max_jar_bytes, 2048);
    assert_eq!(config.store_dir, root.join("bridge-artifacts"));
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("retire-offline") {
        return retire::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("uninstall-offline") {
        return retire::uninstall(&args[1..]).await;
    }
    if args.first().map(String::as_str) == Some("verify-offline") {
        return retire::verify(&args[1..]).await;
    }
    if args.first().map(String::as_str) == Some("upgrade-offline") {
        return retire::upgrade(&args[1..]).await;
    }
    if args.first().map(String::as_str) == Some("candidate-batch-offline") {
        return retire::candidate_batch(&args[1..]).await;
    }
    if args.first().map(String::as_str) == Some("import-offline") {
        return retire::import(&args[1..]).await;
    }
    let config = if args.first().map(String::as_str) == Some("--store") {
        if args.len() < 3 { return Err("--store needs an absolute private directory and a command".into()); }
        let root = args.remove(1);
        if !std::path::Path::new(&root).is_absolute() { return Err("store must be absolute".into()); }
        args.remove(0);
        BridgeArtifactConfig::new(root)
    } else {
        managed_config(ApplicationConfig::from_env()?.data_root()).await?
    };
    let manager = BridgeArtifactManager::new(config)?;
    if args.as_slice() == ["install-source"] {
        let manifests = mcs_backend::bridge::artifact::installation_catalog(manager.list()?);
        println!("{}", serde_json::to_string_pretty(&manifests)?);
        return Ok(());
    }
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
        _ => return Err("usage: bridge-artifact [--store ABSOLUTE_DIR] install-source | import MANIFEST JAR | {select-loader|select-preferred} LOADER MC_VERSION LOADER_VERSION JAVA_MAJOR; or bridge-artifact retire-offline {check|apply} ABSOLUTE_DATA_ROOT ARTIFACT_ID EXPECTED_SHA256".into()),
    };
    println!("{}", serde_json::to_string_pretty(&manifest)?);
    Ok(())
}
