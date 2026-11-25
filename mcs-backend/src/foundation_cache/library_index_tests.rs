use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

fn object(cache: &Path, bytes: &[u8]) -> (String, PathBuf) {
    let hash = format!("{:x}", Sha256::digest(bytes));
    let path = cache.join(&hash);
    fs::write(&path, bytes).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    (hash, path)
}
#[test]
fn backfill_replays_after_restart_and_repairs_without_mutating_seed_inodes() {
    let tmp = tempfile::tempdir().unwrap();
    let lab = tmp.path();
    fs::set_permissions(lab, fs::Permissions::from_mode(0o700)).unwrap();
    let cache = lab.join("library-cache");
    fs::DirBuilder::new().mode(0o700).create(&cache).unwrap();
    let (key, cas) = object(&cache, b"one");
    let a = lab.join("seeds/forge/1.20.1/47.0/libraries");
    let b = lab.join("seeds/fabric/1.20.1/0.18/libraries");
    for dir in [&a, &b] {
        fs::create_dir_all(dir).unwrap();
        fs::hard_link(&cas, dir.join("x.jar")).unwrap();
    }
    symlink(&a, b.join("loop")).unwrap();
    fs::write(b.join("copy.jar"), b"one").unwrap();
    let index = LibraryIndex::open(lab).unwrap();
    assert_eq!(index.stats().unwrap().object_count, 0); // no poll-time scan
    index.reconcile(lab).unwrap();
    let index = LibraryIndex::open(lab).unwrap();
    index.reconcile(lab).unwrap();
    index
        .record_seed(lab, "forge", "1.20.1", "47.0", &a)
        .unwrap();
    let stats = index.stats().unwrap();
    assert_eq!(
        (stats.object_count, stats.total_bytes, stats.reference_count),
        (1, 3, 3)
    );
    let sha1 = format!("{:x}", Sha1::digest(b"one"));
    assert_eq!(index.lookup_sha1(&sha1, 3).unwrap(), Some(key.clone()));
    index.hit(&key).unwrap();
    // Replace just the address with bad, same-length, read-only bytes.
    fs::remove_file(&cas).unwrap();
    fs::write(&cas, b"bad").unwrap();
    fs::set_permissions(&cas, fs::Permissions::from_mode(0o444)).unwrap();
    index.invalidate(&key).unwrap();
    assert!(!cas.exists());
    assert_eq!(index.stats().unwrap().reference_count, 0);
    assert_eq!(fs::read(a.join("x.jar")).unwrap(), b"one");
    object(&cache, b"one");
    index.reconcile(lab).unwrap();
    assert_eq!(index.stats().unwrap().object_count, 1);
    assert_eq!(index.stats().unwrap().reference_count, 1); // only the legacy copy matches
    fs::remove_file(cas).unwrap();
    index.reconcile(lab).unwrap();
    assert_eq!(index.stats().unwrap().object_count, 0);
}
#[test]
fn redirected_objects_are_not_read_or_modified() {
    let tmp = tempfile::tempdir().unwrap();
    let lab = tmp.path();
    fs::set_permissions(lab, fs::Permissions::from_mode(0o700)).unwrap();
    let cache = lab.join("library-cache");
    fs::DirBuilder::new().mode(0o700).create(&cache).unwrap();
    let secret = lab.join("other");
    fs::write(&secret, b"untouched").unwrap();
    symlink(&secret, cache.join("a".repeat(64))).unwrap();
    let index = LibraryIndex::open(lab).unwrap();
    index.reconcile(lab).unwrap();
    assert_eq!(fs::read(&secret).unwrap(), b"untouched");
    assert_eq!(index.stats().unwrap().object_count, 0);
    assert!(index.invalidate("../other").is_err());
}
#[test]
fn newly_published_objects_do_not_require_a_backfill() {
    let tmp = tempfile::tempdir().unwrap();
    let lab = tmp.path();
    fs::set_permissions(lab, fs::Permissions::from_mode(0o700)).unwrap();
    let src = lab.join("work");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a.jar"), b"ok").unwrap();
    let libs = lab.join("seeds/forge/1.20.1/47.0/libraries");
    fs::create_dir_all(libs.parent().unwrap()).unwrap();
    super::super::seed_cache::materialize_libraries(&src, &lab.join("library-cache"), &libs)
        .unwrap();
    let index = LibraryIndex::open(lab).unwrap();
    index
        .record_seed(lab, "forge", "1.20.1", "47.0", &libs)
        .unwrap();
    let stats = index.stats().unwrap();
    assert_eq!(
        (stats.object_count, stats.total_bytes, stats.reference_count),
        (1, 2, 1)
    );
}
