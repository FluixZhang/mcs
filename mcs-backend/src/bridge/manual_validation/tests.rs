use super::*;
fn fixture() -> ValidationInput {
    ValidationInput {
        mc_version: "1.20.4".into(),
        loader: "neoforge".into(),
        loader_version: "20.4.237".into(),
        bridge_version: "0.1.19".into(),
        bridge_sha256: "a".repeat(64),
        work_root: "missing".into(),
        java: "missing".into(),
        libraries: "missing".into(),
        bridge_jar: "missing".into(),
        retain_on_failure: false,
    }
}
#[tokio::test]
async fn rejects_nonexact_requests_before_launch() {
    let i = fixture();
    for bad in [
        ValidationInput {
            loader_version: "*".into(),
            ..i.clone()
        },
        ValidationInput {
            loader: "../forge".into(),
            ..i.clone()
        },
        ValidationInput {
            loader_version: "21.1.1".into(),
            ..i.clone()
        },
    ] {
        assert!(argfile(&bad).is_err());
        let progress = Progress::default();
        let r = run_observed(bad, progress.clone()).await;
        let logs = progress.diagnostics().2;
        assert_eq!(logs.last().unwrap().phase, "preparing");
        assert!(logs
            .last()
            .unwrap()
            .lines
            .last()
            .unwrap()
            .contains("failed"));
        assert!(!r.passed && r.checks.is_empty() && r.exit_code.is_none());
    }
}
#[test]
fn exact_loader_argfiles_and_untrusted_components() {
    for (loader, build, module) in [
        ("forge", "49.2.0", "net/minecraftforge/forge/1.20.4-49.2.0"),
        ("fabric", "0.16.0", "mcs/fabric/1.20.4/0.16.0"),
        ("neoforge", "20.4.237", "net/neoforged/neoforge/20.4.237"),
    ] {
        let i = ValidationInput {
            loader: loader.into(),
            loader_version: build.into(),
            ..fixture()
        };
        assert_eq!(
            argfile(&i).unwrap(),
            PathBuf::from(format!("libraries/{module}/unix_args.txt"))
        );
        for bad in [
            "../outside",
            "1.0/../other",
            "/abs",
            "1\\other",
            "1.0\n-jar",
            "1.*",
            "@other",
        ] {
            for field in [0, 1, 2] {
                let mut invalid = i.clone();
                *match field {
                    0 => &mut invalid.mc_version,
                    1 => &mut invalid.loader_version,
                    _ => &mut invalid.bridge_version,
                } = bad.into();
                assert!(argfile(&invalid).is_err());
            }
        }
    }
}
#[test]
fn fabric_requires_exact_semver() {
    for mc in ["26", "26.03", "1.20.4.1", "26..3"] {
        assert!(launch_argfile("fabric", mc, "0.20.1").is_err());
    }
    for build in ["0.20.1", "0.4.1+build.164", "0.16.0-rc.1", "0.1.0.48"] {
        assert!(launch_argfile("fabric", "26.3", build).is_ok());
    }
    for build in [
        "latest",
        "0.20",
        "0.20.1.x",
        "0.01.2",
        "0.2.1-01",
        "0.2.1+",
        "0.2.1+b..x",
    ] {
        assert!(launch_argfile("fabric", "26.3", build).is_err());
    }
}
#[test]
fn no_writable_shared_state_or_link_escape() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    fs::write(src.path().join("data.jar"), b"original").unwrap();
    let copy = |p: &Path| {
        copy_libraries(
            &open_directory_nofollow(src.path()).unwrap(),
            p,
            0,
            &mut (4096, 100),
            Instant::now() + Duration::from_secs(5),
        )
    };
    copy(&dst.path().join("libs")).unwrap();
    fs::write(dst.path().join("libs/data.jar"), b"replacement").unwrap();
    assert_eq!(fs::read(src.path().join("data.jar")).unwrap(), b"original");
    std::os::unix::fs::symlink(src.path(), src.path().join("escape")).unwrap();
    assert!(copy(&dst.path().join("more")).is_err());
}
#[test]
fn prepared_snapshot_uses_its_own_eula_and_only_real_seed_entries() {
    use std::os::unix::fs::symlink;
    let seed = tempfile::tempdir().unwrap();
    let mut i = ValidationInput {
        loader: "fabric".into(),
        loader_version: "0.20.1".into(),
        ..fixture()
    };
    i.libraries = seed.path().join("libraries");
    i.bridge_jar = seed.path().join("candidate.jar");
    fs::write(&i.bridge_jar, b"fixture").unwrap();
    i.bridge_sha256 = format!("{:x}", Sha256::digest(b"fixture"));
    let args = argfile(&i).unwrap();
    let installed = seed.path().join(&args);
    fs::create_dir_all(installed.parent().unwrap()).unwrap();
    fs::write(&installed, "generated args").unwrap();
    fs::write(seed.path().join("eula.txt"), "eula=false\n").unwrap();
    let work = tempfile::tempdir().unwrap();
    prepare(&i, work.path(), &args).unwrap();
    assert_eq!(
        fs::read_to_string(work.path().join("eula.txt")).unwrap(),
        "eula=true\n"
    );
    assert_eq!(
        fs::read_to_string(seed.path().join("eula.txt")).unwrap(),
        "eula=false\n"
    );

    let redirected = seed.path().join("redirected");
    symlink(seed.path(), &redirected).unwrap();
    let mut bad = i.clone();
    bad.libraries = redirected.join("libraries");
    assert!(prepare(&bad, tempfile::tempdir().unwrap().path(), &args).is_err());
    bad = i.clone();
    bad.bridge_jar = seed.path().join("linked.jar");
    symlink(&i.bridge_jar, &bad.bridge_jar).unwrap();
    assert!(prepare(&bad, tempfile::tempdir().unwrap().path(), &args).is_err());
    fs::remove_file(&installed).unwrap();
    symlink(&i.bridge_jar, installed).unwrap();
    assert!(prepare(&i, tempfile::tempdir().unwrap().path(), &args).is_err());
}

#[tokio::test]
async fn failed_staging_reports_cause_and_cleanup_without_process_output() {
    let seed = tempfile::tempdir().unwrap();
    let i = ValidationInput {
        java: std::env::current_exe().unwrap(),
        work_root: seed.path().join("work"),
        libraries: seed.path().join("libraries"),
        bridge_jar: seed.path().join("bridge.jar"),
        ..fixture()
    };
    fs::create_dir(&i.libraries).unwrap();
    fs::write(&i.bridge_jar, b"test object contents must not be logged").unwrap();
    let root = i.work_root.clone();
    let progress = Progress::default();
    let r = run_observed(i, progress.clone()).await;
    assert!(!r.passed && r.exit_code.is_none() && r.log_tail.is_none());
    let stages = progress.diagnostics().2;
    let logs = serde_json::to_string(&stages).unwrap();
    assert!(logs.contains("bridge object digest mismatch"));
    assert!(logs.contains("Removed disposable server directory"));
    assert!(!logs.contains("object contents") && !logs.contains("launching"));
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
}

#[tokio::test]
async fn retain_on_failure_preserves_work_dir_with_marker_metadata() {
    let seed = tempfile::tempdir().unwrap();
    let i = ValidationInput {
        java: std::env::current_exe().unwrap(),
        work_root: seed.path().join("work"),
        libraries: seed.path().join("libraries"),
        bridge_jar: seed.path().join("bridge.jar"),
        retain_on_failure: true,
        ..fixture()
    };
    fs::create_dir(&i.libraries).unwrap();
    fs::write(&i.bridge_jar, b"mismatched bytes").unwrap();
    let root = i.work_root.clone();
    let r = run_observed(i, Progress::default()).await;
    assert!(!r.passed);
    let dirs: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(dirs.len(), 1, "failed work dir should be retained");
    let marker: serde_json::Value =
        serde_json::from_slice(&fs::read(dirs[0].join(".mcs-retained.json")).unwrap()).unwrap();
    assert_eq!(marker["mc_version"], "1.20.4");
    assert_eq!(marker["loader"], "neoforge");
    assert_eq!(marker["loader_version"], "20.4.237");
    assert!(marker["retained_at_ms"].as_u64().unwrap_or(0) > 0);
}

#[tokio::test]
async fn mismatched_hello_never_verifies_a_capability() {
    let (server, mut adapter) = tokio::net::UnixStream::pair().unwrap();
    adapter.write_all(br#"{"type":"hello","protocol":1,"run_id":"previous","mc_version":"1.20.4","loader":"neoforge","loader_version":"20.4.237","bridge_version":"0.1.19","capabilities":["telemetry","event_player_join"]}"#).await.unwrap();
    adapter.write_all(b"\n").await.unwrap();
    let mut report = ValidationEvidence::default();
    assert!(timeout(
        Duration::from_secs(2),
        protocol::exercise(
            server,
            &fixture(),
            "this-run",
            &mut report,
            None,
            &Progress::default()
        ),
    )
    .await
    .expect("mismatched hello must be rejected immediately")
    .is_err());
    assert!(report.checks.is_empty());
}

#[tokio::test]
async fn timeout_reaps_unresponsive_child_and_removes_run_directory() {
    use std::os::unix::fs::PermissionsExt;
    let seed = tempfile::tempdir().unwrap();
    let mut i = fixture();
    let args = seed.path().join(argfile(&i).unwrap());
    fs::create_dir_all(args.parent().unwrap()).unwrap();
    fs::write(args, "unused").unwrap();
    i.bridge_jar = seed.path().join("bridge.jar");
    fs::write(&i.bridge_jar, b"test fixture").unwrap();
    i.bridge_sha256 = format!("{:x}", Sha256::digest(b"test fixture"));
    i.work_root = seed.path().join("work");
    i.libraries = seed.path().join("libraries");
    i.java = seed.path().join("stand-in");
    let seen = seed.path().join("seen");
    fs::write(
        &i.java,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$$\" \"$PWD\" > '{}'\necho early-loader-diagnostic >&2\nexec /bin/sleep 60\n",
            seen.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&i.java, fs::Permissions::from_mode(0o700)).unwrap();
    let mut report = ValidationEvidence::default();
    let progress = Progress::default();
    let observe = async {
        loop {
            let (phase, log) = progress.snapshot();
            if log
                .as_deref()
                .is_some_and(|s| s.contains("early-loader-diagnostic"))
            {
                assert_eq!(phase, "waiting_for_bridge");
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let execution = execute(
        i,
        &mut report,
        Duration::from_millis(300),
        Duration::from_millis(20),
        &progress,
    );
    let (outcome, observed) = tokio::join!(execution, timeout(Duration::from_secs(2), observe));
    observed.unwrap();
    let error = outcome.unwrap_err();
    assert!(error.to_string().contains("timed out"));
    assert!(report.checks.is_empty());
    assert!(report.failed_checks.contains_key("ipc.handshake"));
    assert!(report
        .log_tail
        .as_deref()
        .unwrap()
        .contains("early-loader-diagnostic"));
    let stages = progress.diagnostics().2;
    let lines = |phase: &str| {
        stages
            .iter()
            .find(|s| s.phase == phase)
            .unwrap()
            .lines
            .join("\n")
    };
    assert!(lines("staging_libraries").contains("private file copies"));
    let launch = lines("launching");
    assert!(launch.contains("-Xms128M -Xmx768M"));
    assert!(launch.contains("@libraries/net/neoforged/neoforge/20.4.237/unix_args.txt nogui"));
    assert!(!launch.contains("MCS_BRIDGE_SOCKET"));
    assert!(lines("stopping").contains("killing and reaping"));
    assert!(lines("cleaning_up").contains("Removed disposable server"));
    let observed = fs::read_to_string(seen).unwrap();
    let mut lines = observed.lines();
    let pid = lines.next().unwrap().parse::<i32>().unwrap();
    let root = Path::new(lines.next().unwrap());
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    assert!(!root.exists());
    assert!(seed.path().join("libraries").is_dir());
}

#[tokio::test]
async fn missing_jvm_and_tps_dont_suppress_other_observations() {
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, BufReader};
    let (server, adapter) = tokio::net::UnixStream::pair().unwrap();
    let peer = tokio::spawn(async move {
        let (rx, mut tx) = adapter.into_split();
        let mut rx = BufReader::new(rx).lines();
        async fn send(w: &mut tokio::net::unix::OwnedWriteHalf, v: Value) {
            w.write_all(format!("{v}\n").as_bytes()).await.unwrap()
        }
        send(&mut tx,json!({"type":"hello","protocol":1,"run_id":"test-run","mc_version":"1.20.4","loader":"neoforge","loader_version":"20.4.237","bridge_version":"0.1.19","capabilities":["command","complete","telemetry"]})).await;
        assert!(rx.next_line().await.unwrap().unwrap().contains("hello_ack"));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        for ts in [now - 2000, now] {
            send(&mut tx,json!({"type":"telemetry","timestamp":ts,"mspt":2.5,"sample_ticks":41,"sample_seconds":2.0,"players":[],"dimensions":[{"id":"minecraft:overworld","loaded_chunks":2}]})).await;
        }
        let request: Value = serde_json::from_str(&rx.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(request["command"], "list");
        send(
            &mut tx,
            json!({"type":"command_result","id":1,"success":true,"output":["Time is 45"]}),
        )
        .await;
        assert!(rx.next_line().await.unwrap().unwrap().contains("complete"));
        send(&mut tx,json!({"type":"complete_result","id":2,"success":true,"suggestions":[{"text":"time","start":0,"end":2}]})).await;
    });
    let mut r = ValidationEvidence::default();
    timeout(
        Duration::from_secs(5),
        protocol::exercise(
            server,
            &fixture(),
            "test-run",
            &mut r,
            None,
            &Progress::default(),
        ),
    )
    .await
    .expect("bounded mock exchange")
    .unwrap();
    timeout(Duration::from_secs(2), peer)
        .await
        .unwrap()
        .unwrap();
    for id in ["telemetry.jvm", "telemetry.tps"] {
        assert!(r.failed_checks.contains_key(id));
    }
    for id in [
        "ipc.handshake",
        "telemetry.mspt",
        "dimensions.list",
        "command.execute",
        "command.complete",
    ] {
        assert!(r.checks.contains_key(id));
    }
    assert!(!r.checks.contains_key("players.list"));
}

#[tokio::test]
#[ignore = "requires trusted prepared libraries, Java, bridge object/digest, and player helper"]
async fn live_neoforge() {
    live_exact("neoforge").await;
}

#[tokio::test]
#[ignore = "requires trusted exact Fabric seed and bridge object"]
async fn live_fabric() {
    live_exact("fabric").await;
}

#[tokio::test]
#[ignore = "requires trusted exact Forge seed and bridge object"]
async fn live_forge() {
    live_exact("forge").await;
}

async fn live_exact(loader: &str) {
    let env = |k: &str| std::env::var(format!("MCS_VALIDATION_TEST_{k}")).unwrap();
    let mut i = fixture();
    i.loader = loader.into();
    for (key, field) in [
        ("MC_VERSION", &mut i.mc_version),
        ("LOADER_VERSION", &mut i.loader_version),
        ("BRIDGE_VERSION", &mut i.bridge_version),
    ] {
        if let Ok(version) = std::env::var(format!("MCS_VALIDATION_TEST_{key}")) {
            *field = version;
        }
    }
    i.work_root = env("WORK_ROOT").into();
    i.java = env("JAVA").into();
    i.libraries = env("LIBRARIES").into();
    i.bridge_jar = env("JAR").into();
    i.bridge_sha256 = env("SHA256");
    let r = run(i).await;
    println!("{}", serde_json::to_string_pretty(&r).unwrap());
    assert!(r.passed);
    assert!(r.checks.contains_key("dimensions.list"));
    for id in ["players.list", "event.player_join", "event.player_leave"] {
        assert!(r.checks.contains_key(id), "missing {id}");
    }
}

#[test]
fn isolated_loopback_offline_profile() {
    let root = tempfile::tempdir().unwrap();
    write_probe_config(root.path()).unwrap();
    let props = fs::read_to_string(root.path().join("server.properties")).unwrap();
    let values: BTreeMap<_, _> = props
        .lines()
        .map(|line| line.split_once('=').unwrap())
        .collect();
    for (key, expected) in [
        ("server-ip", "127.0.0.1"),
        ("server-port", "0"),
        ("white-list", "true"),
        ("enforce-whitelist", "true"),
        ("online-mode", "false"),
        ("max-players", "1"),
        ("network-compression-threshold", "-1"),
        ("enable-rcon", "false"),
        ("enable-query", "false"),
        ("view-distance", "2"),
        ("simulation-distance", "2"),
    ] {
        assert_eq!(values[key], expected);
    }
    let allowed: Value =
        serde_json::from_slice(&fs::read(root.path().join("whitelist.json")).unwrap()).unwrap();
    assert_eq!(
        allowed,
        serde_json::json!([{"name":"McsProbe","uuid":"2693578b-ef14-3a13-9f63-e15e2dcd0ca2"}])
    );
}

#[test]
fn listener_discovery_ignores_other_processes_and_refuses_ambiguity() {
    use std::{net::TcpListener, os::fd::OwnedFd, process::Command};
    // Pass the chosen listener(s) only to this finite-lived child, not the
    // unrelated loopback listener sharing its network namespace.
    let _other = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut no_game = Command::new("/bin/sleep")
        .arg("5")
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let missing = owned_game_port(no_game.id());
    let _ = no_game.kill();
    no_game.wait().unwrap();
    assert!(missing.unwrap_err().to_string().contains("no owned"));
    for ambiguous in [false, true] {
        let a = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = a.local_addr().unwrap().port();
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("5").stdin(OwnedFd::from(a));
        if ambiguous {
            cmd.stdout(OwnedFd::from(TcpListener::bind(("127.0.0.1", 0)).unwrap()));
        }
        let mut child = cmd.spawn().unwrap();
        let discovered = owned_game_port(child.id());
        let _ = child.kill();
        child.wait().unwrap();
        if ambiguous {
            assert!(discovered.unwrap_err().to_string().contains("ambiguous"));
        } else {
            assert_eq!(discovered.unwrap(), port);
        }
    }
}

#[test]
fn forge_launch_preserves_argfile_and_only_stages_exact_shim() {
    let dir = tempfile::tempdir().unwrap();
    let release = crate::bridge::forge_release::ForgeRelease::exact("26.1.2", "64.1.6").unwrap();
    let args = dir.path().join(release.argfile());
    fs::create_dir_all(args.parent().unwrap()).unwrap();
    fs::write(
        &args,
        "-p libraries/cpw/x.jar bootstrap.Main --launchTarget forgeserver",
    )
    .unwrap();
    stage_forge_shim(dir.path(), &release).unwrap();
    fs::write(
        &args,
        "-Djava.net.preferIPv6Addresses=system -jar ../../escape.jar",
    )
    .unwrap();
    assert!(stage_forge_shim(dir.path(), &release).is_err());
    fs::write(
        &args,
        format!("-XX:+UseCompactObjectHeaders -jar {}", release.shim()),
    )
    .unwrap();
    assert!(stage_forge_shim(dir.path(), &release).is_err());
    fs::write(args.with_file_name(release.shim()), "from private library").unwrap();
    stage_forge_shim(dir.path(), &release).unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join(release.shim())).unwrap(),
        "from private library"
    );
}

#[test]
fn mapped_loopback_listener_has_the_same_ownership_rules() {
    use std::{net::TcpListener, os::fd::OwnedFd, process::Command};
    let Ok(game) = TcpListener::bind(("::ffff:127.0.0.1", 0)) else {
        return;
    };
    let port = game.local_addr().unwrap().port();
    let mut child = Command::new("/bin/sleep")
        .arg("5")
        .stdin(OwnedFd::from(game))
        .spawn()
        .unwrap();
    let result = owned_game_port(child.id());
    let _ = child.kill();
    child.wait().unwrap();
    assert_eq!(result.unwrap(), port);
}
