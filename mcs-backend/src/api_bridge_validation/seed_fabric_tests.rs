use super::*;
fn target(mc: &str, loader: &str) -> Target {
    Target {
        loader: "fabric".into(),
        mc_version: mc.into(),
        loader_version: loader.into(),
    }
}
#[test]
fn canonical_only() {
    for (mc, loader) in [
        ("26.1.2", "0.19.3"),
        ("1.20", "0.14.21"),
        ("1.20.1", "0.18.3"),
        ("1.20.2", "0.14.21"),
        ("1.21.11", "0.20.1"),
        ("26.3", "0.10.7"),
        ("1.20.4", "0.18.3"),
        ("26.3", "1.99.0-beta.1+build.42"),
    ] {
        assert!(validate(&target(mc, loader)).is_ok(), "{mc}/{loader}");
    }
    for (mc, loader) in [
        ("26", "0.10.7"),
        ("1", "0.10.7"),
        ("1.20/../x", "0.19.3"),
        ("26.1.02", "0.19.3"),
        ("26.1", "latest"),
        ("26.1", "0.19.3-"),
        ("26.1", "0.19.3\n-cp"),
        ("1.16.5", "0.19.3"),
        ("1.19.4", "0.14.21"),
    ] {
        assert!(validate(&target(mc, loader)).is_err(), "{mc}/{loader}");
    }
    assert!(validate(&target("1.16.5", "0.10.7"))
        .unwrap_err()
        .to_string()
        .contains("1.20"));
}
#[test]
fn forge_bytes_satisfy_fabric_digest_without_sharing_a_writable_inode() {
    use sha2::{Digest, Sha256};
    use std::{fs, os::unix::fs::MetadataExt};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let forge = root.join("forge-installer/libraries");
    fs::create_dir_all(&forge).unwrap();
    fs::write(forge.join("shared-input.jar"), b"jar").unwrap();
    let cache = root.join("library-cache");
    let layout = root.join("forge-published");
    super::super::super::seed_cache::materialize_libraries(&forge, &cache, &layout).unwrap();
    let sha = format!("{:x}", Sha256::digest(b"jar"));
    let dest = root.join("fabric-staged");
    let mut stats = Stats::default();
    assert_eq!(
        by_sha256(&cache, &sha, Some(3), 3, &dest, &mut stats).unwrap(),
        Some(3)
    );
    assert_eq!((stats.hits, stats.hit_bytes), (1, 3));
    assert_ne!(
        fs::metadata(&dest).unwrap().ino(),
        fs::metadata(cache.join(&sha)).unwrap().ino()
    );
    fs::write(dest, b"new").unwrap();
    assert_eq!(fs::read(layout.join("shared-input.jar")).unwrap(), b"jar");
    let rejected = root.join("mismatch");
    assert_eq!(
        by_sha256(&cache, &sha, Some(4), 4, &rejected, &mut stats).unwrap(),
        None
    );
    assert!(!rejected.exists());
}

fn profile() -> Profile {
    serde_json::from_value(serde_json::json!({"id":"fabric-loader-0.19.3-26.1.2","inheritsFrom":"26.1.2","mainClass":MAIN,"libraries":[{"name":"net.fabricmc:fabric-loader:0.19.3","url":MAVEN}],"arguments":{"game":[],"jvm":[]}})).unwrap()
}
#[test]
fn exact_profile_and_allowlisted_inputs() {
    let t = target("26.1.2", "0.19.3");
    assert!(profile().check(&t).is_ok());
    let mut historic = profile();
    historic.main_class = HISTORIC_MAIN.into();
    assert!(historic.check(&t).is_ok());
    for bad in [
        "net.fabricmc:fabric-loader:0.19.2",
        "net.fabricmc/../unsafe:fabric-loader:0.19.3",
        "net.fabricmc:fabric-loader:0.19.3\n-jar",
    ] {
        let mut p = profile();
        p.libraries[0].name = bad.into();
        assert!(p.check(&t).is_err());
    }
    let mut p = profile();
    p.libraries[0].url = "https://attacker.invalid/".into();
    assert!(p.check(&t).is_err());
    let mut p = profile();
    p.arguments.jvm.push("-javaagent:unexpected".into());
    assert!(p.check(&t).is_err());
    let mut p = profile();
    p.main_class = "Installer".into();
    assert!(p.check(&t).is_err());
    let mut p = profile();
    p.inherits_from = "26.3".into();
    assert!(p.check(&t).is_err());
    assert_eq!(
        coordinate("net.fabricmc:sponge-mixin:0.17.3+mixin.0.8.7").unwrap(),
        "net/fabricmc/sponge-mixin/0.17.3+mixin.0.8.7/sponge-mixin-0.17.3+mixin.0.8.7.jar"
    );
}
