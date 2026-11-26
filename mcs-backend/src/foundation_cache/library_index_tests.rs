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

#[test]
fn instance_refs_labels_and_full_search_work_across_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let data_root = tmp.path();
    let lab = data_root.join("bridge-validation");
    let global = data_root.join("server-foundation");
    let instances = data_root.join("instances");
    for d in [&lab, &global, &global.join("library-cache"), &instances] {
        fs::create_dir_all(d).unwrap();
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let vanilla_bytes = b"vanilla server jar fixture bytes";
    let fabric_bytes = b"fabric installer fixture";
    let (v_key, _) = object(&global.join("library-cache"), vanilla_bytes);
    let (f_key, _) = object(&global.join("library-cache"), fabric_bytes);
    let v_sha1 = format!("{:x}", Sha1::digest(vanilla_bytes));
    let f_sha1 = format!("{:x}", Sha1::digest(fabric_bytes));

    let index = LibraryIndex::open(&global).unwrap();
    let cache_dir = open_directory_nofollow(&global.join("library-cache")).unwrap();
    index
        .imported_labeled(
            &cache_dir,
            &[
                (
                    v_key.as_str(),
                    v_sha1.as_str(),
                    false,
                    Some("vanilla/1.21.1/server.jar"),
                ),
                (
                    f_key.as_str(),
                    f_sha1.as_str(),
                    false,
                    Some("fabric/installer/fabric-installer-1.0.1.jar"),
                ),
            ],
        )
        .unwrap();

    // Create an instance using the vanilla server.jar
    let inst_dir = instances.join("my-vanilla-srv");
    fs::create_dir_all(&inst_dir).unwrap();
    fs::write(inst_dir.join("server.jar"), vanilla_bytes).unwrap();

    // Reconcile discovers the instance reference automatically
    index.reconcile_with_instances(&lab, Some(&instances)).unwrap();
    assert_eq!(index.stats().unwrap().reference_count, 1);

    // Search for "vanilla" across the whole index
    let res = index.browse(0, 50, Some("vanilla")).unwrap();
    assert_eq!(res["object_count"], 2);
    assert_eq!(res["matched_count"], 1);
    assert_eq!(res["entries"].as_array().unwrap().len(), 1);
    assert_eq!(res["entries"][0]["sha256"], v_key);
    assert_eq!(res["entries"][0]["reference_count"], 1);
    assert_eq!(res["entries"][0]["example_path"], "vanilla/1.21.1/server.jar");

    // Search for "fabric-installer"
    let res_f = index.browse(0, 50, Some("fabric-installer")).unwrap();
    assert_eq!(res_f["matched_count"], 1);
    assert_eq!(res_f["entries"][0]["sha256"], f_key);
    assert_eq!(res_f["entries"][0]["reference_count"], 0);
    assert_eq!(
        res_f["entries"][0]["example_path"],
        "fabric/installer/fabric-installer-1.0.1.jar"
    );

    // Second instance referencing the same vanilla jar increments reference_count to 2
    let inst2_dir = instances.join("second-srv");
    fs::create_dir_all(&inst2_dir).unwrap();
    fs::write(inst2_dir.join("server.jar"), vanilla_bytes).unwrap();
    index
        .record_instance("second-srv", &inst2_dir, Some("1.21.1"))
        .unwrap();
    assert_eq!(index.stats().unwrap().reference_count, 2);

    // Removing one instance drops reference_count back to 1 while preserving label
    assert_eq!(index.remove_instance_refs("my-vanilla-srv").unwrap(), 1);
    let res_after = index.browse(0, 50, Some("1.21.1")).unwrap();
    assert_eq!(res_after["entries"][0]["reference_count"], 1);
    assert_eq!(
        res_after["entries"][0]["example_path"],
        "vanilla/1.21.1/server.jar"
    );
}

#[test]
fn migrates_v1_index_to_v2_and_preserves_seed_labels_after_cleanup() {
    let tmp = tempfile::tempdir().unwrap();
    let lab = tmp.path();
    fs::set_permissions(lab, fs::Permissions::from_mode(0o700)).unwrap();
    let cache = lab.join("library-cache");
    fs::DirBuilder::new().mode(0o700).create(&cache).unwrap();
    let idx_dir = lab.join("library-index");
    fs::DirBuilder::new().mode(0o700).create(&idx_dir).unwrap();
    let (key, cas) = object(&cache, b"lib-bytes");
    let sha1 = format!("{:x}", Sha1::digest(b"lib-bytes"));
    let m = fs::metadata(&cas).unwrap();

    // Manually create a v1 database
    {
        let con = Connection::open(idx_dir.join("index.sqlite3")).unwrap();
        con.execute_batch(
            "CREATE TABLE objects(sha256 TEXT PRIMARY KEY,size INTEGER NOT NULL,sha1 TEXT NOT NULL,
             dev INTEGER NOT NULL,ino INTEGER NOT NULL,ctime INTEGER NOT NULL,ns INTEGER NOT NULL,first_seen_at INTEGER NOT NULL,first_hit INTEGER,last_hit INTEGER);
             CREATE TABLE seed_refs(loader TEXT,mc TEXT,build TEXT,path TEXT,sha256 TEXT NOT NULL REFERENCES objects ON DELETE CASCADE,dev INTEGER,ino INTEGER,ctime INTEGER,ns INTEGER,PRIMARY KEY(loader,mc,build,path));
             CREATE TABLE totals(id INTEGER PRIMARY KEY,objects INTEGER,bytes INTEGER,refs INTEGER,indexed_at_ms INTEGER);
             INSERT INTO totals VALUES(1,1,9,1,1000);
             CREATE TRIGGER ri AFTER INSERT ON seed_refs BEGIN UPDATE totals SET refs=refs+1; END;
             CREATE TRIGGER rd AFTER DELETE ON seed_refs BEGIN UPDATE totals SET refs=refs-1; END;
             PRAGMA user_version=1;",
        )
        .unwrap();
        con.execute(
            "INSERT INTO objects VALUES(?,?,?,?,?,?,?,1,NULL,NULL)",
            params![key, 9u64, sha1, m.dev() as i64, m.ino() as i64, m.ctime(), m.ctime_nsec()],
        )
        .unwrap();
        con.execute(
            "INSERT INTO seed_refs VALUES('fabric','1.20.1','0.16','com/example/lib.jar',?,?,?,?,?)",
            params![key, m.dev() as i64, m.ino() as i64, m.ctime(), m.ctime_nsec()],
        )
        .unwrap();
    }

    // Open triggers v1 -> v2 migration and backfills label
    let index = LibraryIndex::open(lab).unwrap();
    assert_eq!(index.clear_all_seed_refs().unwrap(), 1);
    let page = index.browse(0, 50, Some("example/lib")).unwrap();
    assert_eq!(page["matched_count"], 1);
    assert_eq!(page["entries"][0]["reference_count"], 0);
    assert_eq!(page["entries"][0]["example_path"], "com/example/lib.jar");
}
