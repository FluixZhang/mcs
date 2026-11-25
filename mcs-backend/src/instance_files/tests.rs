use super::*;
fn root() -> (tempfile::TempDir, Root) {
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir(t.path().join("config")).unwrap();
    let r = Root::new(File::open(t.path()).unwrap()).unwrap();
    (t, r)
}
#[test]
fn root_properties_has_a_narrow_readonly_view() {
    let (t, r) = root();
    let path = t.path().join("server.properties");
    let content = "\u{feff}server-port=25565\r\nrcon.password=fixture-only\r\n";
    std::fs::write(&path, content).unwrap();
    let (text, revision) = r.text("server.properties").unwrap();
    assert_eq!(text, content);
    assert_eq!(r.text("server.properties").unwrap().1, revision);
    for stopped in [false, true] {
        let entry = r.entry("server.properties", stopped);
        assert_eq!(entry["kind"], "file");
        assert_eq!(entry["capabilities"]["read"], true);
        for capability in ["preview_image", "browse", "editable", "create", "delete", "move"] {
            assert_eq!(entry["capabilities"][capability], false, "{capability}");
        }
    }
    assert!(r.open("server.properties").is_ok());
    assert_eq!(r.entry("server.properties", true)["capabilities"]["download"], true);
    assert_eq!(r.edit("server.properties", &revision, "changed").unwrap_err().0, 403);
    assert_eq!(r.delete("server.properties", &revision).unwrap_err().0, 403);
    assert_eq!(r.move_file("server.properties", "config/moved", &revision, "any").unwrap_err().0, 403);
    assert_eq!(r.create("server.properties", "any", false, None).unwrap_err().0, 403);
    std::fs::write(t.path().join("config/server.properties"), content).unwrap();
    assert_eq!(r.text("config/server.properties").unwrap().0, content);
    assert!(r.write_allowed("config/server.properties"));
    std::fs::write(&path, "different").unwrap();
    assert_ne!(r.text("server.properties").unwrap().1, revision);
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink("config/server.properties", &path).unwrap();
    assert_eq!(r.text("server.properties").unwrap_err().0, 403);
    std::fs::remove_file(&path).unwrap();
    std::fs::hard_link(t.path().join("config/server.properties"), &path).unwrap();
    assert_eq!(r.text("server.properties").unwrap_err().0, 403);
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_eq!(r.text("server.properties").unwrap_err().0, 403);
    assert_eq!(r.entry("server.properties", true)["kind"], "restricted");
}

#[test]
fn mcs_subtree_is_readonly_and_cannot_escape() {
    let (t, r) = root();
    std::fs::create_dir_all(t.path().join(".mcs/nested")).unwrap();
    std::fs::write(t.path().join(".mcs/nested/.hidden.txt"), "\u{feff}fixture\r\n").unwrap();
    for stopped in [true, false] {
        let directory = r.list(".mcs/nested", stopped).unwrap();
        assert_eq!(directory["capabilities"]["browse"], true);
        let entry = &directory["entries"][0];
        assert_eq!(entry["name"], ".hidden.txt");
        assert_eq!(entry["capabilities"]["read"], true);
        for capability in ["editable", "create", "delete", "move"] {
            assert_eq!(entry["capabilities"][capability], false);
            assert_eq!(directory["capabilities"][capability], false);
        }
    }
    let path = ".mcs/nested/.hidden.txt";
    let (text, rev) = r.text(path).unwrap();
    assert_eq!(text, "\u{feff}fixture\r\n");
    assert_eq!(r.edit(path, &rev, "changed").unwrap_err().0, 403);
    assert_eq!(r.delete(path, &rev).unwrap_err().0, 403);
    assert!(r.open(path).is_ok());
    assert_eq!(r.entry(path, true)["capabilities"]["download"], true);
    for path in [".mcs/../config", ".mcs//x", ".mcs/./x", ".mcs/../../outside"] {
        assert_eq!(r.open_view(path).unwrap_err().0, 400, "{path}");
    }
    for path in ["config/.mcs/x", ".mcs-other/x", ".MCS/x"] {
        assert_eq!(r.open_view(path).unwrap_err().0, 404, "{path}");
    }
    std::os::unix::fs::symlink("../../config", t.path().join(".mcs/link")).unwrap();
    assert_eq!(r.list(".mcs/link", true).unwrap_err().0, 403);
    std::fs::hard_link(t.path().join(path), t.path().join(".mcs/hard.txt")).unwrap();
    assert_eq!(r.text(".mcs/hard.txt").unwrap_err().0, 403);
    let fifo = CString::new(t.path().join(".mcs/fifo").to_str().unwrap()).unwrap();
    unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) };
    assert_eq!(r.open_view(".mcs/fifo").unwrap_err().0, 403);
    std::fs::rename(t.path().join(".mcs"), t.path().join(".mcs.saved")).unwrap();
    std::os::unix::fs::symlink("config", t.path().join(".mcs")).unwrap();
    assert_eq!(r.list(".mcs", true).unwrap_err().0, 403);
}

#[test]
fn mixin_output_is_a_writable_directory_and_images_are_bounded() {
    let (t, r) = root();
    std::fs::create_dir_all(t.path().join(".mixin.out/class")).unwrap();
    std::fs::write(t.path().join(".mixin.out/class/example.txt"), "debug output").unwrap();
    for stopped in [false, true] {
        let entry = r.entry(".mixin.out", stopped);
        assert_eq!(entry["kind"], "directory");
        assert_eq!(entry["capabilities"]["browse"], true);
        for cap in ["create", "delete", "move"] { assert_eq!(entry["capabilities"][cap], stopped); }
        for cap in ["editable", "download"] { assert_eq!(entry["capabilities"][cap], false); }
        assert_eq!(r.list(".mixin.out", stopped).unwrap()["entries"][0]["kind"], "directory");
    }
    let (text, revision) = r.text(".mixin.out/class/example.txt").unwrap();
    assert_eq!(text, "debug output");
    r.edit(".mixin.out/class/example.txt", &revision, "changed").unwrap();
    assert!(r.open(".mixin.out/class/example.txt").is_ok());
    assert_eq!(r.list(".mixin.out/../config", true).unwrap_err().0, 400);
    assert_eq!(r.list(".mixin.out-other", true).unwrap_err().0, 404);
    let gif = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff\x21\xf9\x04\x01\0\0\0\0\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0\x3b";
    std::fs::write(t.path().join("config/picture.gif"), gif).unwrap();
    assert_eq!(r.image("config/picture.gif").unwrap(), (gif.to_vec(), "image/gif"));
    std::fs::write(t.path().join("config/fake.png"), "<svg onload='bad'/>").unwrap();
    assert_eq!(r.image("config/fake.png").unwrap_err().0, 415);
    std::fs::write(t.path().join("config/credentials.png"), gif).unwrap();
    assert_eq!(r.image("config/credentials.png").unwrap(), (gif.to_vec(), "image/gif"));
    File::create(t.path().join("config/large.png")).unwrap().set_len(image::IMAGE_LIMIT + 1).unwrap();
    assert_eq!(r.image("config/large.png").unwrap_err().0, 413);
    std::os::unix::fs::symlink("picture.gif", t.path().join("config/link.png")).unwrap();
    assert_eq!(r.image("config/link.png").unwrap_err().0, 403);
    std::fs::hard_link(t.path().join("config/picture.gif"), t.path().join("config/hard.png")).unwrap();
    assert_eq!(r.image("config/hard.png").unwrap_err().0, 403);
}

#[test]
fn traversal_and_links() {
    let (t, r) = root();
    for p in [
        "/etc/passwd",
        "../x",
        "config/../x",
        "config//x",
        "config/./x",
        "config\\x",
        "config/\0",
    ] {
        assert!(r.open(p).is_err(), "{p}")
    }
    std::os::unix::fs::symlink("/etc", t.path().join("config/link")).unwrap();
    assert!(r.open("config/link/passwd").is_err());
    std::fs::write(t.path().join("config/a"), "a").unwrap();
    std::fs::hard_link(t.path().join("config/a"), t.path().join("config/b")).unwrap();
    assert!(r.open("config/a").is_err());
    let n = CString::new(t.path().join("config/fifo").to_str().unwrap()).unwrap();
    unsafe { libc::mkfifo(n.as_ptr(), 0o600) };
    assert!(r.open("config/fifo").is_err());
}
#[test]
fn operations_and_conflicts() {
    let (t, r) = root();
    let rev = r.list("config", true).unwrap()["revision"]
        .as_str()
        .unwrap()
        .to_string();
    r.create("config/a", &rev, false, None).unwrap();
    assert!(r.create("config/b", &rev, false, None).is_err());
    let (_, rev) = r.text("config/a").unwrap();
    let rev2 = r.edit("config/a", &rev, "hello\r\n").unwrap();
    assert_ne!(rev, rev2);
    assert_eq!(r.edit("config/a", &rev, "lost").unwrap_err().0, 409);
    assert_eq!(
        std::fs::read_to_string(t.path().join("config/a")).unwrap(),
        "hello\r\n"
    );
    let rev = r.list("config", true).unwrap()["revision"]
        .as_str()
        .unwrap()
        .to_string();
    let e = r.entry("config/a", true)["revision"]
        .as_str()
        .unwrap()
        .to_string();
    let rev2 = r.move_file("config/a", "config/b", &e, &rev).unwrap();
    r.delete("config/b", &rev2).unwrap();
    assert!(!t.path().join("config/b").exists());
}
#[test]
fn protection_and_recursive_directory_delete() {
    let (t, r) = root();
    for (name, reason) in READ_ONLY_PATHS {
        assert!(protected(name));
        assert_eq!(readonly_reason(&format!("{name}/nested/file")), Some(*reason));
        assert!(!writable(name));
        assert!(!writable(&format!("{name}/nested/file")));
    }
    for path in ["config/.env", "config/credentials/x", "config/bridge.json", "config/a.jar.disabled", "config/start.sh", "server.jar", "user_jvm_args.txt", "config/mods/x", ".mixin.out/x", "config/server.properties"] {
        assert!(!protected(path), "{path}");
        assert!(writable(path), "{path}");
    }
    std::fs::create_dir(t.path().join("config/sub")).unwrap();
    std::fs::write(t.path().join("config/sub/credentials"), "secret").unwrap();
    let e = r.entry("config/sub", true)["revision"]
        .as_str()
        .unwrap()
        .to_string();
    r.delete("config/sub", &e).unwrap();
    assert!(!t.path().join("config/sub").exists());
}
#[test]
fn recursive_delete_preflights_all_descendants_and_preserves_siblings() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    for unsafe_kind in ["symlink", "hardlink", "fifo", "special_permissions"] {
        let (temp, root) = root();
        let outside = tempfile::tempdir().unwrap();
        let sentinel = outside.path().join("sentinel");
        std::fs::write(&sentinel, "keep").unwrap();
        let tree = temp.path().join("config");
        std::fs::create_dir_all(tree.join("nested/deeper")).unwrap();
        std::fs::write(tree.join("ordinary"), "keep").unwrap();
        let unsafe_entry = tree.join("nested/deeper/blocked");
        match unsafe_kind {
            "symlink" => symlink(outside.path(), &unsafe_entry).unwrap(),
            "hardlink" => std::fs::hard_link(&sentinel, &unsafe_entry).unwrap(),
            "fifo" => {
                let name = CString::new(unsafe_entry.to_str().unwrap()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            }
            _ => {
                std::fs::write(&unsafe_entry, "keep").unwrap();
                std::fs::set_permissions(&unsafe_entry, std::fs::Permissions::from_mode(0o4600)).unwrap();
            }
        }
        let revision = root.entry("config", true)["revision"].as_str().unwrap().to_owned();
        assert_eq!(root.delete("config", &revision).unwrap_err().0, 403, "{unsafe_kind}");
        assert!(tree.join("ordinary").is_file());
        assert!(unsafe_entry.symlink_metadata().is_ok());
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"keep");
    }
}

#[test]
fn root_identity_and_text_limits() {
    let (_t, r) = root();
    let (_u, s) = root();
    let a = r.list("config", true).unwrap()["revision"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(s.check("config", &a, false).unwrap_err().0, 409);
    assert_eq!(
        validate_text(&"x".repeat(TEXT_LIMIT as usize + 1))
            .unwrap_err()
            .0,
        413
    );
    assert_eq!(validate_text("a\0b").unwrap_err().0, 415);
    assert_eq!(newline("\r\n\n"), "mixed");
}

#[test]
fn executable_sources_and_root_destinations_are_allowed_but_invalid_names_block_deletion() {
    use std::os::unix::{ffi::OsStringExt, fs::PermissionsExt};
    let (temp, root) = root();
    let path = temp.path().join("config/helper");
    std::fs::write(&path, "x").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (_, revision) = root.text("config/helper").unwrap();
    root.edit("config/helper", &revision, "updated").unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o755);
    let revision = root.entry("config/helper", true)["revision"].as_str().unwrap().to_owned();
    let parent = root.list("", true).unwrap()["revision"].as_str().unwrap().to_owned();
    let moved = root.move_file("config/helper", "helper.sh", &revision, &parent).unwrap();
    root.delete("helper.sh", &moved).unwrap();
    assert!(!temp.path().join("helper.sh").exists());
    std::fs::create_dir(temp.path().join("config/nonutf8")).unwrap();
    std::fs::write(temp.path().join("config/nonutf8").join(std::ffi::OsString::from_vec(vec![255])), "x").unwrap();
    let revision = root.entry("config/nonutf8", true)["revision"].as_str().unwrap().to_owned();
    assert_eq!(root.delete("config/nonutf8", &revision).unwrap_err().0, 409);
    let parent = root.list("config", true).unwrap()["revision"].as_str().unwrap().to_owned();
    assert_eq!(root.move_file("config/nonutf8", "elsewhere", &revision, "anything").unwrap_err().0, 409);
    let renamed = root.move_file("config/nonutf8", "config/renamed", &revision, &parent).unwrap();
    assert_eq!(root.delete("config/renamed", &renamed).unwrap_err().0, 409);
    assert!(temp.path().join("config/renamed").join(std::ffi::OsString::from_vec(vec![255])).is_file());
}

#[test]
fn fixed_readonly_policy_does_not_guess_world_paths_and_registration_revisions_stay_scoped() {
    let (temp, first) = root();
    let same = Root::new(File::open(temp.path()).unwrap()).unwrap();
    assert_eq!(first.generation, same.generation);
    let old = first.scoped("id", "old");
    let new = same.scoped("id", "new");
    let revision = old.list("config", true).unwrap()["revision"].as_str().unwrap().to_owned();
    assert_eq!(new.check("config", &revision, false).unwrap_err().0, 409);
    assert_eq!(READ_ONLY_PATHS.len(), 5);
    for properties in ["level-name=config\n", "level-name=\\u0064ata\n", "level-name=data/save \n", "malformed=\\uXXXX"] {
        std::fs::write(temp.path().join("server.properties"), properties).unwrap();
        let root = Root::new(File::open(temp.path()).unwrap()).unwrap();
        assert!(root.write_allowed("config/a"));
        assert!(root.write_allowed("data/a"));
        assert!(!root.write_allowed("world/a"));
    }
}

#[test]
fn readonly_roots_allow_reads_but_reject_every_mutation_direction() {
    let (temp, root) = root();
    std::fs::write(temp.path().join("config/source"), "source").unwrap();
    for name in [".mcs", "libraries", "mods", "world"] {
        std::fs::create_dir_all(temp.path().join(name).join("nested")).unwrap();
        let path = format!("{name}/nested/file.txt");
        std::fs::write(temp.path().join(&path), "fixture").unwrap();
        let entry = root.entry(&path, true);
        assert_eq!(entry["readonly_reason"], readonly_reason(name).unwrap());
        assert_eq!(entry["capabilities"]["download"], true);
        let (_, text_rev) = root.text(&path).unwrap();
        let meta_rev = entry["revision"].as_str().unwrap();
        assert_eq!(root.edit(&path, &text_rev, "changed").unwrap_err().0, 403);
        assert_eq!(root.delete(&path, meta_rev).unwrap_err().0, 403);
        assert_eq!(root.create(&format!("{name}/new"), "any", false, None).unwrap_err().0, 403);
        assert_eq!(root.move_file(&path, "config/target", meta_rev, "any").unwrap_err().0, 403);
        assert_eq!(root.move_file("config/source", &format!("{name}/target"), "any", "any").unwrap_err().0, 403);
        assert_eq!(std::fs::read_to_string(temp.path().join(path)).unwrap(), "fixture");
    }
}

#[test]
fn directory_enumeration_cancellation_deadline_and_backup_manifest_retention() {
    use std::sync::atomic::AtomicBool;
    use std::time::{Instant, Duration};
    let (temp, root) = root();
    for i in 0..50 {
        std::fs::write(temp.path().join(format!("config/{i}")), "x").unwrap();
    }
    assert!(root.names_budget("config", 20000, &AtomicBool::new(true), Instant::now()).unwrap().1);
    assert!(root.names_budget("config", 20000, &AtomicBool::new(false), Instant::now() - Duration::from_secs(6)).unwrap().1);
    std::fs::write(temp.path().join("config/edit.txt"), "\u{feff}one\r\n").unwrap();
    for i in 0..5 {
        let (_, revision) = root.text("config/edit.txt").unwrap();
        root.edit("config/edit.txt", &revision, &format!("\u{feff}{i}\r\n")).unwrap();
    }
    let files: Vec<_> = std::fs::read_dir(temp.path().join(".mcs/file-editor")).unwrap().map(|e| e.unwrap()).collect();
    assert_eq!(files.len(), 3);
    for entry in files {
        let bytes = std::fs::read(entry.path()).unwrap();
        let separator = bytes.iter().position(|b| *b == b'\n').unwrap();
        let manifest: Value = serde_json::from_slice(&bytes[..separator]).unwrap();
        assert_eq!(manifest["path"], "config/edit.txt");
        assert_eq!(manifest["bytes"].as_u64().unwrap(), (bytes.len() - separator - 1) as u64);
        assert_eq!(manifest["sha256"], format!("{:x}", Sha256::digest(&bytes[separator + 1..])));
    }
    assert!(root.backup_bytes().unwrap() < 20 * 1024 * 1024);
}

#[test]
fn large_binary_editor_backups_rotate_under_shared_instance_budget() {
    let (temp, root) = root();
    let original = vec![0xff; 7 * 1024 * 1024];
    for i in 0..4 {
        root.backup("world/region/r.0.0.mca", &format!("rev-{i}"), &original).unwrap();
        let total = Root::backup_bytes_at(File::open(temp.path()).unwrap()).unwrap();
        assert!(total <= 20 * 1024 * 1024);
        assert!(total > original.len() as u64);
    }
    let bundles: Vec<_> = std::fs::read_dir(temp.path().join(".mcs/file-editor")).unwrap()
        .map(|e| std::fs::read(e.unwrap().path()).unwrap()).collect();
    assert_eq!(bundles.len(), 2);
    for bundle in bundles { assert!(bundle.ends_with(&original)); }
}

#[test]
fn replace_refuses_to_drop_existing_extended_attributes() {
    let (temp, root) = root();
    let path = "config/tagged.txt";
    std::fs::write(temp.path().join(path), "before").unwrap();
    let file = root.open(path).unwrap();
    let name = cs("user.mcs-test").unwrap();
    let rc = unsafe { libc::fsetxattr(file.as_raw_fd(), name.as_ptr(), b"1".as_ptr().cast(), 1, 0) };
    if rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOTSUP) { return; }
    assert_eq!(rc, 0);
    let (_, rev) = root.text(path).unwrap();
    assert_eq!(root.edit(path, &rev, "after").unwrap_err().0, 403);
    assert_eq!(root.text(path).unwrap().0, "before");
}
