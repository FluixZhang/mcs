use super::*;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

// This crate is intentionally outside the backend package. Ask Cargo for the
// artifact it just checked, not an old target/{debug,release} executable on disk.
pub(super) fn helper_path() -> &'static Path {
    static PLAYER: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    PLAYER.get_or_init(|| {
        let build = std::process::Command::new(env!("CARGO"))
            .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../tools/fake_player"))
            .args([
                "build",
                "--locked",
                "--bin",
                "fake_player",
                "--message-format=json-render-diagnostics",
            ])
            .stderr(std::process::Stdio::inherit())
            .output()
            .expect("start cargo build for the validation player");
        assert!(build.status.success(), "fake_player build failed");
        String::from_utf8(build.stdout)
            .unwrap()
            .lines()
            .find_map(|line| {
                let artifact: Value = serde_json::from_str(line).ok()?;
                (artifact["reason"] == "compiler-artifact"
                    && artifact["target"]["name"] == "fake_player")
                    .then(|| artifact["executable"].as_str().map(PathBuf::from))
                    .flatten()
            })
            .expect("Cargo did not report the fake_player executable")
    })
}

fn pair() -> (Wire, Wire) {
    let (a, b) = UnixStream::pair().unwrap();
    (
        Wire(BufReader::new(a), Vec::new()),
        Wire(BufReader::new(b), Vec::new()),
    )
}
#[tokio::test]
async fn unsupported_version_from_real_player_stays_unverified() {
    let (mut wire, _peer) = pair();
    let mut r = ValidationEvidence::default();
    probe(
        &mut wire,
        25565,
        "unsupported",
        "test",
        &[json!("players")],
        &mut r,
        &Progress::default(),
    )
    .await;
    assert!(r.checks.is_empty() && r.failed_checks.is_empty());
    assert!(
        r.skipped_checks[ONLINE].contains("unsupported Minecraft version"),
        "{r:?}"
    );
}

fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}
fn event(kind: &str) -> Value {
    json!({"type":"event","event":kind,"timestamp":timestamp(),"player":{"name":NAME,"uuid":UUID}})
}
fn telemetry() -> Value {
    json!({"type":"telemetry","timestamp":timestamp(),"players":[{"name":NAME,"uuid":UUID,"dimension":"minecraft:overworld","ping":0,"x":1,"y":64,"z":1}],"online_players":1,"dimensions":[{"id":"minecraft:overworld","loaded_chunks":12}]})
}
fn caps() -> Vec<Value> {
    FEATURES.iter().map(|(_, cap)| json!(cap)).collect()
}
fn helper(dir: &Path, body: &str) -> PathBuf {
    let script = dir.join("probe");
    fs::write(
        &script,
        format!("#!/bin/sh\nset -eu\ncd '{}'\n{body}", dir.display()),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    script
}
async fn marker(path: PathBuf) {
    timeout(Duration::from_secs(2), async {
        while !path.is_file() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn interleaved_frames_survive_helper_readiness_and_command_replies() {
    let dir = tempfile::tempdir().unwrap();
    let script = helper(
        dir.path(),
        r#"
[ "$*" = '25565 1.20.4 McsProbe mcs-player-test' ]
while [ ! -f joined ]; do sleep 0.01; done
echo MCS_PLAYER_READY
read -r line; [ "$line" = chat ]; touch sent
read -r line; [ "$line" = quit ]; touch left
"#,
    );
    let (mut wire, mut peer) = pair();
    let mut r = ValidationEvidence::default();
    r.failed_checks
        .insert("dimensions.list".into(), "no chunks in empty server".into());
    let caps = caps();
    let progress = Progress::default();
    let probe = probe_with_helper(
        &mut wire,
        25565,
        "1.20.4",
        "test",
        &caps,
        &mut r,
        Some(&script),
        &progress,
    );
    let frames = async {
        peer.send(event("player_join")).await.unwrap();
        peer.send(telemetry()).await.unwrap();
        fs::write(dir.path().join("joined"), "").unwrap();
        marker(dir.path().join("sent")).await;
        let mut chat = event("chat");
        chat["message"] = json!("mcs-player-test");
        peer.send(chat).await.unwrap();
        let cmd = peer.recv().await.unwrap();
        assert_eq!(
            cmd["command"],
            format!("advancement grant {NAME} only {ADV}")
        );
        let mut adv = event("player_advancement");
        adv["advancement_id"] = json!(ADV);
        peer.send(adv).await.unwrap();
        peer.send(json!({"type":"command_result","id":cmd["id"],"success":true}))
            .await
            .unwrap();
        score_reply(
            &mut peer,
            "scoreboard objectives add mcsDeaths deathCount",
            true,
            1,
        )
        .await;
        // Even a successful /kill can leave the player alive during login.
        score_reply(&mut peer, "kill McsProbe", true, 1).await;
        score_reply(
            &mut peer,
            "scoreboard players get McsProbe mcsDeaths",
            false,
            0,
        )
        .await;
        score_reply(&mut peer, "kill McsProbe", true, 1).await;
        let mut death = event("player_death");
        death["message"] = json!("Localized death message");
        peer.send(death).await.unwrap();
        score_reply(
            &mut peer,
            "scoreboard players get McsProbe mcsDeaths",
            true,
            1,
        )
        .await;
        marker(dir.path().join("left")).await;
        peer.send(event("player_leave")).await.unwrap();
    };
    timeout(Duration::from_secs(8), async {
        tokio::join!(probe, frames)
    })
    .await
    .unwrap();
    let stages = serde_json::to_string(&progress.diagnostics().2).unwrap();
    assert!(
        stages.contains("Offline player ready") && stages.contains("Requesting player disconnect")
    );
    assert!(!stages.contains("mcs-player-test"));
    for (id, _) in FEATURES {
        assert!(r.checks.contains_key(id), "{r:?}");
    }
    assert_eq!(
        r.checks[DEATH]["validation_trigger"],
        json!({"attempt":2,"deathCount":1})
    );
    assert_eq!(
        r.checks["dimensions.list"]["dimensions"][0]["loaded_chunks"],
        12
    );
    assert!(r.failed_checks.is_empty() && r.skipped_checks.is_empty());
}

#[tokio::test]
async fn reject_mismatched_identity_stale_inactive_or_server_evidence() {
    let (mut wire, _peer) = pair();
    let mut r = ValidationEvidence::default();
    let all: BTreeSet<_> = FEATURES.into_iter().map(|(id, _)| id).collect();
    let mut s = Session {
        wire: &mut wire,
        report: &mut r,
        advertised: all.clone(),
        armed: all,
        death_frame: None,
        before_ready: None,
        message: "unique".into(),
    };
    let mut bad = event("player_join");
    bad["player"]["uuid"] = json!("another-player");
    s.observe(bad);
    let mut bad = event("player_leave");
    bad["timestamp"] = json!(1);
    s.observe(bad);
    let mut bad = event("chat");
    bad["source"] = json!("server");
    bad["message"] = json!("unique");
    s.observe(bad);
    let mut bad = event("player_advancement");
    bad["advancement_id"] = json!("minecraft:story/root");
    s.observe(bad);
    s.observe(event("player_death"));
    let mut wrong = event("player_death");
    wrong["message"] = json!("McsProbe was killed");
    wrong["player"]["uuid"] = json!("another-player");
    s.observe(wrong);
    assert!(s.death_frame.is_none());
    let mut bad = telemetry();
    bad["online_players"] = json!(0);
    s.observe(bad);
    let mut bad = telemetry();
    bad["players"][0]["name"] = json!("Wrong");
    s.observe(bad);
    s.armed.remove(CHAT);
    let mut good = event("chat");
    good["message"] = json!("unique");
    s.observe(good);
    assert!(FEATURES.iter().all(|(id, _)| !r.checks.contains_key(*id)));
}

#[tokio::test]
async fn no_ready_marker_is_unverified_and_stalled_helper_is_reaped() {
    let dir = tempfile::tempdir().unwrap();
    let script = helper(
        dir.path(),
        "echo $$ > pid\necho 'unsupported fixture' >&2\nprintf '%04096d' 0\nexec /bin/sleep 60\n",
    );
    let (mut wire, mut peer) = pair();
    peer.send(event("player_join")).await.unwrap();
    let mut r = ValidationEvidence::default();
    timeout(
        Duration::from_secs(5),
        probe_with_helper(
            &mut wire,
            1234,
            "1.20.4",
            "test",
            &[json!("event_player_join")],
            &mut r,
            Some(&script),
            &Progress::default(),
        ),
    )
    .await
    .unwrap();
    let pid = fs::read_to_string(dir.path().join("pid"))
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    assert!(r.checks.is_empty() && r.failed_checks.is_empty());
    assert!(r.skipped_checks[JOIN].contains("unsupported fixture"));
    assert!(r.skipped_checks[CHAT].contains("did not advertise"));
}

#[test]
fn dimensions_distinguish_idle_zero_from_malformed_or_occupied_then_retry() {
    let mut r = ValidationEvidence::default();
    let mut v = telemetry();
    v["dimensions"][0]["loaded_chunks"] = json!(0);
    v["online_players"] = json!(0);
    record_dimensions(&mut r, &v);
    assert!(
        !r.failed_checks.contains_key("dimensions.list")
            && r.skipped_checks.contains_key("dimensions.list")
    );
    v["online_players"] = json!(1);
    record_dimensions(&mut r, &v);
    assert!(r.failed_checks["dimensions.list"].contains("loaded_chunks"));
    assert!(!r.skipped_checks.contains_key("dimensions.list"));
    record_dimensions(&mut r, &telemetry());
    assert!(r.checks.contains_key("dimensions.list") && r.failed_checks.is_empty());
}

#[tokio::test]
async fn rejected_trigger_is_not_a_failed_event_hook() {
    let (mut wire, mut peer) = pair();
    let mut r = ValidationEvidence::default();
    let mut session = Session {
        wire: &mut wire,
        report: &mut r,
        advertised: BTreeSet::from([ADVANCE]),
        armed: BTreeSet::new(),
        message: String::new(),
        death_frame: None,
        before_ready: None,
    };
    let respond = async {
        let cmd = peer.recv().await.unwrap();
        peer.send(json!({"type":"command_result","id":cmd["id"],"success":false,"output":["Player not found"]})).await.unwrap();
    };
    tokio::join!(
        session.trigger(ADVANCE, 4, format!("advancement grant {NAME} only {ADV}")),
        respond
    );
    assert!(r.checks.is_empty() && r.failed_checks.is_empty());
    assert!(r.skipped_checks[ADVANCE].contains("Player not found"));
}

async fn score_reply(peer: &mut Wire, command: &str, success: bool, result: i32) {
    let cmd = peer.recv().await.unwrap();
    assert_eq!(cmd["command"], command);
    peer.send(json!({"type":"command_result","id":cmd["id"],"success":success,"callback_received":true,"result":result})).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn death_requires_both_vanilla_score_and_bridge_frame() {
    for (count, frame) in [(0, false), (0, true), (1, false)] {
        let (mut wire, mut peer) = pair();
        let mut r = ValidationEvidence::default();
        let mut s = Session {
            wire: &mut wire,
            report: &mut r,
            advertised: BTreeSet::from([DEATH]),
            armed: BTreeSet::new(),
            message: String::new(),
            death_frame: None,
            before_ready: None,
        };
        let respond = async {
            score_reply(
                &mut peer,
                "scoreboard objectives add mcsDeaths deathCount",
                true,
                1,
            )
            .await;
            for _ in 0..if count == 0 && !frame { 3 } else { 1 } {
                score_reply(&mut peer, "kill McsProbe", true, 1).await;
                if frame {
                    let mut v = event("player_death");
                    v["message"] = json!("McsProbe was killed");
                    peer.send(v).await.unwrap();
                }
                score_reply(
                    &mut peer,
                    "scoreboard players get McsProbe mcsDeaths",
                    true,
                    count,
                )
                .await;
            }
        };
        tokio::join!(s.death(), respond);
        assert!(!r.checks.contains_key(DEATH));
        if count > 0 {
            assert!(r.failed_checks[DEATH].contains("deathCount=1"));
        } else {
            assert!(r.skipped_checks[DEATH].contains("No positive deathCount"));
        }
    }
}
