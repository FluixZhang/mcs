//! Live NeoForge acceptance test. Uses an explicitly prepared server directory;
//! never downloads or alters another instance and always stops its own JVM.
use mcs_backend::{
    bridge::{
        artifact::{BridgeArtifactConfig, BridgeArtifactManager, BridgeCompatibility},
        BridgeConfig,
    },
    installer::{InstallReceipt, InstallResult, LaunchSpec},
    instance::{InstanceState, ModpackInstanceManager},
    modpack::ModLoaderType,
};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

macro_rules! ensure {
    ($condition:expr, $message:expr) => {
        if !$condition {
            return Err::<(), Box<dyn std::error::Error>>($message.into());
        }
    };
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 5 {
        return Err("usage: verify-bridge SERVER_DIR JAVA17 MANIFEST JAR (explicit test directory; EULA must already be accepted)".into());
    }
    let root = std::fs::canonicalize(&args[1])?;
    let java = std::fs::canonicalize(&args[2])?;
    let store_root = root
        .parent()
        .ok_or("test directory needs a parent")?
        .join("artifact-store");
    let artifacts = Arc::new(BridgeArtifactManager::new(BridgeArtifactConfig::new(
        &store_root,
    ))?);
    let manifest = artifacts.import(&args[3], &args[4])?;
    assert_eq!(manifest.mc_versions, ["1.20.4"]);
    let loader = manifest
        .loader_versions
        .first()
        .ok_or("missing loader version")?
        .clone();
    let unix = format!("libraries/net/neoforged/neoforge/{loader}/unix_args.txt");
    assert!(
        root.join(&unix).is_file(),
        "prepare an exact NeoForge server first"
    );
    let manager = ModpackInstanceManager::new_with_bridge_config(BridgeConfig {
        runtime_root: root.parent().unwrap().join("ipc"),
        ..Default::default()
    });
    let result = InstallResult {
        instance_id: "bridge-live-test".into(),
        launch_spec: LaunchSpec {
            working_dir: root.clone(),
            java_path: java.clone(),
            jvm_args: vec![
                "-Xms256M".into(),
                "-Xmx1024M".into(),
                format!("@{unix}"),
                "nogui".into(),
            ],
            env: HashMap::new(),
        },
        receipt: InstallReceipt {
            instance_id: "bridge-live-test".into(),
            mc_version: "1.20.4".into(),
            loader: Some(ModLoaderType::NeoForge),
            loader_version: Some(loader.clone()),
            server_jar_path: root.join("unused.jar"),
            installed_at: "integration-test".into(),
            modpack_origin: None,
        },
        warnings: vec![],
    };
    let id = result.instance_id.clone();
    manager
        .register_installed(&result, Some("Bridge acceptance"), root.clone())
        .await?;
    let mut opts = manager
        .get_instance(&id)
        .await
        .unwrap()
        .jvm_options
        .unwrap();
    opts.xms = "256M".into();
    opts.xmx = "1024M".into();
    manager.update_jvm_options(&id, opts, true).await?;
    let target = BridgeCompatibility {
        mc_version: "1.20.4".into(),
        loader: ModLoaderType::NeoForge,
        loader_version: loader,
        java_major: 17,
        protocol: 1,
    };
    let receipt = manager
        .install_bridge(
            &id,
            artifacts.clone(),
            &manifest.artifact_id,
            target.clone(),
        )
        .await?;
    assert_eq!(receipt.sha256, manifest.sha256);
    manager
        .install_bridge(
            &id,
            artifacts.clone(),
            &manifest.artifact_id,
            target.clone(),
        )
        .await?;
    println!("PASS artifact verified, exact compatible selection and idempotent injection");
    let pid = manager.start_instance(&id).await?;
    println!("Started owned JVM {pid}");
    let test = async {
        let deadline = Instant::now() + Duration::from_secs(150);
        loop {
            let meta = manager.get_instance(&id).await.ok_or("missing instance")?;
            if meta.state == InstanceState::Running && manager.bridge_telemetry(&id).await?.is_some_and(|s| !s.stale) {
                break;
            }
            if Instant::now() > deadline {
                return Err::<(), Box<dyn std::error::Error>>("bridge readiness timed out".into());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let telemetry = manager.bridge_telemetry(&id).await?.ok_or("no telemetry")?;
        ensure!(!telemetry.stale, "telemetry stale");
        ensure!(telemetry.data.get("mspt").is_some(), "MSPT missing");
        println!(
            "PASS negotiated readiness and telemetry: {}",
            telemetry.data
        );
        let sample_deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let sample = manager
                .bridge_telemetry(&id)
                .await?
                .ok_or("telemetry disappeared")?;
            if sample
                .data
                .get("sample_seconds")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
                >= 1.0
            {
                let tps = sample
                    .data
                    .get("tps")
                    .and_then(|v| v.as_f64())
                    .ok_or("missing sampled TPS")?;
                ensure!(
                    tps > 0.0 && tps <= 20.0 && !sample.stale,
                    "invalid TPS/stale sample"
                );
                ensure!(
                    sample
                        .data
                        .get("dimensions")
                        .and_then(|v| v.as_array())
                        .is_some_and(|v| !v.is_empty()),
                    "dimension snapshot missing"
                );
                println!(
                    "PASS measured tick window: TPS={tps:.2}, data={}",
                    sample.data
                );
                break;
            }
            ensure!(
                Instant::now() < sample_deadline,
                "measured telemetry timed out"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        ensure!(
            manager
                .install_bridge(&id, artifacts.clone(), &manifest.artifact_id, target)
                .await
                .is_err(),
            "running install allowed"
        );
        ensure!(
            manager.uninstall_bridge(&id).await.is_err(),
            "running uninstall allowed"
        );
        println!("PASS running installation/uninstallation rejected");
        let complete = manager.complete_command(&id, "execute in mine", 15).await?;
        ensure!(
            complete
                .suggestions
                .iter()
                .any(|s| s.text == "minecraft:overworld"),
            "dimension completion missing"
        );
        for suggestion in &complete.suggestions {
            ensure!(
                suggestion.start <= suggestion.end && suggestion.end <= 15,
                "invalid suggestion range"
            );
        }
        let root_complete = manager.complete_command(&id, "ti", 2).await?;
        ensure!(
            root_complete.suggestions.iter().any(|s| s.text == "time"),
            "root completion missing"
        );
        println!("PASS native Brigadier command and registered-dimension completion");
        let response = manager.bridge_command(&id, "time query daytime").await?;
        ensure!(response.success, "command failed");
        ensure!(!response.output.is_empty(), "native feedback not captured");
        let invalid = manager
            .bridge_command(&id, "mcs_nonexistent_command_xyz")
            .await?;
        ensure!(!invalid.success, "invalid command unexpectedly succeeded");
        let concurrent = tokio::join!(
            manager.bridge_command(&id, "list"),
            manager.complete_command(&id, "weather cl", 10)
        );
        ensure!(concurrent.0?.success, "concurrent command failed");
        ensure!(
            concurrent.1?.suggestions.iter().any(|s| s.text == "clear"),
            "concurrent completion failed"
        );
        println!("PASS native command feedback, error response and concurrent correlation");
        ensure!(
            manager.bridge_command(&id, "list\nstop").await.is_err(),
            "multiline command accepted"
        );
        println!("PASS multiline command injection rejected");
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    // Cleanup is outside the assertions so even a failed acceptance stops its JVM.
    let stopped = manager.stop_instance(&id).await;
    if let Err(error) = &stopped {
        eprintln!("STOP FAILED for owned JVM {pid}: {error}");
    }
    stopped?;
    test?;
    assert_eq!(
        manager.get_instance(&id).await.unwrap().state,
        InstanceState::Stopped
    );
    assert!(manager.uninstall_bridge(&id).await?);
    assert!(!root.join("mods/mcs-bridge-neoforge.jar").exists());
    println!("PASS graceful exit reaped, state Stopped, owned artifact uninstalled");
    // A fresh start must use a fresh run id and succeed after reinstallation.
    manager
        .install_bridge(
            &id,
            artifacts.clone(),
            &manifest.artifact_id,
            BridgeCompatibility {
                mc_version: "1.20.4".into(),
                loader: ModLoaderType::NeoForge,
                loader_version: manifest.loader_versions[0].clone(),
                java_major: 17,
                protocol: 1,
            },
        )
        .await?;
    manager.start_instance(&id).await?;
    let restart = async {
        let deadline = Instant::now() + Duration::from_secs(150);
        while !manager.bridge_telemetry(&id).await.ok().flatten().is_some_and(|s| !s.stale) {
            if Instant::now() > deadline {
                return Err("restart readiness timed out");
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok(())
    }
    .await;
    manager.stop_instance(&id).await?;
    restart?;
    manager.uninstall_bridge(&id).await?;
    println!("PASS restart with new negotiated bridge session; all acceptance checks passed");
    Ok(())
}
