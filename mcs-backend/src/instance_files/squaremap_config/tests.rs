use super::*;
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
};
use tempfile::TempDir;
fn fixture() -> (TempDir, Root) {
    let tmp = TempDir::new().unwrap();
    let root = Root::new(File::open(tmp.path()).unwrap()).unwrap();
    (tmp, root)
}
fn existing(t: &TempDir, contents: &str) {
    fs::create_dir(t.path().join(DIR)).unwrap();
    fs::write(t.path().join(PATH), contents).unwrap();
}
#[test]
fn create_is_preview_only_and_rolls_back() {
    let (t, r) = fixture();
    let p = preview(&r).unwrap();
    assert_eq!(p.view["action"], "create");
    assert_eq!(p.view["changes"].as_array().unwrap().len(), 3);
    assert!(!t.path().join(DIR).exists());
    let undo = apply(&r, &p.revision).unwrap();
    let content = fs::read_to_string(t.path().join(PATH)).unwrap();
    assert!(content.contains("internal-webserver:\n    enabled: false"));
    assert_eq!(preview(&r).unwrap().view["action"], "unchanged");
    rollback(&r, undo).unwrap();
    assert!(!t.path().join(DIR).exists());
}
#[test]
fn patch_preserves_format_comments_unknown_nodes_and_mode() {
    let (t, r) = fixture();
    let src="\u{feff}# 地图\r\nsettings: # keep\r\n   alias-list: [a, b]\r\n   debug-mode: TRUE   # keep debug comment\r\n   internal-webserver:\r\n      port: 8080\r\n      enabled: false\r\nother: |-\r\n  settings:\r\n     debug-mode: true";
    existing(&t, src);
    let path = t.path().join(PATH);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    let p = preview(&r).unwrap();
    assert_eq!(
        p.view["changes"],
        json!([{"key":"settings.debug-mode","before":true,"after":false},{"key":"settings.update-checker","before":null,"after":false}])
    );
    let undo = apply(&r, &p.revision).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        src.replace("TRUE", "false")
            .replace("   alias-list", "   update-checker: false\r\n   alias-list")
    );
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o640);
    let p = preview(&r).unwrap();
    let noop = apply(&r, &p.revision).unwrap();
    assert_eq!(preview(&r).unwrap().revision, p.revision);
    rollback(&r, noop).unwrap();
    rollback(&r, undo).unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), src);
}
#[test]
fn rejects_ambiguous_malformed_and_unbounded_inputs() {
    for src in [
        "settings: []",
        "settings: {debug-mode: true}",
        "settings:\n  debug-mode: 'true'",
        "settings:\n  debug-mode: true\n  'debug-mode': false",
        "x: &b {debug-mode: true}\nsettings:\n  <<: *b",
        "other: [a,",
        "settings: one\n---\nsettings: two",
        "x: !!str 123",
        "settings:\r\n  debug-mode: true\n",
        "x: 1\n...\n---\ny: 2",
    ] {
        assert!(yaml::patch(src).is_err(), "{src}");
    }
    assert!(yaml::patch(&"#".repeat(256 * 1024 + 1)).is_err());
    assert!(yaml::patch(&format!("x: {}0{}", "[".repeat(60), "]".repeat(60))).is_err());
}
#[test]
fn restricts_paths_and_special_files() {
    let (t, r) = fixture();
    let external = TempDir::new().unwrap();
    let sentinel = external.path().join(NAME);
    fs::write(&sentinel, "keep").unwrap();
    let dir = t.path().join(DIR);
    let path = t.path().join(PATH);
    symlink(external.path(), &dir).unwrap();
    assert!(preview(&r).is_err());
    fs::remove_file(&dir).unwrap();
    fs::create_dir(&dir).unwrap();
    symlink(&sentinel, &path).unwrap();
    assert!(preview(&r).is_err());
    fs::remove_file(&path).unwrap();
    fs::hard_link(&sentinel, &path).unwrap();
    assert!(preview(&r).is_err());
    fs::remove_file(&path).unwrap();
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    assert!(preview(&r).is_err());
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "keep");
}
#[test]
fn stale_preview_and_rollback_never_clobber_later_changes() {
    let (t, r) = fixture();
    let p = preview(&r).unwrap();
    existing(&t, "# new");
    assert!(apply(&r, &p.revision).is_err());
    let p = preview(&r).unwrap();
    let undo = apply(&r, &p.revision).unwrap();
    let path = t.path().join(PATH);
    fs::write(&path, "# edited after apply").unwrap();
    assert!(rollback(&r, undo).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "# edited after apply");
}
#[test]
fn concurrent_apply_has_single_winner() {
    let (_t, r) = fixture();
    let p = preview(&r).unwrap();
    std::thread::scope(|s| {
        let f = || apply(&r, &p.revision).is_ok();
        let a = s.spawn(f);
        let b = s.spawn(f);
        assert_ne!(a.join().unwrap(), b.join().unwrap());
    });
}
#[test]
fn replaced_parent_or_target_invalidates_review() {
    let (t, r) = fixture();
    let dir = t.path().join(DIR);
    fs::create_dir(&dir).unwrap();
    let p = preview(&r).unwrap();
    fs::rename(&dir, t.path().join("original")).unwrap();
    fs::create_dir(&dir).unwrap();
    assert!(apply(&r, &p.revision).is_err());
    let p = preview(&r).unwrap();
    let ext = TempDir::new().unwrap();
    let sentinel = ext.path().join("outside");
    fs::write(&sentinel, "protected").unwrap();
    symlink(&sentinel, dir.join(NAME)).unwrap();
    assert!(apply(&r, &p.revision).is_err());
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "protected");
}
#[test]
fn undo_does_not_remove_unrelated_children() {
    let (t, r) = fixture();
    let p = preview(&r).unwrap();
    let u = apply(&r, &p.revision).unwrap();
    let other = t.path().join(DIR).join("icon.png");
    fs::write(&other, "keep").unwrap();
    rollback(&r, u).unwrap();
    assert!(!t.path().join(PATH).exists());
    assert_eq!(fs::read_to_string(&other).unwrap(), "keep");
}
#[test]
fn failed_finalize_restores_original() {
    let (t, r) = fixture();
    existing(&t, "# keep\n");
    let p = preview(&r).unwrap();
    assert!(apply_with_sync(&r, &p.revision, |_| Err(Error(503, "sync"))).is_err());
    assert_eq!(fs::read_to_string(t.path().join(PATH)).unwrap(), "# keep\n");
}
