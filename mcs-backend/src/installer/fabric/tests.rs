use super::*;
use crate::{
    config::{ConfigStore, ConfigValue, ConfigurableComponent, InMemoryConfigStore},
    fetcher::{ArtifactFetcherConfigDef, UnifiedArtifactFetcher},
    installer::LoaderInstaller,
};
use axum::{
    http::{StatusCode, Uri},
    routing::get,
    Router,
};
use std::{
    os::unix::fs::PermissionsExt,
    sync::atomic::{AtomicUsize, Ordering},
};

const FULL_INSTALL_REASON: &str = "Fabric loader 0.12 or higher is required for unattended server installs. Please use a newer fabric loader version, or the full installer.";

/// Explicit opt-in: downloads official inputs into disposable tempdirs and runs
/// the installer only. Never accepts the EULA or starts the generated server.
#[tokio::test]
#[ignore = "network-backed Fabric installer smoke; requires Java and official endpoints"]
async fn official_26_3_fabric_0_10_7_install_only() {
    let root = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();
    let config = Arc::new(InMemoryConfigStore::new());
    let fetcher =
        UnifiedArtifactFetcher::new(config, None).with_foundation_data_root(root.path().to_owned());
    let launch = LoaderInstaller::ensure_loader_dependencies(
        staging.path(),
        "26.3",
        "fabric-0.10.7",
        Path::new("java"),
        &fetcher,
        Arc::new(|_, _, msg| eprintln!("{msg}")),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        launch.jvm_args_suffix,
        ["-jar", "fabric-server-launch.jar", "nogui"]
    );
    let jar = std::fs::File::open(staging.path().join("fabric-server-launch.jar")).unwrap();
    let mut zip = zip::ZipArchive::new(jar).unwrap();
    assert!(zip.by_name("fabric-server-launch.properties").is_ok());
    assert!(zip.by_name("META-INF/MANIFEST.MF").is_ok());
    assert!(staging.path().join("server.jar").is_file());
    assert!(!staging.path().join("eula.txt").exists());
}

#[test]
fn only_the_known_http_reasons_trigger_fallback() {
    for (status, body, expected) in [(400, FULL_INSTALL_REASON, true), (404, FULL_INSTALL_REASON, false),
        (400, "Fabric loader 9.42 or higher is required for unattended server installs. Use the full installer.", true),
        (400, "Fabric loader is invalid. Use the full installer.", false),
        (400, "Unable to find valid version for loader_version", false), (403, "forbidden", false), (400, "", false)] {
        assert_eq!(requires_full_installer(&FetcherError::HttpStatusError {status, body: body.into(), url: "url".into()}), expected);
    }
}

#[tokio::test]
async fn legacy_fabric_installer_verified_and_reused_across_staging_directories() {
    const BYTES: &str = "fixture installer";
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let route = Router::new().fallback(get(move |uri: Uri| {
        let count = count.clone();
        async move {
            let url = uri.path();
            match url {
                // Exercise the transport, not an inferred version threshold.
                "/versions/loader/1.16.5/0.11.7/1.0.1/server/jar" => {
                    (StatusCode::BAD_REQUEST, FULL_INSTALL_REASON.into())
                }
                "/net/fabricmc/fabric-installer/1.0.1/fabric-installer-1.0.1.jar.sha256" => {
                    (StatusCode::OK, format!("{:x}", Sha256::digest(BYTES)))
                }
                "/net/fabricmc/fabric-installer/1.0.1/fabric-installer-1.0.1.jar" => {
                    count.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, BYTES.into())
                }
                _ => (StatusCode::NOT_FOUND, String::new()),
            }
        }
    }));
    let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", sock.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(sock, route).await.unwrap() });
    let root = tempfile::tempdir().unwrap();
    let config = Arc::new(InMemoryConfigStore::new());
    config
        .register_schema("fetcher", ArtifactFetcherConfigDef.config_schema())
        .await
        .unwrap();
    for key in ["fabric_meta_base_url", "fabric_maven_base_url"] {
        config
            .set("fetcher", key, ConfigValue::String(url.clone()))
            .await
            .unwrap();
    }
    let fetcher = UnifiedArtifactFetcher::new(config.clone(), None)
        .with_foundation_data_root(root.path().to_owned());
    let java = root.path().join("java");
    std::fs::write(
        &java,
        r#"#!/bin/sh
set -eu
test ! -e libraries/existing
mkdir -p libraries/generated
printf fixture > libraries/generated/lib.jar
test "$1" = -jar
test "$(cat "$2")" = 'fixture installer'
shift 2
test "$*" = 'server -dir . -mcversion 1.16.5 -loader 0.11.7'
printf launcher > fabric-server-launch.jar
"#,
    )
    .unwrap();
    std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o700)).unwrap();
    for _ in 0..2 {
        let staging = tempfile::tempdir().unwrap();
        std::fs::write(staging.path().join("server.jar"), b"game").unwrap();
        std::fs::create_dir(staging.path().join("libraries")).unwrap();
        std::fs::write(staging.path().join("libraries/existing"), b"preserve").unwrap();
        let launch = LoaderInstaller::ensure_loader_dependencies_with_config(
            staging.path(),
            "1.16.5",
            "fabric-0.11.7",
            &java,
            &fetcher,
            Arc::new(|_, _, _| ()),
            None,
            Some(config.as_ref()),
        )
        .await
        .unwrap();
        assert_eq!(
            launch.jvm_args_suffix,
            ["-jar", "fabric-server-launch.jar", "nogui"]
        );
        assert_eq!(
            std::fs::read(staging.path().join("libraries/existing")).unwrap(),
            b"preserve"
        );
        assert_eq!(
            std::fs::read(staging.path().join("libraries/generated/lib.jar")).unwrap(),
            b"fixture"
        );
        assert_eq!(
            staging.path().read_dir().unwrap().count(),
            3,
            "installer and partial transfers must be private"
        );
    }
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn fabric_library_publish_refuses_conflicting_pack_files_and_redirects() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("input");
    let dest = root.path().join("pack");
    let outside = root.path().join("outside");
    for dir in [&src, &dest, &outside] {
        std::fs::create_dir(dir).unwrap();
    }
    std::fs::write(src.join("jar"), b"official").unwrap();
    std::fs::write(dest.join("jar"), b"pack").unwrap();
    assert!(publish_libraries(src.clone(), dest.clone()).await.is_err());
    assert_eq!(std::fs::read(dest.join("jar")).unwrap(), b"pack");
    std::fs::rename(&dest, root.path().join("old")).unwrap();
    std::os::unix::fs::symlink(&outside, &dest).unwrap();
    assert!(publish_libraries(src, dest).await.is_err());
    assert_eq!(outside.read_dir().unwrap().count(), 0);
}

#[tokio::test]
async fn failed_or_incomplete_installer_never_publishes_a_launcher() {
    let staging = tempfile::tempdir().unwrap();
    let tools = tempfile::tempdir().unwrap();
    let java = tools.path().join("java");
    let fetcher = crate::fetcher::MockModpackFetcher::new();
    let url = "https://unit.test/net/fabricmc/fabric-installer/1/fabric-installer-1.jar";
    fetcher.register_artifact(url, b"installer".to_vec()).await;
    fetcher
        .register_artifact(
            &format!("{url}.sha256"),
            format!("{:x}", Sha256::digest(b"installer")).into_bytes(),
        )
        .await;
    for script in ["echo partial > fabric-server-launch.jar; exit 1", "exit 0"] {
        std::fs::write(&java, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o700)).unwrap();
        let err = install(
            staging.path(),
            "game",
            "loader",
            "1",
            &java,
            &fetcher,
            "https://unit.test".into(),
            Duration::from_secs(5),
            Arc::new(|_, _, _| ()),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, InstallerError::ExecutionFailed(_)));
        assert_eq!(staging.path().read_dir().unwrap().count(), 0);
    }
}

#[tokio::test]
async fn fabric_checksum_failure_precedes_execution() {
    let staging = tempfile::tempdir().unwrap();
    let fetcher = crate::fetcher::MockModpackFetcher::new();
    fetcher
        .register_artifact(
            "https://unit.test/net/fabricmc/fabric-installer/1/fabric-installer-1.jar",
            b"dummy".to_vec(),
        )
        .await;
    for hash in ["not-a-digest".into(), "1".repeat(64)] {
        fetcher
            .register_artifact(
                "https://unit.test/net/fabricmc/fabric-installer/1/fabric-installer-1.jar.sha256",
                hash.as_bytes().to_vec(),
            )
            .await;
        let error = install(
            staging.path(),
            "game",
            "loader",
            "1",
            Path::new("must-not-execute"),
            &fetcher,
            "https://unit.test".into(),
            Duration::from_secs(1),
            Arc::new(|_, _, _| ()),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                error,
                InstallerError::ChecksumMismatch { .. } | InstallerError::ExecutionFailed(_)
            ),
            "{error}"
        );
        assert_eq!(staging.path().read_dir().unwrap().count(), 0);
    }
}
