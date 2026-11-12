//! Read-only argfile verification. Never saves metadata or starts a server.
//! cargo run --example verify_jvm_parameters -- /trusted/jdk/bin/java /pack/root
use std::{collections::HashMap, path::PathBuf};
use mcs_backend::{installer::types::LaunchSpec, instance::jvm_parameters::{entrypoint, plan_pack_arguments, validate_with_java}};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 2 { return Err("usage: verify_jvm_parameters <trusted-java> <pack-directory>".into()); }
    let java = PathBuf::from(&args[0]);
    let dir = PathBuf::from(&args[1]);
    let spec = LaunchSpec { java_path: java.clone(), working_dir: dir.clone(), env: HashMap::new(),
        jvm_args: vec!["-Xms1G".into(), "-Xmx2G".into(), "-jar".into(), "__NEVER_EXECUTE__.jar".into(), "nogui".into()] };
    let (planned, manifest) = plan_pack_arguments(&dir, &spec)?.ok_or("user_jvm_args.txt absent")?;
    let end = entrypoint(&planned.jvm_args).ok_or("missing managed entrypoint")?;
    let flags: Vec<_> = planned.jvm_args[..end].iter().filter(|s| !s.starts_with("-Xms") && !s.starts_with("-Xmx")).cloned().collect();
    validate_with_java(&java, &flags).await?;
    println!("Safe Java -version check passed: {} tuning flags, {} import warnings. No manifest saved, no game started; probe heap capped at 64M.", flags.len(), manifest.warnings.len());
    Ok(())
}
