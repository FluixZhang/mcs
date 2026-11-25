//! Comprehensive tests for Design 2 version classification, Fabric 120-hour cutoff,
//! pagination, Java resolution, Bridge validation raw access, and Fabric installer ordering.

use super::*;
use crate::server_metadata::{
    parse_rfc3339_utc_secs,
    store::{StagedAsset, StagedMcDetail, StagedRelease},
    RequirementRecord, ServerMetadataService, SyncRunRecord, PROVIDER_FABRIC,
    QUERY_FABRIC_MC_LOADERS, UID_FABRIC_INSTALLER, UID_FABRIC_LOADER, UID_FORGE, UID_MINECRAFT,
    UID_NEOFORGE,
};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::json;
use tower::ServiceExt;

fn seed_catalog(data_root: &std::path::Path) -> (std::sync::Arc<ServerMetadataService>, i64) {
    let meta = ServerMetadataService::open(data_root, None, None).unwrap();
    let store = meta.store();
    let gen = store.create_staging_generation().unwrap();

    // MC 1.20.1 released 2023-06-01T12:00:00Z
    // Cutoff = 2023-06-06T12:00:00Z
    let mc_t = parse_rfc3339_utc_secs("2023-06-01T12:00:00Z").unwrap();
    let before_1s = mc_t + FABRIC_DELAY_SECS - 1;
    let exact_cutoff = mc_t + FABRIC_DELAY_SECS;
    let after_1s = mc_t + FABRIC_DELAY_SECS + 1;
    let after_2d = mc_t + FABRIC_DELAY_SECS + 2 * 86_400;

    let releases = vec![
        StagedRelease {
            component_uid: UID_MINECRAFT.into(),
            version: "1.20.1".into(),
            raw_type: Some("release".into()),
            official_stable: None,
            recommended: None,
            release_time_raw: Some("2023-06-01T12:00:00Z".into()),
            release_time_utc: Some(mc_t),
            sources_json: "[\"prism\",\"mojang\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![],
            assets: vec![],
        },
        StagedRelease {
            component_uid: UID_MINECRAFT.into(),
            version: "1.20.1-rc1".into(),
            raw_type: Some("snapshot".into()),
            official_stable: None,
            recommended: None,
            release_time_raw: Some("2023-05-30T12:00:00Z".into()),
            release_time_utc: Some(mc_t - 2 * 86_400),
            sources_json: "[\"mojang\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![],
            assets: vec![],
        },
        StagedRelease {
            component_uid: UID_MINECRAFT.into(),
            version: "1.12.2".into(),
            raw_type: Some("release".into()),
            official_stable: None,
            recommended: None,
            release_time_raw: None, // Intentionally missing releaseTime to test 422
            release_time_utc: None,
            sources_json: "[\"mojang\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![],
            assets: vec![],
        },
        StagedRelease {
            component_uid: UID_FORGE.into(),
            version: "47.3.0".into(),
            raw_type: None,
            official_stable: None,
            recommended: Some(true),
            release_time_raw: Some("2024-07-01T00:00:00Z".into()),
            release_time_utc: parse_rfc3339_utc_secs("2024-07-01T00:00:00Z"),
            sources_json: "[\"prism\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![RequirementRecord {
                ordinal: 0,
                target_uid: UID_MINECRAFT.into(),
                constraint_kind: "equals".into(),
                target_version: Some("1.20.1".into()),
                evidence: None,
            }],
            assets: vec![StagedAsset {
                purpose: "installer".into(),
                group_id: Some("net.minecraftforge".into()),
                artifact_id: Some("forge".into()),
                version: Some("1.20.1-47.3.0".into()),
                classifier: Some("installer".into()),
                maven_path: Some(
                    "net/minecraftforge/forge/1.20.1-47.3.0/forge-1.20.1-47.3.0-installer.jar"
                        .into(),
                ),
                url: Some("https://maven.minecraftforge.net/net/minecraftforge/forge/1.20.1-47.3.0/forge-1.20.1-47.3.0-installer.jar".into()),
                hash_algo: Some("sha1".into()),
                hash_value: Some("a".repeat(40)),
                size_bytes: Some(1000),
                source_name: "prism".into(),
            }],
        },
        StagedRelease {
            component_uid: UID_NEOFORGE.into(),
            version: "47.1.106".into(),
            raw_type: None,
            official_stable: None,
            recommended: None,
            release_time_raw: Some("2024-06-01T00:00:00Z".into()),
            release_time_utc: parse_rfc3339_utc_secs("2024-06-01T00:00:00Z"),
            sources_json: "[\"prism\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![RequirementRecord {
                ordinal: 0,
                target_uid: UID_MINECRAFT.into(),
                constraint_kind: "equals".into(),
                target_version: Some("1.20.1".into()),
                evidence: None,
            }],
            assets: vec![StagedAsset {
                purpose: "installer".into(),
                group_id: Some("net.neoforged".into()),
                artifact_id: Some("forge".into()),
                version: Some("1.20.1-47.1.106".into()),
                classifier: Some("installer".into()),
                maven_path: Some(
                    "net/neoforged/forge/1.20.1-47.1.106/forge-1.20.1-47.1.106-installer.jar".into(),
                ),
                url: Some("https://maven.neoforged.net/releases/net/neoforged/forge/1.20.1-47.1.106/forge-1.20.1-47.1.106-installer.jar".into()),
                hash_algo: None,
                hash_value: None,
                size_bytes: None,
                source_name: "prism".into(),
            }],
        },
        // NeoForge for 1.21.1 must NOT appear when querying 1.20.1!
        StagedRelease {
            component_uid: UID_NEOFORGE.into(),
            version: "21.1.1".into(),
            raw_type: None,
            official_stable: None,
            recommended: None,
            release_time_raw: Some("2024-08-09T00:00:00Z".into()),
            release_time_utc: parse_rfc3339_utc_secs("2024-08-09T00:00:00Z"),
            sources_json: "[\"prism\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![RequirementRecord {
                ordinal: 0,
                target_uid: UID_MINECRAFT.into(),
                constraint_kind: "equals".into(),
                target_version: Some("1.21.1".into()),
                evidence: None,
            }],
            assets: vec![],
        },
        // Forge with `suggests` only (NOT `equals`) must NOT match 1.20.1!
        StagedRelease {
            component_uid: UID_FORGE.into(),
            version: "47.0.1".into(),
            raw_type: None,
            official_stable: None,
            recommended: None,
            release_time_raw: Some("2023-06-10T00:00:00Z".into()),
            release_time_utc: parse_rfc3339_utc_secs("2023-06-10T00:00:00Z"),
            sources_json: "[\"prism\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![RequirementRecord {
                ordinal: 0,
                target_uid: UID_MINECRAFT.into(),
                constraint_kind: "suggests".into(),
                target_version: Some("1.20.1".into()),
                evidence: None,
            }],
            assets: vec![],
        },
        // Fabric loaders around exact 120h cutoff
        StagedRelease {
            component_uid: UID_FABRIC_LOADER.into(),
            version: "0.14.20".into(),
            raw_type: Some("release".into()),
            official_stable: Some(true),
            recommended: None,
            release_time_raw: None,
            release_time_utc: Some(before_1s),
            sources_json: "[\"prism\",\"fabric_meta\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![],
            assets: vec![],
        },
        StagedRelease {
            component_uid: UID_FABRIC_LOADER.into(),
            version: "0.14.21".into(),
            raw_type: Some("release".into()),
            official_stable: Some(true),
            recommended: None,
            release_time_raw: None,
            release_time_utc: Some(exact_cutoff),
            sources_json: "[\"prism\",\"fabric_meta\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![],
            assets: vec![],
        },
        StagedRelease {
            component_uid: UID_FABRIC_LOADER.into(),
            version: "0.14.22".into(),
            raw_type: Some("release".into()),
            official_stable: Some(true),
            recommended: None,
            release_time_raw: None,
            release_time_utc: Some(after_1s),
            sources_json: "[\"prism\",\"fabric_meta\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![],
            assets: vec![],
        },
        // Historical standard Fabric Loader release: Fabric Meta marks ONLY the newest single
        // release as `stable: true` and marks older releases as `stable: false`!
        StagedRelease {
            component_uid: UID_FABRIC_LOADER.into(),
            version: "0.14.23".into(),
            raw_type: Some("preview".into()), // Even legacy rows written before sync fix must classify as Release!
            official_stable: Some(false),
            recommended: Some(false),
            release_time_raw: None,
            release_time_utc: Some(after_1s + 3600),
            sources_json: "[\"prism\",\"fabric_meta\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![],
            assets: vec![],
        },
        // Nonstandard historical +build Fabric Loader must be excluded when release_only=true.
        StagedRelease {
            component_uid: UID_FABRIC_LOADER.into(),
            version: "0.10.6+build.214".into(),
            raw_type: Some("release".into()),
            official_stable: Some(false),
            recommended: Some(false),
            release_time_raw: None,
            release_time_utc: Some(after_1s + 1800),
            sources_json: "[\"prism\",\"fabric_meta\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![],
            assets: vec![],
        },
        StagedRelease {
            component_uid: UID_FABRIC_LOADER.into(),
            version: "0.15.0-beta.1".into(),
            raw_type: Some("preview".into()),
            official_stable: Some(false),
            recommended: None,
            release_time_raw: None,
            release_time_utc: Some(after_2d),
            sources_json: "[\"prism\",\"fabric_meta\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![],
            assets: vec![],
        },
        StagedRelease {
            component_uid: UID_FABRIC_LOADER.into(),
            version: "0.16.99".into(),
            raw_type: Some("release".into()),
            official_stable: Some(true),
            recommended: None,
            release_time_raw: None,
            release_time_utc: None, // Missing time -> excluded & counted!
            sources_json: "[\"fabric_meta\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![],
            assets: vec![],
        },
        // Fabric installers: 1.9 (stable=false, historical release), 1.10 (stable=true, latest),
        // 1.11-beta.1 (prerelease excluded). Test numeric sort 1.10 > 1.9 and historical release support!
        StagedRelease {
            component_uid: UID_FABRIC_INSTALLER.into(),
            version: "1.9.0".into(),
            raw_type: None,
            official_stable: Some(false),
            recommended: None,
            release_time_raw: None,
            release_time_utc: None,
            sources_json: "[\"fabric_meta\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![],
            assets: vec![StagedAsset {
                purpose: "installer".into(),
                group_id: Some("net.fabricmc".into()),
                artifact_id: Some("fabric-installer".into()),
                version: Some("1.9.0".into()),
                classifier: None,
                maven_path: None,
                url: Some("https://maven.fabricmc.net/1.9.0.jar".into()),
                hash_algo: Some("sha256".into()),
                hash_value: Some("9".repeat(64)),
                size_bytes: None,
                source_name: "fabric_installer".into(),
            }],
        },
        StagedRelease {
            component_uid: UID_FABRIC_INSTALLER.into(),
            version: "1.10.0".into(),
            raw_type: Some("release".into()),
            official_stable: Some(true),
            recommended: None,
            release_time_raw: None,
            release_time_utc: None,
            sources_json: "[\"fabric_meta\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![],
            assets: vec![StagedAsset {
                purpose: "installer".into(),
                group_id: Some("net.fabricmc".into()),
                artifact_id: Some("fabric-installer".into()),
                version: Some("1.10.0".into()),
                classifier: None,
                maven_path: None,
                url: Some("https://maven.fabricmc.net/1.10.0.jar".into()),
                hash_algo: Some("sha256".into()),
                hash_value: Some("1".repeat(64)),
                size_bytes: None,
                source_name: "fabric_installer".into(),
            }],
        },
        StagedRelease {
            component_uid: UID_FABRIC_INSTALLER.into(),
            version: "1.11.0-beta.1".into(),
            raw_type: Some("preview".into()),
            official_stable: Some(false),
            recommended: None,
            release_time_raw: None,
            release_time_utc: None,
            sources_json: "[\"fabric_meta\"]".into(),
            conflicts_json: None,
            entry_key: None,
            requirements: vec![],
            assets: vec![StagedAsset {
                purpose: "installer".into(),
                group_id: Some("net.fabricmc".into()),
                artifact_id: Some("fabric-installer".into()),
                version: Some("1.11.0-beta.1".into()),
                classifier: None,
                maven_path: None,
                url: Some("https://maven.fabricmc.net/1.11.0-beta.1.jar".into()),
                hash_algo: None,
                hash_value: None,
                size_bytes: None,
                source_name: "fabric_installer".into(),
            }],
        },
    ];

    store.stage_releases(gen, &releases).unwrap();
    store
        .stage_mc_details(
            gen,
            &[
                StagedMcDetail {
                    mc_version: "1.20.1".into(),
                    mojang_detail_url: Some("https://piston-meta.mojang.com/1.20.1.json".into()),
                    mojang_detail_sha1: Some("b".repeat(40)),
                    detail_status: "ok".into(),
                    java_major: Some(17),
                    prism_java_majors_json: Some("[17]".into()),
                    server_asset: Some(StagedAsset {
                        purpose: "server_jar".into(),
                        group_id: Some("net.minecraft".into()),
                        artifact_id: Some("server".into()),
                        version: Some("1.20.1".into()),
                        classifier: None,
                        maven_path: None,
                        url: Some("https://piston-data.mojang.com/server.jar".into()),
                        hash_algo: Some("sha1".into()),
                        hash_value: Some("84194a2f286ef7c14ed7ce0090dba59902951553".into()),
                        size_bytes: Some(47_791_053),
                        source_name: "mojang".into(),
                    }),
                    missing_reason: None,
                    checked_at: Some(mc_t),
                },
                StagedMcDetail {
                    mc_version: "1.12.2".into(),
                    mojang_detail_url: Some("https://piston-meta.mojang.com/1.12.2.json".into()),
                    mojang_detail_sha1: Some("c".repeat(40)),
                    detail_status: "ok".into(),
                    java_major: None, // Verified detail genuinely missing javaVersion -> rule_fallback allowed!
                    prism_java_majors_json: None,
                    server_asset: None,
                    missing_reason: None,
                    checked_at: Some(mc_t),
                },
            ],
        )
        .unwrap();

    let now = crate::server_metadata::now_unix_secs();
    store
        .upsert_provider_answer(
            PROVIDER_FABRIC,
            QUERY_FABRIC_MC_LOADERS,
            "1.20.1",
            "listed",
            Some(&json!({"loaders": ["0.14.20", "0.14.21", "0.14.22", "0.14.23", "0.10.6+build.214", "0.15.0-beta.1", "0.16.99"]}).to_string()),
            Some("fp-1"),
            now,
            now + 3600,
            None,
            None,
        )
        .unwrap();

    let run = SyncRunRecord {
        run_id: "seed-run".into(),
        status: "succeeded".into(),
        stage: "complete".into(),
        trigger: "test".into(),
        started_at: now,
        finished_at: Some(now),
        bytes_read: 0,
        entries_read: 0,
        supplemental_fetched: 0,
        prism_not_modified: false,
        published_generation_id: Some(gen),
        error: None,
        summary_json: None,
    };
    store
        .commit_generation(gen, Some("sha1"), None, None, None, &[], &run)
        .unwrap();
    (meta, gen)
}

#[test]
fn classification_and_numeric_version_ordering() {
    let mc_rel = classify_release(UID_MINECRAFT, "26.1", Some("release"), None);
    assert!(mc_rel.is_release_only_eligible());
    let mc_snap = classify_release(UID_MINECRAFT, "24w14a", Some("snapshot"), None);
    assert!(!mc_snap.is_release_only_eligible());
    assert_eq!(mc_snap.channel, Channel::Preview);
    // Numeric-looking string without official release type cannot masquerade as release!
    let mc_unknown = classify_release(UID_MINECRAFT, "1.20.1", None, None);
    assert_eq!(mc_unknown.channel, Channel::Unknown);
    assert!(!mc_unknown.is_release_only_eligible());

    let forge_4seg = classify_release(UID_FORGE, "14.23.5.2860", None, None);
    assert!(forge_4seg.is_release_only_eligible());
    let neo_beta = classify_release(UID_NEOFORGE, "21.4.0-beta", None, None);
    assert_eq!(neo_beta.channel, Channel::Preview);
    assert!(!neo_beta.is_release_only_eligible());

    let fab_conflict = classify_release(UID_FABRIC_LOADER, "0.16.0-beta.1", None, Some(true));
    assert!(!fab_conflict.is_release_only_eligible());
    assert_eq!(fab_conflict.channel, Channel::Preview);

    // Fabric Meta sets `stable: false` on ALL historical releases (only the single newest is `true`).
    // Standard numeric Fabric Loader versions like 0.20.0 / 0.19.5 must still be Release!
    let fab_hist = classify_release(UID_FABRIC_LOADER, "0.20.0", Some("preview"), Some(false));
    assert_eq!(fab_hist.channel, Channel::Release);
    assert!(!fab_hist.nonstandard);
    assert!(fab_hist.is_release_only_eligible());

    let fab_latest = classify_release(UID_FABRIC_LOADER, "0.20.1", Some("release"), Some(true));
    assert_eq!(fab_latest.channel, Channel::Release);
    assert!(fab_latest.is_release_only_eligible());

    let fab_build = classify_release(UID_FABRIC_LOADER, "0.10.6+build.214", Some("release"), Some(false));
    assert!(fab_build.nonstandard);
    assert!(!fab_build.is_release_only_eligible());

    assert_eq!(
        compare_version_desc("1.10.0", "1.9.0"),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        compare_version_desc("47.10.0", "47.9.0"),
        std::cmp::Ordering::Less
    );
}

#[tokio::test]
async fn fabric_120h_boundary_forge_equals_bridge_isolation_and_http_contract() {
    let tmp = tempfile::tempdir().unwrap();
    let (meta, gen) = seed_catalog(tmp.path());
    let svc = ServerVersionCatalogService::new(meta);

    // 1. Minecraft list: release_only=true hides 1.20.1-rc1, false shows all 3.
    let mc_rel = svc.list_minecraft(true, Some(10), None).unwrap();
    assert_eq!(mc_rel.total, 2);
    assert_eq!(mc_rel.items[0].version, "1.20.1");
    assert_eq!(mc_rel.items[1].version, "1.12.2"); // NULLS LAST!
    let mc_all = svc.list_minecraft(false, Some(10), None).unwrap();
    assert_eq!(mc_all.total, 3);

    // 2. Forge & NeoForge strict `equals`: 47.3.0 & 47.1.106 match 1.20.1; 21.1.1 & suggests-only 47.0.1 do NOT!
    let forge_page = svc
        .list_loaders("1.20.1", Some("forge"), true, None, None)
        .await
        .unwrap();
    let forge_vers: Vec<&str> = forge_page.items.iter().map(|i| i.version.as_str()).collect();
    assert_eq!(forge_vers, vec!["47.3.0"]);
    assert!(forge_page.items[0].installable);

    let neo_page = svc
        .list_loaders("1.20.1", Some("neoforge"), true, None, None)
        .await
        .unwrap();
    let neo_vers: Vec<&str> = neo_page.items.iter().map(|i| i.version.as_str()).collect();
    assert_eq!(neo_vers, vec!["47.1.106"]);

    // 3. Fabric strict 120h cutoff:
    // - 0.14.20 (cutoff - 1s): excluded
    // - 0.14.21 (exact cutoff): excluded
    // - 0.14.22 (cutoff + 1s, official_stable=true): INCLUDED
    // - 0.14.23 (cutoff + 1h + 1s, official_stable=false historical release): INCLUDED
    // - 0.10.6+build.214 (nonstandard): excluded when release_only=true, INCLUDED when release_only=false
    // - 0.15.0-beta.1 (cutoff + 2d): excluded when release_only=true, INCLUDED when release_only=false
    // - 0.16.99 (missing time): excluded & counted in meta.excluded_missing_time_count
    let fab_rel = svc
        .list_loaders("1.20.1", Some("fabric"), true, None, None)
        .await
        .unwrap();
    let fab_rel_vers: Vec<&str> = fab_rel.items.iter().map(|i| i.version.as_str()).collect();
    assert_eq!(fab_rel_vers, vec!["0.14.23", "0.14.22"]);
    assert_eq!(fab_rel.meta.excluded_before_cutoff_count, 2);
    assert_eq!(fab_rel.meta.excluded_missing_time_count, 1);

    // Turning off release_only still enforces 120h cutoff!
    let fab_all = svc
        .list_loaders("1.20.1", Some("fabric"), false, None, None)
        .await
        .unwrap();
    let fab_all_vers: Vec<&str> = fab_all.items.iter().map(|i| i.version.as_str()).collect();
    assert_eq!(
        fab_all_vers,
        vec!["0.15.0-beta.1", "0.14.23", "0.10.6+build.214", "0.14.22"]
    );

    // 4. Bridge Validation loader reader MUST align strictly with application-layer rules
    // (120h cutoff + standard release_only, no nonstandard or pre-cutoff Fabric builds)!
    let bridge_builds = svc
        .list_loader_builds_for_validation("1.20.1", "fabric")
        .await
        .unwrap();
    assert_eq!(bridge_builds, vec!["0.14.23", "0.14.22"]);

    // Local zero-network target filter matches the exact same constraints.
    let kept = svc
        .filter_validation_targets(&[
            ("1.20.1".into(), "fabric".into(), "0.14.23".into()),
            ("1.20.1".into(), "fabric".into(), "0.14.22".into()),
            ("1.20.1".into(), "fabric".into(), "0.14.21".into()),
            ("1.20.1".into(), "fabric".into(), "0.10.6+build.214".into()),
            ("1.20.1".into(), "fabric".into(), "0.15.0-beta.1".into()),
            ("1.20.1".into(), "forge".into(), "47.3.0".into()),
            ("1.20.1".into(), "forge".into(), "47.0.1".into()),
            ("1.20.1".into(), "neoforge".into(), "47.1.106".into()),
            ("1.20.1".into(), "neoforge".into(), "21.1.1".into()),
        ])
        .unwrap();
    assert_eq!(
        kept,
        vec![true, true, false, false, false, true, false, true, false]
    );

    // 5. Fabric installer selection: numeric sort 1.10.0 before 1.9.0, excludes 1.11.0-beta.1.
    let installers = svc.select_fabric_installers(gen, None).unwrap();
    let inst_vers: Vec<&str> = installers.iter().map(|i| i.version.as_str()).collect();
    assert_eq!(inst_vers, vec!["1.10.0", "1.9.0"]);
    let pinned = svc.select_fabric_installers(gen, Some("1.9.0")).unwrap();
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].version, "1.9.0");

    // 6. Java resolution: 1.20.1 -> mojang 17; 1.12.2 (verified ok, no javaVersion) -> rule_fallback 8.
    let j1 = svc.resolve_java("1.20.1", None).await.unwrap();
    assert_eq!((j1.java_major, j1.source), (17, "mojang"));
    let j2 = svc.resolve_java("1.12.2", None).await.unwrap();
    assert_eq!((j2.java_major, j2.source), (8, "rule_fallback"));

    // 7. HTTP routes status codes: 400 missing mc, 404 unknown mc, 422 missing mc releaseTime.
    let router = api::routes(svc);
    let r_400 = router
        .clone()
        .oneshot(
            Request::get("/api/server-versions/loaders?loader=fabric")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_400.status(), StatusCode::BAD_REQUEST);

    let r_404 = router
        .clone()
        .oneshot(
            Request::get("/api/server-versions/loaders?mc=9.9.9&loader=fabric")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_404.status(), StatusCode::NOT_FOUND);

    let r_422 = router
        .clone()
        .oneshot(
            Request::get("/api/server-versions/loaders?mc=1.12.2&loader=fabric")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_422.status(), StatusCode::UNPROCESSABLE_ENTITY);
}
