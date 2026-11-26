use super::*;
use sha2::{Digest, Sha256};
use std::os::unix::fs::symlink;
#[test]
fn migrate_resumes_between_renames_and_preserves_index_and_seed_inodes() {
    let t = tempfile::tempdir().unwrap();
    let lab = t.path().join("bridge-validation");
    directory(&lab).unwrap();
    let src = t.path().join("work");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("m.jar"), b"abc").unwrap();
    let seed = lab.join("seeds/fabric/1.20.1/0.1/libraries");
    fs::create_dir_all(seed.parent().unwrap()).unwrap();
    seed_cache::materialize_libraries(&src, &lab.join("library-cache"), &seed).unwrap();
    let index = library_index::LibraryIndex::open(&lab).unwrap();
    index.reconcile(&lab).unwrap();
    let before = index.stats().unwrap();
    let db_inode = fs::metadata(lab.join("library-index/index.sqlite3"))
        .unwrap()
        .ino();
    let global = t.path().join(ROOT);
    directory(&global).unwrap();
    fs::rename(lab.join("library-cache"), global.join("library-cache")).unwrap();
    let (_guard, g) = locked(t.path()).unwrap();
    assert_eq!(g, global);
    assert_eq!(
        fs::metadata(global.join("library-index/index.sqlite3"))
            .unwrap()
            .ino(),
        db_inode
    );
    let index = library_index::LibraryIndex::open(&g).unwrap();
    assert_eq!(before, index.stats().unwrap());
    let cas = g
        .join("library-cache")
        .join(format!("{:x}", Sha256::digest(b"abc")));
    assert_eq!(
        fs::metadata(&cas).unwrap().ino(),
        fs::metadata(seed.join("m.jar")).unwrap().ino()
    );
    assert_eq!(index.clear().unwrap(), (1, 3));
    assert!(!cas.exists());
    assert_eq!(fs::read(seed.join("m.jar")).unwrap(), b"abc");
    assert_eq!(index.stats().unwrap().reference_count, 0);
}
#[test]
fn migration_conflicts_and_redirects_fail_before_moves() {
    let t = tempfile::tempdir().unwrap();
    let lab = t.path().join("bridge-validation");
    let global = t.path().join(ROOT);
    for p in [
        &lab,
        &global,
        &lab.join("library-cache"),
        &lab.join("library-index"),
        &global.join("library-index"),
    ] {
        directory(p).unwrap();
    }
    fs::write(lab.join("library-cache/probe"), b"old").unwrap();
    assert!(locked(t.path()).is_err());
    fs::remove_dir(global.join("library-index")).unwrap();
    symlink(&lab, global.join("library-cache")).unwrap();
    assert!(locked(t.path()).is_err());
    assert_eq!(fs::read(lab.join("library-cache/probe")).unwrap(), b"old");
    assert!(lab.join("library-index").is_dir());
}
#[test]
fn install_import_checks_authority_and_delivery_is_private() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let src = root.join("input");
    let dest = root.join("restored");
    fs::write(&src, b"input").unwrap();
    let weak = format!("{:x}", sha1::Sha1::digest(b"input"));
    let key = format!("{:x}", Sha256::digest(b"input"));
    assert!(store_verified(root, &src, "sha1", &"0".repeat(40)).is_err());
    assert_eq!(fs::read_dir(object_dir(root)).unwrap().count(), 0);
    store_verified(root, &src, "sha256", &key).unwrap();
    fs::write(&src, b"change").unwrap();
    assert_eq!(copy_sha1(root, &weak, 5, &dest).unwrap(), Some(5));
    fs::write(&dest, b"other").unwrap();
    assert_eq!(fs::read(object_dir(root).join(&key)).unwrap(), b"input");
    assert!(copy_sha256(root, &key, None, &dest).is_err());
    let lock = locked(root).unwrap();
    // Once server-foundation/library-cache is initialized, concurrent instance
    // installs must be able to read and store verified objects while bridge
    // validation holds `seed.lock` (no WouldBlock contention).
    let concurrent_src = root.join("concurrent");
    fs::write(&concurrent_src, b"concurrent").unwrap();
    let concurrent_key = format!("{:x}", Sha256::digest(b"concurrent"));
    let concurrent_dest = root.join("concurrent-out");
    store_verified(root, &concurrent_src, "sha256", &concurrent_key).unwrap();
    assert_eq!(
        copy_sha256(root, &concurrent_key, Some(10), &concurrent_dest).unwrap(),
        Some(10)
    );
    assert_eq!(fs::read(&concurrent_dest).unwrap(), b"concurrent");
    // Mismatched digest still fails closed even while seed.lock is held.
    assert_eq!(
        store_verified(root, &src, "sha256", &key)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    drop(lock);
}

#[test]
fn format_bytes_produces_human_readable_units() {
    assert_eq!(format_bytes(0), "0 B");
    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(1536), "1.5 KB");
    assert_eq!(format_bytes(50 * 1024 * 1024), "50.00 MB");
    assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
}
