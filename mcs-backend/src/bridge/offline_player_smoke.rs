//! Opt-in end-to-end check with an operator-provided NeoForge seed and Bridge JAR.
use super::manual_validation::{run, ValidationInput};

#[tokio::test]
#[ignore = "requires a local JVM, installer seed and exact Bridge artifact"]
async fn real_offline_player() {
    let var = |key| std::env::var(key).unwrap_or_else(|_| panic!("missing {key}"));
    let work = tempfile::tempdir().unwrap();
    let report = run(ValidationInput {
        mc_version: var("MCS_SMOKE_MC"),
        loader: "neoforge".into(),
        loader_version: var("MCS_SMOKE_LOADER"),
        bridge_version: var("MCS_SMOKE_BRIDGE"),
        bridge_sha256: var("MCS_SMOKE_SHA256"),
        libraries: var("MCS_SMOKE_LIBRARIES").into(),
        java: var("MCS_SMOKE_JAVA").into(),
        bridge_jar: var("MCS_SMOKE_JAR").into(),
        work_root: work.path().join("work"),
        retain_on_failure: false,
    })
    .await;
    eprintln!("{}", serde_json::to_string_pretty(&report).unwrap());
    for id in ["players.list", "event.player_join", "event.chat", "event.player_advancement", "event.player_death", "event.player_leave"] {
        assert!(report.checks.contains_key(id), "missing live observation: {id}");
    }
    assert_eq!(report.exit_code, Some(0));
    assert_eq!(work.path().join("work").read_dir().unwrap().count(), 0);
}
