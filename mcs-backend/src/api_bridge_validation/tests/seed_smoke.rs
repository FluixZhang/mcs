//! Opt-in, real-network cold provisioning regression. Only the temporary lab is written.
use super::*;
use std::{fs, os::unix::fs::MetadataExt, path::PathBuf};

#[tokio::test]
#[ignore = "downloads an official server and loader, launches a disposable world and headless player"]
async fn cold_seed_from_official_release() {
    let temp = tempfile::tempdir().unwrap();
    let var = |s| std::env::var(s).unwrap_or_else(|_| panic!("missing {s}"));
    let target = Target {
        loader: std::env::var("MCS_SMOKE_LOADER_KIND").unwrap_or_else(|_| "neoforge".into()),
        mc_version: var("MCS_SMOKE_MC"),
        loader_version: var("MCS_SMOKE_LOADER"),
    };
    let mut cfg = ApplicationConfig::from_data_root(temp.path()).unwrap();
    cfg.java_roots = vec![PathBuf::from(var("MCS_SMOKE_JAVA_ROOT"))];
    let store = Arc::new(SqliteStore::open(&cfg.database_path).await.unwrap());
    let app = Application::initialize(cfg, store).await.unwrap();
    // Optional operator-supplied *private copy* of another loader's libraries.
    // There are no sibling seeds in this lab: a hit during installation must
    // come from the global content cache rather than sibling/path lookup.
    let donor = std::env::var_os("MCS_SMOKE_DONOR_LIBRARIES");
    if let Some(source) = &donor {
        let lab = temp.path().join("bridge-validation");
        fs::create_dir_all(&lab).unwrap();
        let published = temp.path().join("donor-layout");
        seed_cache::materialize_libraries(source.as_ref(), &lab.join("library-cache"), &published).unwrap();
    }
    let cold = crate::bridge::manual_validation::Progress::default();
    let prepared = seed::ensure_observed(&app, &target, &cold).await;
    let stages = cold.diagnostics().2;
    eprintln!("Cold preparation: {}", serde_json::to_string_pretty(&stages).unwrap());
    prepared.expect("cold install");
    assert!(stages.iter().filter(|stage| !stage.lines.is_empty()).count() >= 3);
    if donor.is_some() {
        assert!(stages.iter().flat_map(|s| &s.lines).any(|s| s.split("global CAS: ").skip(1).any(|v| v.split_whitespace().next().and_then(|n| n.parse::<usize>().ok()).is_some_and(|n| n > 0))), "no verified cross-loader prefill hit");
    }
    let dir = temp.path().join("bridge-validation/seeds").join(&target.loader).join(&target.mc_version).join(&target.loader_version);
    assert_eq!(fs::read(dir.join("eula.txt")).unwrap(), b"eula=true\n");
    let libraries = dir.join("libraries");
    let args = dir.join(crate::bridge::manual_validation::launch_argfile(&target.loader, &target.mc_version, &target.loader_version).unwrap());
    let ino = fs::metadata(&args).unwrap().ino();
    let warm = crate::bridge::manual_validation::Progress::default();
    seed::ensure_observed(&app, &target, &warm).await.expect("reuse accepted seed");
    eprintln!("Exact seed reuse: {}", serde_json::to_string_pretty(&warm.diagnostics().2).unwrap());
    assert!(warm.diagnostics().2.iter().any(|s| !s.lines.is_empty()));
    assert_eq!(fs::metadata(&args).unwrap().ino(), ino);
    // Optional seed-only rehearsal: return only the immutable input layout
    // under the caller's private TMPDIR, not a run or compatibility evidence.
    if std::env::var("MCS_SMOKE_KEEP_SEED_ONLY").as_deref() == Ok("1") {
        let kept = dir.strip_prefix(temp.path()).unwrap().to_owned();
        eprintln!("Prepared exact seed (not verified): {}", temp.keep().join(kept).display());
        return;
    }
    let report = crate::bridge::manual_validation::run_observed(crate::bridge::manual_validation::ValidationInput {
        mc_version: target.mc_version, loader: target.loader, loader_version: target.loader_version,
        bridge_version: var("MCS_SMOKE_BRIDGE"), bridge_sha256: var("MCS_SMOKE_SHA256"),
        bridge_jar: var("MCS_SMOKE_JAR").into(), java: dir.join("java"), libraries,
        work_root: temp.path().join("bridge-validation/work"),
        retain_on_failure: false,
    }, warm.clone()).await;
    let stages = warm.diagnostics().2;
    eprintln!("Reuse & run: {}", serde_json::to_string_pretty(&stages).unwrap());
    assert!(stages.iter().filter(|stage| !stage.lines.is_empty()).count() >= 5);
    eprintln!("Cold seed: {} checks passed; failures={:?}, skipped={:?}, error={:?}",report.checks.len(),report.failed_checks,report.skipped_checks,report.error);
    if let Ok(fragment) = std::env::var("MCS_SMOKE_EXPECT_RUNTIME_ERROR") {
        assert!(!fragment.is_empty() && report.jvm_started && !report.passed);
        eprintln!("Runtime evidence: exit={:?} tail={:?}", report.exit_code, report.log_tail);
        assert!(report.error.as_deref().is_some_and(|s| s.contains(&fragment)));
        return;
    }
    assert!(report.passed && report.skipped_checks.is_empty());
    assert!(report.checks.contains_key("event.player_death"));
}
