//! Offline release-selector sweep. Imports real JARs into a disposable CAS only.
use mcs_backend::{
    bridge::artifact::{
        BridgeArtifactConfig, BridgeArtifactError, BridgeArtifactManager, BridgeArtifactManifest,
        BridgeCompatibility,
    },
    modpack::ModLoaderType,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{env, fs, path::PathBuf};

type Error = Box<dyn std::error::Error>;

#[derive(Deserialize)]
struct Row {
    mc: String,
    java: u32,
    loader: String,
    versions: Vec<String>,
}

/// A passed parity_smoke.py run may only be credited to the same release bytes.
#[derive(Deserialize)]
struct LiveRun {
    passed: bool,
    exit_code: i32,
    sha256: String,
    player_test: bool,
    co_mods: Value,
    frames: Vec<Value>,
}

fn replay_evidence(manager: &BridgeArtifactManager, rows: &[Row], dir: PathBuf) -> Result<Vec<Value>, Error> {
    let mut files: Vec<_> = fs::read_dir(dir)?.map(|entry| entry.map(|e| e.path())).collect::<Result<_, _>>()?;
    files.sort();
    let mut matches = Vec::new();
    for path in files.into_iter().filter(|p| p.extension().is_some_and(|s| s == "json")) {
        let run: LiveRun = serde_json::from_slice(&fs::read(&path)?)?;
        let hello = run.frames.first().ok_or("empty parity transcript")?;
        let loader = hello["loader"].as_str().ok_or("missing loader in hello")?;
        let mc = hello["mc_version"].as_str().ok_or("missing MC in hello")?;
        let version = hello["loader_version"].as_str().ok_or("missing loader version in hello")?;
        let row = rows.iter().find(|r| r.loader == loader && r.mc == mc && r.versions.iter().any(|v| v == version))
            .ok_or_else(|| format!("{}: live tuple not in supplied catalog", path.display()))?;
        let selected = manager.select_preferred(&BridgeCompatibility {
            loader: loader_type(loader)?, mc_version: mc.to_owned(), loader_version: version.to_owned(), java_major: row.java, protocol: 1,
        })?;
        if !run.passed || run.exit_code != 0 || hello["type"] != "hello" || hello["protocol"] != 1
            || hello["bridge_version"] != selected.bridge_version || selected.sha256 != run.sha256 {
            return Err(format!("{}: failed run or selected build differs from tested build", path.display()).into());
        }
        matches.push(json!({"file": path.file_name().unwrap().to_string_lossy(), "artifact": selected.artifact_id,
            "mc": mc, "loader": loader, "loader_version": version, "sha256": run.sha256,
            "player_test": run.player_test, "co_mods": run.co_mods}));
    }
    if matches.is_empty() { return Err("empty parity evidence directory".into()); }
    Ok(matches)
}

fn loader_type(name: &str) -> Result<ModLoaderType, Error> {
    match name {
        "fabric" => Ok(ModLoaderType::Fabric),
        "forge" => Ok(ModLoaderType::Forge),
        "neoforge" => Ok(ModLoaderType::NeoForge),
        other => Err(format!("unknown loader: {other}").into()),
    }
}
fn select_runs(manager: &BridgeArtifactManager, row: &Row) -> Result<Vec<Value>, Error> {
    let loader = loader_type(&row.loader)?;
    let mut runs: Vec<(Option<String>, Vec<&String>)> = Vec::new();
    for version in &row.versions {
        let target = BridgeCompatibility {
            loader,
            mc_version: row.mc.clone(),
            java_major: row.java,
            protocol: 1,
            loader_version: version.clone(),
        };
        let id = match manager.select_preferred(&target) {
            Ok(m) => Some(m.artifact_id),
            Err(BridgeArtifactError::Incompatible) => None,
            Err(e) => return Err(format!("{} {} {version}: {e}", row.mc, row.loader).into()),
        };
        if runs.last().is_none_or(|(last, _)| last != &id) {
            runs.push((id, Vec::new()));
        }
        runs.last_mut().unwrap().1.push(version);
    }
    Ok(runs.into_iter().map(|(id, versions)| {
        let last = versions.len() - 1;
        let mut samples = vec![versions[0], versions[last / 2], versions[last]];
        samples.dedup();
        json!({"artifact": id, "count": versions.len(), "samples": samples})
    }).collect())
}

fn main() -> Result<(), Error> {
    let mut args = env::args_os().skip(1).map(PathBuf::from).peekable();
    let catalog = args.next().ok_or("usage: bridge_matrix CATALOG [--require-each] [--parity-dir DIR] MANIFEST...")?;
    let mut require_each = false;
    let mut parity_dir = None;
    while let Some(flag) = args.peek().and_then(|p| p.to_str()) {
        match flag {
            "--require-each" => { args.next(); require_each = true; }
            "--parity-dir" => { args.next(); parity_dir = Some(args.next().ok_or("missing parity directory")?); }
            _ => break,
        }
    }
    let rows: Vec<Row> = serde_json::from_slice(&fs::read(catalog)?)?;
    let tmp = tempfile::tempdir()?;
    let config = BridgeArtifactConfig::new(tmp.path().join("store"));
    let max = config.max_jar_bytes;
    let manager = BridgeArtifactManager::new(config)?;
    let mut artifacts = Vec::new();
    for path in args {
        let manifest: BridgeArtifactManifest = serde_json::from_slice(&fs::read(&path)?)?;
        manifest.validate(max)?;
        let jar = path.with_file_name(&manifest.file);
        artifacts.push(manager.import(&path, jar).map_err(|e| format!("{}: {e}", path.display()))?);
    }
    if artifacts.is_empty() || rows.is_empty() {
        return Err("empty release set or catalog".into());
    }
    let parity = parity_dir.map(|dir| replay_evidence(&manager, &rows, dir)).transpose()?;
    let mut report = Vec::new();
    let mut gaps = 0;
    for row in rows {
        let segments = select_runs(&manager, &row)?;
        if !segments.is_empty() && segments.iter().all(|s| s["artifact"].is_null()) {
            gaps += 1;
        }
        report.push(json!({"mc": row.mc, "java": row.java, "loader": row.loader,
            "published_candidates": row.versions.len(), "segments": segments}));
    }
    let result = json!({"check": "artifact-selection-only", "artifacts": artifacts, "rows": report, "matched_parity_evidence": parity});
    println!("{}", serde_json::to_string_pretty(&result)?);
    if require_each && gaps > 0 {
        return Err(format!("{gaps} published MC/loader rows without a selectable artifact").into());
    }
    Ok(())
}
