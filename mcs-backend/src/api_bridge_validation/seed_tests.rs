use super::*;
fn target(mc: &str, v: &str) -> Target {
    Target {
        loader: "neoforge".into(),
        mc_version: mc.into(),
        loader_version: v.into(),
    }
}

#[test]
fn immutable_exact_coordinates_enforce_min_version_and_calendar_zero_patch() {
    let modern = Release::exact(&target("1.20.4", "20.4.237")).unwrap();
    assert!(modern
        .url()
        .ends_with("/neoforge/20.4.237/neoforge-20.4.237-installer.jar"));
    let new = Release::exact(&target("26.1", "26.1.0.19-beta")).unwrap();
    assert!(new
        .url()
        .ends_with("/neoforge/26.1.0.19-beta/neoforge-26.1.0.19-beta-installer.jar"));
    let legacy_neo = Release::exact(&target("1.20.1", "47.1.106")).unwrap();
    assert!(legacy_neo
        .url()
        .ends_with("/forge/1.20.1-47.1.106/forge-1.20.1-47.1.106-installer.jar"));
    for (mc, v) in [
        ("1.19.4", "45.4.0"),
        ("26.1.1", "26.1.0.19-beta"),
        ("26.1", "26.1.0.19-beta+snapshot-1"),
        ("1.20.4", "20.4../foo"),
        ("../26.1", "26.1.0.19-beta"),
    ] {
        assert!(Release::exact(&target(mc, v)).is_err(), "{mc}/{v}");
    }
}
#[test]
fn writer_lock_serializes_migration_and_rejects_redirects() {
    let tmp = tempfile::tempdir().unwrap();
    let lab = tmp.path();
    fs::set_permissions(lab, fs::Permissions::from_mode(0o775)).unwrap();
    let lock = writer_lock(lab).unwrap();
    assert_eq!(
        fs::metadata(lab).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(
        writer_lock(lab).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(lock);
    drop(writer_lock(lab).unwrap());
    let path = lab.join("seed.lock");
    let original = lab.join("old.lock");
    fs::rename(&path, &original).unwrap();
    symlink(&original, &path).unwrap();
    assert!(writer_lock(lab).is_err());
    fs::remove_file(&path).unwrap();
    fs::hard_link(&original, &path).unwrap();
    assert!(writer_lock(lab).is_err());
}

#[test]
fn admin_seed_preparation_is_safe_and_idempotent() {
    use std::os::unix::fs::MetadataExt;
    let tmp = tempfile::tempdir().unwrap();
    let t = target("26.1", "26.1.0.19-beta");
    let seed = tmp
        .path()
        .join("bridge-validation/seeds/neoforge/26.1/26.1.0.19-beta");
    let args = crate::bridge::manual_validation::launch_argfile(
        &t.loader,
        &t.mc_version,
        &t.loader_version,
    )
    .unwrap();
    let check = || existing(&seed, &args);
    assert!(!check().unwrap());
    fs::create_dir_all(&seed).unwrap();
    let path = seed.join("eula.txt");
    assert!(check().unwrap_err().to_string().contains("incomplete"));
    assert!(!path.exists());
    let argfile = seed.join(&args);
    fs::create_dir_all(argfile.parent().unwrap()).unwrap();
    fs::write(argfile, "@args").unwrap();
    fs::write(seed.join("java"), "operator-owned").unwrap();
    assert!(check().unwrap());
    assert_eq!(fs::read(&path).unwrap(), b"eula=true\n");
    fs::write(&path, "# existing\neula=true\n").unwrap();
    let inode = fs::metadata(&path).unwrap().ino();
    assert!(check().unwrap());
    assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
    assert_eq!(fs::read(&path).unwrap(), b"# existing\neula=true\n");
    fs::write(&path, "eula=false\n").unwrap();
    let outside = tmp.path().join("original");
    fs::hard_link(&path, &outside).unwrap();
    assert!(check().unwrap());
    assert_ne!(fs::metadata(&path).unwrap().ino(), inode);
    assert_eq!(fs::read(&path).unwrap(), b"eula=true\n");
    assert_eq!(fs::read(&outside).unwrap(), b"eula=false\n");
    fs::remove_file(&path).unwrap();
    symlink(&outside, &path).unwrap();
    assert!(check().is_err());
    assert!(path.is_symlink());
    assert_eq!(fs::read(&outside).unwrap(), b"eula=false\n");
    fs::remove_file(&outside).unwrap();
    assert!(check().is_err());
    fs::remove_file(&path).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(&path).unwrap();
    assert!(check().is_err());
}
#[tokio::test]
async fn cancelled_installer_cannot_leave_running_processor() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new("/bin/sh");
    cmd.args(["-c", "(sleep .7; touch leaked) & echo ready >started; wait"]);
    let root = tmp.path().to_owned();
    let running =
        tokio::spawn(
            async move { process::run(cmd, &root, Duration::from_secs(60), "test").await },
        );
    tokio::time::timeout(Duration::from_secs(3), async {
        while !tmp.path().join("started").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!tmp.path().join("leaked").exists());
}
#[tokio::test]
async fn observed_exact_seed_hit_skips_all_installation_phases() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ApplicationConfig::from_data_root(tmp.path()).unwrap();
    let t = target("26.1.2", "26.1.2.128");
    let seed = tmp
        .path()
        .join("bridge-validation/seeds/neoforge/26.1.2/26.1.2.128");
    let args = seed.join(
        crate::bridge::manual_validation::launch_argfile(
            &t.loader,
            &t.mc_version,
            &t.loader_version,
        )
        .unwrap(),
    );
    fs::create_dir_all(args.parent().unwrap()).unwrap();
    fs::write(args, b"private-argument-value").unwrap();
    fs::write(seed.join("java"), b"private-java").unwrap();
    let progress = Progress::default();
    provision(&cfg, &t, &progress).await.unwrap();
    let (_, _, stages) = progress.diagnostics();
    assert_eq!(stages.len(), 1);
    assert_eq!(stages[0].phase, "checking_seed");
    let messages = stages[0].lines.join("\n");
    for expected in [
        "26.1.2.128",
        "Exact shared seed reused",
        "No seed downloads",
    ] {
        assert!(messages.contains(expected));
    }
    assert!(!messages.contains(tmp.path().to_str().unwrap()));
    assert!(!messages.contains("private-"));
}

#[tokio::test]
async fn exact_hit_backfills_other_loaders_and_refreshes_its_own_references() {
    use sha1::{Digest, Sha1};
    use sha2::Sha256;
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ApplicationConfig::from_data_root(tmp.path()).unwrap();
    let lab = tmp.path().join("bridge-validation");
    let cache = lab.join("library-cache");
    fs::create_dir_all(&cache).unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
    // A pre-index deployment: two loader layouts with different filenames,
    // pointing to one immutable SHA-256 object. No database exists yet.
    let key = format!("{:x}", Sha256::digest(b"abc"));
    let object = cache.join(&key);
    fs::write(&object, b"abc").unwrap();
    fs::set_permissions(&object, fs::Permissions::from_mode(0o444)).unwrap();
    let fabric = lab.join("seeds/fabric/1.20.4/0.15.0/libraries");
    fs::create_dir_all(&fabric).unwrap();
    fs::hard_link(&object, fabric.join("fabric.jar")).unwrap();
    let t = target("26.1.2", "26.1.2.128");
    let seed = lab.join("seeds/neoforge/26.1.2/26.1.2.128");
    let args = seed.join(
        crate::bridge::manual_validation::launch_argfile(
            &t.loader,
            &t.mc_version,
            &t.loader_version,
        )
        .unwrap(),
    );
    fs::create_dir_all(args.parent().unwrap()).unwrap();
    fs::write(args, b"launch").unwrap();
    fs::write(seed.join("java"), b"java").unwrap();
    let neo = seed.join("libraries/renamed.jar");
    fs::hard_link(&object, &neo).unwrap();
    provision(&cfg, &t, &Progress::default()).await.unwrap();
    let index = LibraryIndex::open(&tmp.path().join("server-foundation")).unwrap();
    let stats = index.stats().unwrap();
    assert_eq!(
        (stats.object_count, stats.total_bytes, stats.reference_count),
        (1, 3, 2)
    );
    assert_eq!(
        index
            .lookup_sha1(&format!("{:x}", Sha1::digest(b"abc")), 3)
            .unwrap(),
        Some(key)
    );
    fs::remove_file(neo).unwrap();
    provision(&cfg, &t, &Progress::default()).await.unwrap();
    assert_eq!(index.stats().unwrap().reference_count, 1);
}

#[test]
fn unavailable_global_cache_uses_only_verified_private_publication_inputs() {
    use std::os::unix::fs::MetadataExt;
    let tmp = tempfile::tempdir().unwrap();
    let w = tmp.path().join("work");
    fs::create_dir_all(w.join("libraries")).unwrap();
    let src = w.join("libraries/good.jar");
    fs::write(&src, b"installer output").unwrap();
    let publish = tmp.path().join("publish");
    fs::create_dir(&publish).unwrap();
    let other = tmp.path().join("unrelated");
    fs::create_dir(&other).unwrap();
    let cache = tmp.path().join("library-cache");
    symlink(&other, &cache).unwrap();
    let (stats, shared) = publish_libraries(&w, &cache, &publish).unwrap();
    assert!(!shared);
    assert_eq!(stats.created, 1);
    let output = publish.join("libraries/good.jar");
    let meta = fs::metadata(&output).unwrap();
    assert_eq!(meta.mode() & 0o777, 0o444);
    assert_ne!(meta.ino(), fs::metadata(&src).unwrap().ino());
    assert_eq!(fs::read(output).unwrap(), b"installer output");
    assert_eq!(fs::read_dir(other).unwrap().count(), 0);
    assert_eq!(fs::read_dir(publish).unwrap().count(), 1);
}

/// Isolated smoke, never uses an instance or deploys. Set SEED_TEST_JAVA_ROOT
/// to a canonical managed JVM directory to reuse it; otherwise exercises the
/// official Adoptium fallback. All downloaded content is in the temporary root.
#[tokio::test]
#[ignore = "explicit official network/installer smoke (Java 25, up to 20 minutes)"]
async fn official_26_exact_install_and_reuse() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = ApplicationConfig::from_data_root(tmp.path()).unwrap();
    if let Some(root) = std::env::var_os("SEED_TEST_JAVA_ROOT") {
        cfg.java_roots = vec![PathBuf::from(root)];
    }
    let t = target("26.1.2", "26.1.2.128");
    tokio::time::timeout(
        Duration::from_secs(1200),
        provision(&cfg, &t, &Progress::default()),
    )
    .await
    .unwrap()
    .unwrap();
    provision(&cfg, &t, &Progress::default()).await.unwrap();
    let seed = tmp
        .path()
        .join("bridge-validation/seeds/neoforge/26.1.2/26.1.2.128");
    assert!(seed
        .join(
            crate::bridge::manual_validation::launch_argfile(
                &t.loader,
                &t.mc_version,
                &t.loader_version
            )
            .unwrap()
        )
        .is_file());
    assert!(!seed.join("run.sh").exists());
    assert!(!seed.join("installer.jar").exists());
}
