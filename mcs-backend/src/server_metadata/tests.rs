//! Independent acceptance tests for `server_metadata` (no Web, tasks, cache, JVM, or instances).

use super::config::UpstreamEndpoints;
use super::prism::ArchiveLimits;
use super::*;
use axum::{
    extract::{Path as AxumPath, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
    Router,
};
use flate2::write::GzEncoder;
use flate2::Compression;
use serde_json::json;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn sha1_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha1::digest(bytes))
}

struct MockUpstream {
    prism_sha: Mutex<String>,
    prism_etag: Mutex<String>,
    tarball_bytes: Mutex<Vec<u8>>,
    tarball_hits: AtomicUsize,
    fabric_installers: Mutex<Vec<serde_json::Value>>,
    fabric_mc_hits: AtomicUsize,
    mojang_detail_hits: AtomicUsize,
    mojang_details: HashMap<String, Vec<u8>>,
    mojang_manifest: Vec<u8>,
    installer_sha256: HashMap<String, String>,
}

fn build_prism_tarball(entries: &[(&str, Vec<u8>)], include_symlink: bool) -> Vec<u8> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    {
        let mut builder = tar::Builder::new(&mut gz);
        if include_symlink {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            builder
                .append_link(&mut header, "meta-launcher-abc/evil-link", "/etc/passwd")
                .unwrap();
        }
        for (path, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, path, data.as_slice()).unwrap();
        }
        builder.finish().unwrap();
    }
    gz.finish().unwrap()
}

/// Build a valid, intentionally OUT-OF-ORDER Prism meta-launcher tar.gz fixture.
fn make_valid_prism_tar(corrupt_forge_sha: bool) -> Vec<u8> {
    let mc_1201 = serde_json::to_vec(&json!({
        "formatVersion": 1,
        "uid": UID_MINECRAFT,
        "version": "1.20.1",
        "type": "release",
        "releaseTime": "2023-06-12T13:25:51+00:00",
        "compatibleJavaMajors": [17, 21],
        "mainJar": { "url": "https://example.invalid/client.jar" }
    }))
    .unwrap();
    let mc_1211 = serde_json::to_vec(&json!({
        "formatVersion": 1,
        "uid": UID_MINECRAFT,
        "version": "1.21.1",
        "type": "release",
        "releaseTime": "2024-08-08T12:24:45+00:00",
        "compatibleJavaMajors": [21]
    }))
    .unwrap();
    let mc_snap = serde_json::to_vec(&json!({
        "formatVersion": 1,
        "uid": UID_MINECRAFT,
        "version": "24w14a",
        "type": "snapshot",
        "releaseTime": "2024-04-03T15:00:00+00:00"
    }))
    .unwrap();

    let forge_4730 = serde_json::to_vec(&json!({
        "formatVersion": 1,
        "uid": UID_FORGE,
        "version": "47.3.0",
        "type": "release",
        "releaseTime": "2024-07-01T10:00:00+00:00",
        "requires": [{"uid": UID_MINECRAFT, "equals": "1.20.1"}],
        "mavenFiles": [{
            "name": "net.minecraftforge:forge:1.20.1-47.3.0:installer",
            "downloads": {
                "artifact": {
                    "path": "net/minecraftforge/forge/1.20.1-47.3.0/forge-1.20.1-47.3.0-installer.jar",
                    "url": "https://maven.minecraftforge.net/net/minecraftforge/forge/1.20.1-47.3.0/forge-1.20.1-47.3.0-installer.jar",
                    "sha1": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "size": 12345
                }
            }
        }],
        "libraries": [{
            "name": "org.lwjgl:lwjgl:3.3.1"
        }]
    }))
    .unwrap();

    let neo_2111 = serde_json::to_vec(&json!({
        "formatVersion": 1,
        "uid": UID_NEOFORGE,
        "version": "21.1.1",
        "releaseTime": "2024-08-09T10:00:00+00:00",
        "requires": [{"uid": UID_MINECRAFT, "equals": "1.21.1"}],
        "mavenFiles": [{
            "name": "net.neoforged:neoforge:21.1.1:installer",
            "url": "https://maven.neoforged.net/releases"
        }]
    }))
    .unwrap();

    let neo_471106 = serde_json::to_vec(&json!({
        "formatVersion": 1,
        "uid": UID_NEOFORGE,
        "version": "47.1.106",
        "releaseTime": "2024-06-20T10:00:00+00:00",
        "requires": [{"uid": UID_MINECRAFT, "equals": "1.20.1"}],
        "mavenFiles": [{
            "name": "net.neoforged:forge:1.20.1-47.1.106:installer",
            "url": "https://maven.neoforged.net/releases"
        }]
    }))
    .unwrap();

    let fab_01610 = serde_json::to_vec(&json!({
        "formatVersion": 1,
        "uid": UID_FABRIC_LOADER,
        "version": "0.16.10",
        "releaseTime": "2025-01-15T12:00:00+00:00",
        "requires": [{"uid": UID_FABRIC_INTERMEDIARY}]
    }))
    .unwrap();

    let inter_1201 = serde_json::to_vec(&json!({
        "formatVersion": 1,
        "uid": UID_FABRIC_INTERMEDIARY,
        "version": "1.20.1",
        "releaseTime": "2023-06-12T13:30:00+00:00",
        "requires": [{"uid": UID_MINECRAFT, "equals": "1.20.1"}]
    }))
    .unwrap();

    let mc_idx = serde_json::to_vec(&json!({
        "formatVersion": 1,
        "uid": UID_MINECRAFT,
        "versions": [
            {"version": "1.20.1", "sha256": sha256_hex(&mc_1201), "type": "release", "releaseTime": "2023-06-12T13:25:51+00:00"},
            {"version": "1.21.1", "sha256": sha256_hex(&mc_1211), "type": "release", "releaseTime": "2024-08-08T12:24:45+00:00"},
            {"version": "24w14a", "sha256": sha256_hex(&mc_snap), "type": "snapshot", "releaseTime": "2024-04-03T15:00:00+00:00"}
        ]
    }))
    .unwrap();

    let forge_sha = if corrupt_forge_sha {
        "0".repeat(64)
    } else {
        sha256_hex(&forge_4730)
    };
    let forge_idx = serde_json::to_vec(&json!({
        "formatVersion": 1,
        "uid": UID_FORGE,
        "versions": [
            {"version": "47.3.0", "sha256": forge_sha, "recommended": true, "releaseTime": "2024-07-01T10:00:00+00:00"}
        ]
    }))
    .unwrap();

    let neo_idx = serde_json::to_vec(&json!({
        "formatVersion": 1,
        "uid": UID_NEOFORGE,
        "versions": [
            {"version": "21.1.1", "sha256": sha256_hex(&neo_2111), "releaseTime": "2024-08-09T10:00:00+00:00"},
            {"version": "47.1.106", "sha256": sha256_hex(&neo_471106), "releaseTime": "2024-06-20T10:00:00+00:00"}
        ]
    }))
    .unwrap();

    let fab_idx = serde_json::to_vec(&json!({
        "formatVersion": 1,
        "uid": UID_FABRIC_LOADER,
        "versions": [
            {"version": "0.16.10", "sha256": sha256_hex(&fab_01610), "releaseTime": "2025-01-15T12:00:00+00:00"}
        ]
    }))
    .unwrap();

    let inter_idx = serde_json::to_vec(&json!({
        "formatVersion": 1,
        "uid": UID_FABRIC_INTERMEDIARY,
        "versions": [
            {"version": "1.20.1", "sha256": sha256_hex(&inter_1201), "releaseTime": "2023-06-12T13:30:00+00:00"}
        ]
    }))
    .unwrap();

    let root_idx = serde_json::to_vec(&json!({
        "formatVersion": 1,
        "packages": [
            {"uid": UID_MINECRAFT, "sha256": sha256_hex(&mc_idx)},
            {"uid": UID_FORGE, "sha256": sha256_hex(&forge_idx)},
            {"uid": UID_NEOFORGE, "sha256": sha256_hex(&neo_idx)},
            {"uid": UID_FABRIC_LOADER, "sha256": sha256_hex(&fab_idx)},
            {"uid": UID_FABRIC_INTERMEDIARY, "sha256": sha256_hex(&inter_idx)}
        ]
    }))
    .unwrap();

    // Intentionally place detail files BEFORE component index and root index!
    let entries = vec![
        ("repo-root/net.minecraftforge/47.3.0.json", forge_4730),
        ("repo-root/net.neoforged/21.1.1.json", neo_2111),
        ("repo-root/net.neoforged/47.1.106.json", neo_471106),
        ("repo-root/net.fabricmc.fabric-loader/0.16.10.json", fab_01610),
        ("repo-root/net.fabricmc.intermediary/1.20.1.json", inter_1201),
        ("repo-root/net.minecraft/1.20.1.json", mc_1201),
        ("repo-root/net.minecraft/1.21.1.json", mc_1211),
        ("repo-root/net.minecraft/24w14a.json", mc_snap),
        ("repo-root/net.minecraft/index.json", mc_idx),
        ("repo-root/net.minecraftforge/index.json", forge_idx),
        ("repo-root/net.neoforged/index.json", neo_idx),
        ("repo-root/net.fabricmc.fabric-loader/index.json", fab_idx),
        ("repo-root/net.fabricmc.intermediary/index.json", inter_idx),
        ("repo-root/index.json", root_idx),
    ];
    build_prism_tarball(&entries, false)
}

async fn start_mock_server() -> (String, Arc<MockUpstream>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let d_1201 = serde_json::to_vec(&json!({
        "id": "1.20.1",
        "javaVersion": { "majorVersion": 17 },
        "downloads": {
            "server": {
                "url": "https://piston-data.mojang.com/v1/objects/server-1201.jar",
                "sha1": "84194a2f286ef7c14ed7ce0090dba59902951553",
                "size": 47_791_053u64
            }
        }
    }))
    .unwrap();
    let d_1211 = serde_json::to_vec(&json!({
        "id": "1.21.1",
        "javaVersion": { "majorVersion": 21 },
        "downloads": {
            "server": {
                "url": "https://piston-data.mojang.com/v1/objects/server-1211.jar",
                "sha1": "59353fb40c36d304f2035d51e7d6e6baa98dc05c",
                "size": 51_000_000u64
            }
        }
    }))
    .unwrap();
    let d_snap = serde_json::to_vec(&json!({
        "id": "24w14a",
        "javaVersion": { "majorVersion": 21 },
        "downloads": {
            "server": {
                "url": "https://piston-data.mojang.com/v1/objects/server-snap.jar",
                "sha1": "1111111111111111111111111111111111111111",
                "size": 50_000_000u64
            }
        }
    }))
    .unwrap();

    let mojang_manifest = serde_json::to_vec(&json!({
        "versions": [
            {
                "id": "1.20.1",
                "type": "release",
                "url": format!("{base}/mojang/1.20.1.json"),
                "time": "2024-01-01T00:00:00+00:00",
                "releaseTime": "2023-06-12T13:25:51+00:00",
                "sha1": sha1_hex(&d_1201)
            },
            {
                "id": "1.21.1",
                "type": "release",
                "url": format!("{base}/mojang/1.21.1.json"),
                "time": "2024-09-01T00:00:00+00:00",
                "releaseTime": "2024-08-08T12:24:45+00:00",
                "sha1": sha1_hex(&d_1211)
            },
            {
                "id": "24w14a",
                "type": "snapshot",
                "url": format!("{base}/mojang/24w14a.json"),
                "time": "2024-04-04T00:00:00+00:00",
                "releaseTime": "2024-04-03T15:00:00+00:00",
                "sha1": sha1_hex(&d_snap)
            }
        ]
    }))
    .unwrap();

    let mut mojang_details = HashMap::new();
    mojang_details.insert("1.20.1.json".into(), d_1201);
    mojang_details.insert("1.21.1.json".into(), d_1211);
    mojang_details.insert("24w14a.json".into(), d_snap);

    let mut installer_sha256 = HashMap::new();
    installer_sha256.insert("1.0.1".into(), "a".repeat(64));
    installer_sha256.insert("1.0.3".into(), "b".repeat(64));

    let state = Arc::new(MockUpstream {
        prism_sha: Mutex::new("1111111111111111111111111111111111111111".into()),
        prism_etag: Mutex::new("\"etag-1\"".into()),
        tarball_bytes: Mutex::new(make_valid_prism_tar(false)),
        tarball_hits: AtomicUsize::new(0),
        fabric_installers: Mutex::new(vec![json!({
            "version": "1.0.1",
            "stable": true,
            "maven": "net.fabricmc:fabric-installer:1.0.1",
            "url": format!("{base}/fabric-maven/net/fabricmc/fabric-installer/1.0.1/fabric-installer-1.0.1.jar")
        })]),
        fabric_mc_hits: AtomicUsize::new(0),
        mojang_detail_hits: AtomicUsize::new(0),
        mojang_details,
        mojang_manifest,
        installer_sha256,
    });

    let app = Router::new()
        .route(
            "/commits/master",
            get(|State(s): State<Arc<MockUpstream>>, headers: HeaderMap| async move {
                let etag = s.prism_etag.lock().unwrap().clone();
                if headers
                    .get(header::IF_NONE_MATCH)
                    .and_then(|v| v.to_str().ok())
                    == Some(etag.as_str())
                {
                    return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response();
                }
                let sha = s.prism_sha.lock().unwrap().clone();
                (
                    StatusCode::OK,
                    [(header::ETAG, etag)],
                    axum::Json(json!({ "sha": sha })),
                )
                    .into_response()
            }),
        )
        .route(
            "/tar/:sha",
            get(|State(s): State<Arc<MockUpstream>>, headers: HeaderMap| async move {
                // Token MUST never be sent to tarball endpoint.
                assert!(headers.get(header::AUTHORIZATION).is_none());
                s.tarball_hits.fetch_add(1, Ordering::SeqCst);
                let bytes = s.tarball_bytes.lock().unwrap().clone();
                (StatusCode::OK, bytes).into_response()
            }),
        )
        .route(
            "/mojang/manifest.json",
            get(|State(s): State<Arc<MockUpstream>>| async move {
                (StatusCode::OK, s.mojang_manifest.clone()).into_response()
            }),
        )
        .route(
            "/mojang/:file",
            get(
                |State(s): State<Arc<MockUpstream>>, AxumPath(file): AxumPath<String>| async move {
                    s.mojang_detail_hits.fetch_add(1, Ordering::SeqCst);
                    match s.mojang_details.get(&file) {
                        Some(bytes) => (StatusCode::OK, bytes.clone()).into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                },
            ),
        )
        .route(
            "/fabric/versions/loader",
            get(|| async move {
                axum::Json(json!([
                    {
                        "version": "0.16.10",
                        "stable": true,
                        "maven": "net.fabricmc:fabric-loader:0.16.10"
                    },
                    {
                        "version": "0.16.11-beta.1",
                        "stable": false,
                        "maven": "net.fabricmc:fabric-loader:0.16.11-beta.1"
                    }
                ]))
            }),
        )
        .route(
            "/fabric/versions/installer",
            get(|State(s): State<Arc<MockUpstream>>| async move {
                let items = s.fabric_installers.lock().unwrap().clone();
                axum::Json(items)
            }),
        )
        .route(
            "/fabric/versions/loader/:mc",
            get(
                |State(s): State<Arc<MockUpstream>>, AxumPath(mc): AxumPath<String>| async move {
                    s.fabric_mc_hits.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    if mc == "1.20.1" || mc == "1.21.1" {
                        axum::Json(json!([
                            {"loader": {"version": "0.16.10", "stable": true}},
                            {"loader": {"version": "0.16.11-beta.1", "stable": false}}
                        ]))
                        .into_response()
                    } else {
                        axum::Json(json!([])).into_response()
                    }
                },
            ),
        )
        .route(
            "/fabric-maven/net/fabricmc/fabric-installer/:ver/:file",
            get(
                |State(s): State<Arc<MockUpstream>>,
                 AxumPath((ver, file)): AxumPath<(String, String)>| async move {
                    if file.ends_with(".sha256") {
                        if let Some(hex) = s.installer_sha256.get(&ver) {
                            return (StatusCode::OK, hex.clone()).into_response();
                        }
                    }
                    StatusCode::NOT_FOUND.into_response()
                },
            ),
        )
        .with_state(state.clone());

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    (base, state)
}

async fn wait_run(svc: &ServerMetadataService, run_id: &str) -> SyncRunRecord {
    for _ in 0..200 {
        if let Some(run) = svc.get_run(run_id).unwrap() {
            if !matches!(run.status.as_str(), "running" | "cancelling") {
                return run;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("sync run {run_id} did not finish in time");
}

#[test]
fn rfc3339_utc_parsing_and_formatting_roundtrip() {
    let ts = parse_rfc3339_utc_secs("2023-06-12T13:25:51+00:00").unwrap();
    assert_eq!(format_utc_rfc3339(ts), "2023-06-12T13:25:51Z");
    let offset = parse_rfc3339_utc_secs("2023-06-12T15:25:51+02:00").unwrap();
    assert_eq!(ts, offset);
    let frac = parse_rfc3339_utc_secs("2023-06-12T13:25:51.999Z").unwrap();
    assert_eq!(ts, frac);
    assert!(parse_rfc3339_utc_secs("2023-06-12").is_none());
    assert!(parse_rfc3339_utc_secs("not-a-date").is_none());
}

#[tokio::test]
async fn full_sync_304_installer_update_paths_and_singleflight() {
    let tmp = tempfile::tempdir().unwrap();
    let (base, mock) = start_mock_server().await;
    let endpoints = UpstreamEndpoints {
        prism_commits_url: format!("{base}/commits/master"),
        prism_tarball_base_url: format!("{base}/tar"),
        mojang_manifest_url: format!("{base}/mojang/manifest.json"),
        fabric_meta_base_url: format!("{base}/fabric"),
        fabric_maven_base_url: format!("{base}/fabric-maven"),
        forge_maven_base_url: "https://maven.minecraftforge.net".into(),
        neoforge_maven_base_url: "https://maven.neoforged.net/releases".into(),
        user_agent: "mcs-test/0.1".into(),
        request_timeout: Duration::from_secs(10),
        github_token: Some("ghp_secret_must_never_leak".into()),
    };

    let svc = ServerMetadataService::open_for_test(
        tmp.path(),
        endpoints.clone(),
        ArchiveLimits::default(),
    )
    .unwrap();

    // 1. Initial full sync (with out-of-order tar entries).
    let (run1_id, joined) = svc.start_sync("test").unwrap();
    assert!(!joined);
    let run1 = wait_run(&svc, &run1_id).await;
    assert_eq!(run1.status, "succeeded", "run1 error: {:?}", run1.error);
    let gen1 = run1.published_generation_id.unwrap();
    assert_eq!(mock.tarball_hits.load(Ordering::SeqCst), 1);
    // Plan A: only 2 release details fetched eagerly; snapshot 24w14a stays pending.
    assert_eq!(mock.mojang_detail_hits.load(Ordering::SeqCst), 2);

    let (snap_detail, _) = svc.store().get_mc_detail(gen1, "24w14a").unwrap().unwrap();
    assert_eq!(snap_detail.detail_status, "pending");

    // Verify exact Forge/NeoForge installer paths from Design 1 table!
    let forge = svc
        .store()
        .find_release(gen1, UID_FORGE, "47.3.0")
        .unwrap()
        .unwrap();
    let forge_assets = svc.store().release_assets(forge.id).unwrap();
    assert_eq!(
        forge_assets[0].maven_path.as_deref(),
        Some("net/minecraftforge/forge/1.20.1-47.3.0/forge-1.20.1-47.3.0-installer.jar")
    );
    // Prism client libraries (lwjgl) must NOT be imported as server assets.
    assert_eq!(forge_assets.len(), 1);

    let neo21 = svc
        .store()
        .find_release(gen1, UID_NEOFORGE, "21.1.1")
        .unwrap()
        .unwrap();
    assert_eq!(
        svc.store().release_assets(neo21.id).unwrap()[0]
            .maven_path
            .as_deref(),
        Some("net/neoforged/neoforge/21.1.1/neoforge-21.1.1-installer.jar")
    );

    let neo47 = svc
        .store()
        .find_release(gen1, UID_NEOFORGE, "47.1.106")
        .unwrap()
        .unwrap();
    assert_eq!(
        svc.store().release_assets(neo47.id).unwrap()[0]
            .maven_path
            .as_deref(),
        Some("net/neoforged/forge/1.20.1-47.1.106/forge-1.20.1-47.1.106-installer.jar")
    );

    // Verify Mojang 1.20.1 server.jar size & sha1.
    let (mc_detail, mc_asset) = svc.store().get_mc_detail(gen1, "1.20.1").unwrap().unwrap();
    assert_eq!(mc_detail.java_major, Some(17));
    assert_eq!(mc_asset.as_ref().unwrap().size_bytes, Some(47_791_053));
    assert_eq!(
        mc_asset.as_ref().unwrap().hash_value.as_deref(),
        Some("84194a2f286ef7c14ed7ce0090dba59902951553")
    );

    // 2. Second sync: Prism returns 304 and nothing changed -> no tarball download, same generation!
    let (run2_id, _) = svc.start_sync("test-304").unwrap();
    let run2 = wait_run(&svc, &run2_id).await;
    assert_eq!(run2.status, "succeeded");
    assert!(run2.prism_not_modified);
    assert_eq!(run2.published_generation_id, Some(gen1));
    assert_eq!(mock.tarball_hits.load(Ordering::SeqCst), 1);
    assert_eq!(mock.mojang_detail_hits.load(Ordering::SeqCst), 2);

    // 3. Third sync: Prism still 304, but Fabric installer adds 1.0.3 -> new generation WITHOUT downloading tar!
    mock.fabric_installers.lock().unwrap().push(json!({
        "version": "1.0.3",
        "stable": true,
        "maven": "net.fabricmc:fabric-installer:1.0.3",
        "url": format!("{base}/fabric-maven/net/fabricmc/fabric-installer/1.0.3/fabric-installer-1.0.3.jar")
    }));
    let (run3_id, _) = svc.start_sync("test-installer-bump").unwrap();
    let run3 = wait_run(&svc, &run3_id).await;
    assert_eq!(run3.status, "succeeded");
    assert!(run3.prism_not_modified);
    let gen2 = run3.published_generation_id.unwrap();
    assert!(gen2 > gen1);
    assert_eq!(mock.tarball_hits.load(Ordering::SeqCst), 1);
    let inst = svc
        .store()
        .find_release(gen2, UID_FABRIC_INSTALLER, "1.0.3")
        .unwrap()
        .unwrap();
    assert_eq!(
        svc.store().release_assets(inst.id).unwrap()[0]
            .hash_value
            .as_deref(),
        Some("b".repeat(64).as_str())
    );

    // 4. Concurrent on-demand Fabric /v2/versions/loader/1.20.1 -> SingleFlight (1 HTTP call), NO new generation!
    let mut handles = Vec::new();
    for _ in 0..8 {
        let s = svc.clone();
        handles.push(tokio::spawn(async move {
            s.get_or_fetch_fabric_mc_loaders("1.20.1").await.unwrap()
        }));
    }
    for h in handles {
        let ans = h.await.unwrap();
        assert_eq!(ans.status, "listed");
    }
    assert_eq!(mock.fabric_mc_hits.load(Ordering::SeqCst), 1);
    // Active generation MUST NOT have incremented from on-demand lookup.
    assert_eq!(svc.active_generation().unwrap().id, gen2);
    // Fabric Loader 0.16.10 exists exactly once even if queried for 1.21.1 too.
    let _ = svc.get_or_fetch_fabric_mc_loaders("1.21.1").await.unwrap();
    let all_loaders = svc
        .store()
        .list_releases_by_component(gen2, UID_FABRIC_LOADER)
        .unwrap();
    assert_eq!(
        all_loaders.iter().filter(|r| r.version == "0.16.10").count(),
        1
    );

    // 5. Integrity failure (corrupt SHA-256) must fail cleanly without damaging gen2!
    *mock.prism_sha.lock().unwrap() = "2222222222222222222222222222222222222222".into();
    *mock.prism_etag.lock().unwrap() = "\"etag-2\"".into();
    *mock.tarball_bytes.lock().unwrap() = make_valid_prism_tar(true);
    let (run4_id, _) = svc.start_sync("test-corrupt").unwrap();
    let run4 = wait_run(&svc, &run4_id).await;
    assert_eq!(run4.status, "failed");
    assert_eq!(svc.active_generation().unwrap().id, gen2);

    // 6. Symlink attack inside tar must be rejected without damaging gen2!
    *mock.prism_sha.lock().unwrap() = "3333333333333333333333333333333333333333".into();
    *mock.prism_etag.lock().unwrap() = "\"etag-3\"".into();
    *mock.tarball_bytes.lock().unwrap() = build_prism_tarball(&[], true);
    let (run5_id, _) = svc.start_sync("test-symlink").unwrap();
    let run5 = wait_run(&svc, &run5_id).await;
    assert_eq!(run5.status, "failed");
    assert_eq!(svc.active_generation().unwrap().id, gen2);

    // 7. Crash recovery: leftover staging generation is aborted on reopen while gen2 stays active.
    let orphan_staging = svc.store().create_staging_generation().unwrap();
    assert!(orphan_staging > gen2);
    let reopened = ServerMetadataService::open_for_test(
        tmp.path(),
        endpoints,
        ArchiveLimits::default(),
    )
    .unwrap();
    assert_eq!(reopened.active_generation().unwrap().id, gen2);
    assert!(matches!(
        reopened.open_generation(orphan_staging),
        Err(MetadataError::GenerationExpired(_))
    ));
}

/// Regression test for HTTP 504 deadlock when the first SingleFlight caller is cancelled
/// (e.g. browser AbortController on dropdown switch) while the upstream fetch is in flight.
#[tokio::test]
async fn singleflight_leader_cancellation_never_deadlocks_subsequent_callers() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let started = Arc::new(tokio::sync::Notify::new());
    let hits = Arc::new(AtomicUsize::new(0));

    let gate_srv = gate.clone();
    let started_srv = started.clone();
    let hits_srv = hits.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let app = Router::new().route(
        "/fabric-meta/versions/loader/:mc",
        get(move || {
            let gate_srv = gate_srv.clone();
            let started_srv = started_srv.clone();
            let hits_srv = hits_srv.clone();
            async move {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                started_srv.notify_one();
                gate_srv.notified().await;
                (
                    StatusCode::OK,
                    axum::Json(json!([{ "loader": { "version": "0.20.1" } }])),
                )
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let tmp = tempfile::tempdir().unwrap();
    let endpoints = UpstreamEndpoints {
        prism_commits_url: format!("{base}/commits/master"),
        prism_tarball_base_url: format!("{base}/tar"),
        mojang_manifest_url: format!("{base}/mojang/manifest.json"),
        fabric_meta_base_url: format!("{base}/fabric-meta"),
        fabric_maven_base_url: format!("{base}/fabric-maven"),
        forge_maven_base_url: format!("{base}/forge-maven"),
        neoforge_maven_base_url: format!("{base}/neoforge-maven"),
        user_agent: "mcs-test/1.0".into(),
        request_timeout: Duration::from_secs(10),
        github_token: None,
    };
    let svc = ServerMetadataService::open_for_test(tmp.path(), endpoints, ArchiveLimits::default())
        .unwrap();

    // 1. Start leader request and wait until upstream HTTP handler is actually executing.
    let s1 = svc.clone();
    let leader = tokio::spawn(async move { s1.get_or_fetch_fabric_mc_loaders("26.2").await });
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("upstream was not reached");

    // 2. Abort the leader caller mid-flight (simulating HTTP 499 / browser AbortController).
    leader.abort();
    let _ = leader.await;

    // 3. Release upstream response and ensure a second caller completes promptly without 504 hang.
    let s2 = svc.clone();
    let follower = tokio::spawn(async move { s2.get_or_fetch_fabric_mc_loaders("26.2").await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    gate.notify_waiters();

    let answer = tokio::time::timeout(Duration::from_secs(5), follower)
        .await
        .expect("subsequent caller deadlocked after leader cancellation")
        .unwrap()
        .unwrap();
    assert_eq!(answer.status, "listed");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    server.abort();
}
