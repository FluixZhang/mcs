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
        for capability in ["preview_image", "browse", "download", "editable", "create", "delete", "move"] {
            assert_eq!(entry["capabilities"][capability], false, "{capability}");
        }
    }
    assert_eq!(r.open("server.properties").unwrap_err().0, 403);
    assert_eq!(r.edit("server.properties", &revision, "changed").unwrap_err().0, 403);
    assert_eq!(r.delete("server.properties", &revision).unwrap_err().0, 403);
    assert_eq!(r.move_file("server.properties", "config/moved", &revision, "any").unwrap_err().0, 403);
    assert_eq!(r.create("server.properties", "any", false, None).unwrap_err().0, 403);
    std::fs::write(t.path().join("config/server.properties"), content).unwrap();
    assert_eq!(r.text("config/server.properties").unwrap_err().0, 403);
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
        for capability in ["editable", "download", "create", "delete", "move"] {
            assert_eq!(entry["capabilities"][capability], false);
            assert_eq!(directory["capabilities"][capability], false);
        }
    }
    let path = ".mcs/nested/.hidden.txt";
    let (text, rev) = r.text(path).unwrap();
    assert_eq!(text, "\u{feff}fixture\r\n");
    assert_eq!(r.edit(path, &rev, "changed").unwrap_err().0, 403);
    assert_eq!(r.delete(path, &rev).unwrap_err().0, 403);
    assert_eq!(r.open(path).unwrap_err().0, 403);
    for path in [".mcs/../config", ".mcs//x", ".mcs/./x", ".mcs/../../outside"] {
        assert_eq!(r.open_view(path).unwrap_err().0, 400, "{path}");
    }
    for path in ["config/.mcs/x", ".mcs-other/x", ".MCS/x"] {
        assert_eq!(r.open_view(path).unwrap_err().0, 403, "{path}");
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
fn mixin_output_is_a_readonly_directory_and_images_are_bounded() {
    let (t, r) = root();
    std::fs::create_dir_all(t.path().join(".mixin.out/class")).unwrap();
    std::fs::write(t.path().join(".mixin.out/class/example.txt"), "debug output").unwrap();
    for stopped in [false, true] {
        let entry = r.entry(".mixin.out", stopped);
        assert_eq!(entry["kind"], "directory");
        assert_eq!(entry["capabilities"]["browse"], true);
        for cap in ["create", "editable", "delete", "move", "download"] { assert_eq!(entry["capabilities"][cap], false); }
        assert_eq!(r.list(".mixin.out", stopped).unwrap()["entries"][0]["kind"], "directory");
    }
    let (text, revision) = r.text(".mixin.out/class/example.txt").unwrap();
    assert_eq!(text, "debug output");
    assert_eq!(r.edit(".mixin.out/class/example.txt", &revision, "bad").unwrap_err().0, 403);
    assert_eq!(r.open(".mixin.out/class/example.txt").unwrap_err().0, 403);
    assert_eq!(r.list(".mixin.out/../config", true).unwrap_err().0, 400);
    assert_eq!(r.list(".mixin.out-other", true).unwrap_err().0, 403);
    let gif = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff\x21\xf9\x04\x01\0\0\0\0\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0\x3b";
    std::fs::write(t.path().join("config/picture.gif"), gif).unwrap();
    assert_eq!(r.image("config/picture.gif").unwrap(), (gif.to_vec(), "image/gif"));
    std::fs::write(t.path().join("config/fake.png"), "<svg onload='bad'/>").unwrap();
    assert_eq!(r.image("config/fake.png").unwrap_err().0, 415);
    std::fs::write(t.path().join("config/credentials.png"), gif).unwrap();
    assert_eq!(r.image("config/credentials.png").unwrap_err().0, 403);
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
fn protection_and_empty_only() {
    let (t, r) = root();
    for p in [
        ".mcs/x",
        "config/.env",
        "config/credentials/x",
        "server.properties",
        "config/bridge.json",
    ] {
        assert!(protected(p))
    }
    for p in [
        "mods/a.jar",
        "config/a.jar.disabled",
        "world/a.dat",
        "libraries/a.txt",
        "config/start.sh",
    ] {
        assert!(!writable(p))
    }
    std::fs::create_dir(t.path().join("config/sub")).unwrap();
    std::fs::write(t.path().join("config/sub/credentials"), "secret").unwrap();
    let e = r.entry("config/sub", true)["revision"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(r.delete("config/sub", &e).unwrap_err().0, 409);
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
fn executable_sources_root_destinations_and_non_utf8_children_are_rejected() {
    use std::os::unix::{ffi::OsStringExt, fs::PermissionsExt};
    let (temp, root) = root();
    let path = temp.path().join("config/helper");
    std::fs::write(&path, "x").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let revision = root.entry("config/helper", true)["revision"].as_str().unwrap().to_owned();
    let parent = root.list("", true).unwrap()["revision"].as_str().unwrap().to_owned();
    assert_eq!(root.delete("config/helper", &revision).unwrap_err().0, 403);
    assert_eq!(root.move_file("config/helper", "defaultconfigs", &revision, &parent).unwrap_err().0, 403);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let revision = root.entry("config/helper", true)["revision"].as_str().unwrap().to_owned();
    assert_eq!(root.move_file("config/helper", "defaultconfigs", &revision, &parent).unwrap_err().0, 403);
    std::fs::create_dir(temp.path().join("config/nonutf8")).unwrap();
    std::fs::write(temp.path().join("config/nonutf8").join(std::ffi::OsString::from_vec(vec![255])), "x").unwrap();
    let revision = root.entry("config/nonutf8", true)["revision"].as_str().unwrap().to_owned();
    assert_eq!(root.delete("config/nonutf8", &revision).unwrap_err().0, 409);
    assert_eq!(root.move_file("config/nonutf8", "config/elsewhere", &revision, "anything").unwrap_err().0, 409);
}

#[test]
fn world_collision_leases_and_registration_generation_fail_closed() {
    let (temp, first) = root();
    let same = Root::new(File::open(temp.path()).unwrap()).unwrap();
    assert_eq!(first.generation, same.generation);
    let old = first.scoped("id", "old");
    let new = same.scoped("id", "new");
    let revision = old.list("config", true).unwrap()["revision"].as_str().unwrap().to_owned();
    assert_eq!(new.check("config", &revision, false).unwrap_err().0, 409);
    std::fs::write(temp.path().join("server.properties"), "level-name=config\n").unwrap();
    let world = Root::new(File::open(temp.path()).unwrap()).unwrap();
    assert!(!world.write_allowed("config/world.dat"));
    assert!(world.write_allowed("data/notes.txt"));
    std::fs::write(temp.path().join("server.properties"), "level-name=\\u0064ata\n").unwrap();
    let unknown = Root::new(File::open(temp.path()).unwrap()).unwrap();
    assert!(!unknown.write_allowed("data/a"));
    assert!(!unknown.write_allowed("config/a"));
}

#[test]
fn world_property_java_whitespace_and_separator_semantics_do_not_guess() {
    let (temp, _) = root();
    let cases = [
        ("level-name=data/save \n", Some("data/save ")),
        ("level-name=data/save  \r\n", Some("data/save  ")),
        (" \t\u{000c}level-name \t= \u{000c}data/save \n", Some("data/save ")),
        ("level-name data/save\n", Some("data/save")),
        ("level-name==data/save\n", Some("=data/save")),
        ("level-name::data/save\n", Some(":data/save")),
        ("level-name \t :=data/save\n", Some("=data/save")),
        ("level-name=data/save\n\u{2003}level-name=config\n", Some("data/save")),
        ("level-name=data/save\nlevel-name\u{00a0}=config\n", Some("data/save")),
        ("\u{2003}level-name=data/save\n", Some("world")),
        ("level-name=\u{2003}data/save\n", Some("\u{2003}data/save")),
        ("level-name=data/\u{2003}save \n", Some("data/\u{2003}save ")),
        ("level-name=data/old\nlevel-name=data/new \n", Some("data/new ")),
        ("level-name=\n", None),
        ("level-name \t:\u{000c} \n", None),
        ("level-name\n", None),
        ("level-name=data/save\rnext=value\n", None),
        ("level-name=data/save\r", None),
        ("level-name=data/\\\nsave\n", None),
        ("level-name=data/\\u0073ave\n", None),
        ("\\u006cevel-name=data/save\n", None),
    ];
    for (properties, expected) in cases {
        std::fs::write(temp.path().join("server.properties"), properties).unwrap();
        let actual = Root::new(File::open(temp.path()).unwrap()).unwrap();
        assert_eq!(actual.world.as_deref(), expected, "{properties:?}");
        match expected {
            Some(world) => {
                assert!(!actual.write_allowed(&format!("{world}/level.dat")), "{properties:?}");
            }
            None => {
                assert!(!actual.write_allowed("data/anything"), "{properties:?}");
                assert!(!actual.write_allowed("config/anything"), "{properties:?}");
            }
        }
    }
}

#[test]
fn trailing_space_nested_world_is_readable_but_all_generic_mutations_are_rejected() {
    let (temp, _) = root();
    std::fs::create_dir_all(temp.path().join("data/save ")).unwrap();
    std::fs::write(temp.path().join("server.properties"), "level-name=data/save \n").unwrap();
    std::fs::write(temp.path().join("data/save /level.dat"), "world fixture").unwrap();
    let root = Root::new(File::open(temp.path()).unwrap()).unwrap();
    let metadata_revision = root.entry("data/save /level.dat", true)["revision"]
        .as_str().unwrap().to_owned();
    assert_eq!(root.entry("data/save /level.dat", true)["capabilities"]["download"], true);
    assert_eq!(root.entry("data/save /level.dat", true)["capabilities"]["editable"], false);
    let (_, text_revision) = root.text("data/save /level.dat").unwrap();
    assert_eq!(root.delete("data/save /level.dat", &metadata_revision).unwrap_err().0, 403);
    assert_eq!(root.edit("data/save /level.dat", &text_revision, "corruption").unwrap_err().0, 403);
    let directory_revision = root.list("data/save ", true).unwrap()["revision"]
        .as_str().unwrap().to_owned();
    assert_eq!(root.create("data/save /new", &directory_revision, false, None).unwrap_err().0, 403);
    let data_revision = root.list("data", true).unwrap()["revision"]
        .as_str().unwrap().to_owned();
    assert_eq!(root.move_file("data/save /level.dat", "data/moved", &metadata_revision, &data_revision).unwrap_err().0, 403);
    assert_eq!(std::fs::read_to_string(temp.path().join("data/save /level.dat")).unwrap(), "world fixture");
    assert!(root.write_allowed("data/save/ordinary.txt"), "no-trailing-space sibling is not this world");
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
