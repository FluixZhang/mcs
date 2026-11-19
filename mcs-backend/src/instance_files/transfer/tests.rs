use super::*;

#[test]
fn transfer_duplicate_basenames_reject_whole_batch_without_ambiguous_decisions() {
    let (temp, root) = fixture();
    std::fs::write(temp.path().join("source/nested/a.txt"), b"second").unwrap();
    let req = request(&root, Mode::Copy, &["source/a.txt", "source/nested/a.txt"]);
    let error = root.transfer_preflight(&req).unwrap_err();
    assert_eq!(error.0, 400);
    assert!(error.1.contains("分开粘贴"));
    assert!(!temp.path().join("target/a.txt").exists());
}

fn fixture() -> (tempfile::TempDir, Root) {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp.path().join("source/nested/empty")).unwrap();
    std::fs::create_dir(temp.path().join("target")).unwrap();
    std::fs::write(temp.path().join("source/a.txt"), b"alpha\r\n").unwrap();
    std::fs::write(temp.path().join("source/nested/b.txt"), b"beta").unwrap();
    let root = Root::new(File::open(temp.path()).unwrap()).unwrap();
    (temp, root)
}
fn revision(root: &Root, path: &str) -> String {
    root.revision(path, &mut root.open(path).unwrap(), false).unwrap()
}
fn request(root: &Root, mode: Mode, paths: &[&str]) -> Request {
    Request { mode, destination: "target".into(), confirmed: true, decisions: vec![], token: None,
        items: paths.iter().map(|path| Item { path: (*path).into(), expected_revision: revision(root, path) }).collect() }
}
fn prepare(root: &Root, request: &mut Request) -> Preflight {
    let plan = root.transfer_preflight(request).unwrap();
    request.token = Some(plan.token.clone());
    plan
}
fn decision(destination: &str, resolution: Resolution) -> Decision { Decision { destination: destination.into(), resolution } }

#[test]
fn transfer_recursive_copy_preserves_source_and_exact_bytes() {
    let (temp, root) = fixture();
    let mut req = request(&root, Mode::Copy, &["source"]);
    let plan = prepare(&root, &mut req);
    assert!(plan.items.iter().all(|item| item.status == "create" && item.target.is_none()));
    assert!(!temp.path().join("target/source").exists());
    let report = root.transfer(&req).unwrap();
    assert_eq!((report.completed, report.failed), (5, 0));
    assert!(!report.requires_reload);
    for name in ["a.txt", "nested/b.txt"] {
        assert_eq!(std::fs::read(temp.path().join(format!("source/{name}"))).unwrap(),
            std::fs::read(temp.path().join(format!("target/source/{name}"))).unwrap());
    }
    assert!(temp.path().join("target/source/nested/empty").is_dir());
}

#[test]
fn transfer_recursive_move_removes_sources_only_after_leaf_moves() {
    let (temp, root) = fixture();
    let mut req = request(&root, Mode::Move, &["source"]);
    prepare(&root, &mut req);
    let report = root.transfer(&req).unwrap();
    assert_eq!((report.completed, report.failed), (5, 0));
    assert!(!report.requires_reload);
    assert!(!temp.path().join("source").exists());
    assert_eq!(std::fs::read(temp.path().join("target/source/nested/b.txt")).unwrap(), b"beta");
    assert!(temp.path().join("target/source/nested/empty").is_dir());
}

#[test]
fn transfer_directory_merge_requires_explicit_leaf_overwrite_and_keeps_other_targets() {
    let (temp, root) = fixture();
    std::fs::create_dir_all(temp.path().join("target/source/nested")).unwrap();
    std::fs::write(temp.path().join("target/source/nested/b.txt"), b"existing").unwrap();
    std::fs::write(temp.path().join("target/source/untouched"), b"keep").unwrap();
    let mut req = request(&root, Mode::Copy, &["source"]);
    let plan = prepare(&root, &mut req);
    assert_eq!(plan.items[0].status, "merge");
    assert_eq!(root.transfer(&req).unwrap_err().0, 409);
    assert!(!temp.path().join("target/source/a.txt").exists());
    let conflict = plan.items.iter().find(|item| item.source.path == "source/nested/b.txt").unwrap();
    assert_eq!(conflict.status, "conflict");
    assert_eq!(conflict.target.as_ref().unwrap().revision, revision(&root, "target/source/nested/b.txt"));
    req.decisions.push(decision("target/source/nested/b.txt", Resolution::Overwrite));
    let report = root.transfer(&req).unwrap();
    assert_eq!((report.completed, report.failed), (5, 0));
    assert!(!report.requires_reload);
    assert_eq!(std::fs::read(temp.path().join("target/source/nested/b.txt")).unwrap(), b"beta");
    assert_eq!(std::fs::read(temp.path().join("target/source/untouched")).unwrap(), b"keep");
}

#[test]
fn transfer_move_skip_keeps_source_ancestors_and_moves_other_leaves() {
    let (temp, root) = fixture();
    let mut req = request(&root, Mode::Move, &["source"]);
    prepare(&root, &mut req);
    req.decisions.push(decision("target/source/nested/b.txt", Resolution::Skip));
    let report = root.transfer(&req).unwrap();
    assert_eq!((report.completed, report.skipped, report.failed), (2, 3, 0));
    assert!(!report.requires_reload);
    assert_eq!(report.items.iter().filter(|item| item.status == "retained").count(), 2);
    assert_eq!(report.items.iter().filter(|item| item.status == "skipped").count(), 1);
    assert_eq!(report.items.iter().filter(|item| item.status == "completed").count(), 2);
    assert!(temp.path().join("source/nested/b.txt").exists());
    assert!(!temp.path().join("source/nested/empty").exists());
    assert!(!temp.path().join("source/a.txt").exists());
    assert_eq!(std::fs::read(temp.path().join("target/source/a.txt")).unwrap(), b"alpha\r\n");
}

#[test]
fn transfer_skipping_directory_skips_whole_subtree() {
    let (temp, root) = fixture();
    let mut req = request(&root, Mode::Move, &["source"]);
    prepare(&root, &mut req);
    req.decisions.push(decision("target/source", Resolution::Skip));
    let report = root.transfer(&req).unwrap();
    assert_eq!((report.completed, report.skipped, report.failed), (0, 5, 0));
    assert!(!report.requires_reload);
    assert!(temp.path().join("source/nested/b.txt").exists());
    assert!(!temp.path().join("target/source").exists());
}

#[test]
fn transfer_token_binds_nested_contents_and_new_children() {
    let (temp, root) = fixture();
    let mut req = request(&root, Mode::Copy, &["source"]);
    prepare(&root, &mut req);
    std::fs::write(temp.path().join("source/nested/b.txt"), b"changed without touching root directory").unwrap();
    assert_eq!(root.transfer(&req).unwrap_err().0, 409);
    assert!(!temp.path().join("target/source").exists());
    prepare(&root, &mut req);
    std::fs::write(temp.path().join("source/nested/new.txt"), b"new").unwrap();
    assert_eq!(root.transfer(&req).unwrap_err().0, 409);
    assert!(!temp.path().join("target/source").exists());
}

#[test]
fn transfer_token_binds_target_revision_destination_mode_and_expiry() {
    let (temp, root) = fixture();
    std::fs::write(temp.path().join("target/a.txt"), b"old").unwrap();
    let mut req = request(&root, Mode::Copy, &["source/a.txt"]);
    prepare(&root, &mut req);
    req.mode = Mode::Move;
    assert_eq!(root.transfer(&req).unwrap_err().0, 409);
    req.mode = Mode::Copy;
    req.destination = "".into();
    assert_eq!(root.transfer(&req).unwrap_err().0, 409);
    req.destination = "target".into();
    req.decisions.push(decision("target/a.txt", Resolution::Overwrite));
    std::fs::write(temp.path().join("target/a.txt"), b"changed target").unwrap();
    assert_eq!(root.transfer(&req).unwrap_err().0, 409);
    prepare(&root, &mut req);
    let plan = root.transfer_plan(&req).unwrap();
    req.token = Some(root.transfer_token(&req, &plan, now_seconds() - TOKEN_SECONDS - 1).unwrap());
    assert_eq!(root.transfer(&req).unwrap_err().0, 409);
    assert!(temp.path().join("source/a.txt").exists());
    assert_eq!(std::fs::read(temp.path().join("target/a.txt")).unwrap(), b"changed target");
}

#[test]
fn transfer_readonly_directories_cannot_copy_or_move_but_readonly_files_can_copy() {
    let (temp, root) = fixture();
    for name in [".mcs", "libraries", "mods", "world"] {
        std::fs::create_dir_all(temp.path().join(format!("{name}/deep"))).unwrap();
        std::fs::write(temp.path().join(format!("{name}/deep/a.txt")), b"protected").unwrap();
    }
    std::fs::write(temp.path().join("server.properties"), b"protected").unwrap();
    for path in [".mcs", "libraries", "mods", "world", "server.properties"] {
        let mut req = request(&root, Mode::Move, &[path]);
        let plan = prepare(&root, &mut req);
        assert_eq!(plan.items[0].status, "skip_only", "{path}");
        assert_eq!(root.transfer(&req).unwrap_err().0, 409);
        req.decisions.push(decision(&format!("target/{path}"), Resolution::Overwrite));
        assert_eq!(root.transfer(&req).unwrap_err().0, 409);
        req.decisions.clear();
        req.mode = Mode::Copy;
        let plan = prepare(&root, &mut req);
        if path == "server.properties" {
            let report = root.transfer(&req).unwrap();
            assert_eq!((report.completed, report.failed), (1, 0));
        } else {
            assert_eq!(plan.items[0].status, "skip_only", "{path}");
            assert_eq!(root.transfer(&req).unwrap_err().0, 409);
            assert!(!temp.path().join(format!("target/{path}")).exists());
            // A read-only ordinary file remains a legal copy source.
            let mut file = request(&root, Mode::Copy, &[&format!("{path}/deep/a.txt")]);
            prepare(&root, &mut file);
            if temp.path().join("target/a.txt").exists() {
                file.decisions.push(decision("target/a.txt", Resolution::Overwrite));
            }
            assert_eq!(root.transfer(&file).unwrap().completed, 1);
        }
        assert!(temp.path().join(path).exists());
    }
    for destination in [".mcs", "libraries", "mods", "world"] {
        let mut req = request(&root, Mode::Copy, &["source/a.txt"]);
        req.destination = destination.into();
        assert_eq!(root.transfer_preflight(&req).unwrap_err().0, 403);
    }
}

#[test]
fn transfer_recursive_symlinks_and_hardlinks_are_rejected_before_mutation() {
    let (temp, root) = fixture();
    std::os::unix::fs::symlink("../../target", temp.path().join("source/nested/link")).unwrap();
    let req = request(&root, Mode::Copy, &["source"]);
    assert_eq!(root.transfer_preflight(&req).unwrap_err().0, 403);
    std::fs::remove_file(temp.path().join("source/nested/link")).unwrap();
    std::fs::hard_link(temp.path().join("source/a.txt"), temp.path().join("source/nested/hard")).unwrap();
    let req = request(&root, Mode::Copy, &["source"]);
    assert_eq!(root.transfer_preflight(&req).unwrap_err().0, 403);
    assert!(!temp.path().join("target/source").exists());
}

#[test]
fn transfer_target_symlinks_special_files_and_type_conflicts_are_skip_only() {
    let (temp, root) = fixture();
    std::os::unix::fs::symlink("../source/a.txt", temp.path().join("target/a.txt")).unwrap();
    let req = request(&root, Mode::Copy, &["source/a.txt"]);
    assert_eq!(root.transfer_preflight(&req).unwrap().items[0].status, "skip_only");
    std::fs::remove_file(temp.path().join("target/a.txt")).unwrap();
    let fifo = cs(temp.path().join("target/a.txt").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    assert_eq!(root.transfer_preflight(&req).unwrap().items[0].status, "skip_only");
    std::fs::write(temp.path().join("target/source"), b"file blocking directory").unwrap();
    let mut req = request(&root, Mode::Copy, &["source"]);
    assert_eq!(prepare(&root, &mut req).items[0].status, "skip_only");
    req.decisions.push(decision("target/source", Resolution::Overwrite));
    assert_eq!(root.transfer(&req).unwrap_err().0, 409);
    req.decisions[0].resolution = Resolution::Skip;
    assert_eq!(root.transfer(&req).unwrap().skipped, 1);
    assert_eq!(std::fs::read(temp.path().join("target/source")).unwrap(), b"file blocking directory");
}

#[test]
fn transfer_confirmation_token_safe_paths_and_known_decisions_are_required() {
    let (_temp, root) = fixture();
    let mut req = request(&root, Mode::Copy, &["source/a.txt"]);
    assert_eq!(root.transfer(&req).unwrap_err().0, 428);
    prepare(&root, &mut req);
    req.confirmed = false;
    assert_eq!(root.transfer(&req).unwrap_err().0, 400);
    req.confirmed = true;
    req.decisions.push(decision("target/unknown", Resolution::Skip));
    assert_eq!(root.transfer(&req).unwrap_err().0, 400);
    req.decisions.clear();
    req.items.push(req.items[0].clone());
    assert_eq!(root.transfer_preflight(&req).unwrap_err().0, 400);
    req.items.pop();
    for path in ["../escape", "/absolute", "a//b", "..", ".", "", "a\\b"] {
        req.items[0].path = path.into();
        assert_eq!(root.transfer_preflight(&req).unwrap_err().0, 400, "{path}");
    }
}

#[test]
fn transfer_cannot_paste_into_itself_or_descendant() {
    let (_temp, root) = fixture();
    let mut req = request(&root, Mode::Copy, &["source"]);
    req.destination = "source/nested".into();
    assert_eq!(prepare(&root, &mut req).items[0].status, "skip_only");
    assert_eq!(root.transfer(&req).unwrap_err().0, 409);
}

#[test]
fn transfer_finalize_failure_reports_unknown_commit_and_stops_remaining() {
    let (temp, root) = fixture();
    let mut req = request(&root, Mode::Move, &["source/a.txt", "source/nested/b.txt"]);
    prepare(&root, &mut req);
    root.fail_next_finalize();
    let report = root.transfer(&req).unwrap();
    assert_eq!((report.committed_unknown, report.failed), (1, 2));
    assert!(report.requires_reload);
    assert_eq!(report.items[0].status, "committed_unknown");
    assert_eq!(report.items[1].status, "not_attempted");
    assert_eq!(report.items[0].source, "source/a.txt");
    assert_eq!(report.items[0].destination, "target/a.txt");
    assert!(temp.path().join("target/a.txt").exists());
    assert!(!temp.path().join("source/a.txt").exists());
    assert!(temp.path().join("source/nested/b.txt").exists());
    assert!(!temp.path().join("target/b.txt").exists());
}

#[test]
fn transfer_limits_and_wire_shape() {
    let (temp, root) = fixture();
    File::create(temp.path().join("source/large")).unwrap().set_len(UPLOAD_LIMIT + 1).unwrap();
    let req = request(&root, Mode::Copy, &["source/large"]);
    assert_eq!(root.transfer_preflight(&req).unwrap().items[0].status, "skip_only");
    let mut req = request(&root, Mode::Copy, &["source/a.txt"]);
    let plan = prepare(&root, &mut req);
    let value = serde_json::to_value(plan).unwrap();
    assert_eq!(value.as_object().unwrap().len(), 2);
    assert_eq!(value["items"][0]["source"]["kind"], "file");
    assert_eq!(value["items"][0]["source"]["size"], 7);
    assert!(value["items"][0]["source"]["mtime"].is_i64());
    assert!(value["items"][0]["target"].is_null());
    let report = root.transfer(&req).unwrap();
    let value = serde_json::to_value(report).unwrap();
    assert_eq!(value.as_object().unwrap().len(), 5);
    assert_eq!(value["items"], json!([{"source": "source/a.txt", "destination": "target/a.txt", "kind": "file", "status": "completed"}]));
    req.items = vec![req.items[0].clone(); ITEM_LIMIT + 1];
    assert_eq!(root.transfer_preflight(&req).unwrap_err().0, 413);
}

#[test]
fn transfer_in_place_rejects_whole_batch_even_with_explicit_skip() {
    for mode in [Mode::Copy, Mode::Move] {
        let (temp, root) = fixture();
        let mut req = request(&root, mode, &["source/nested/b.txt", "source/a.txt"]);
        req.destination = "source".into();
        req.decisions.push(decision("source/a.txt", Resolution::Skip));
        let error = root.transfer_preflight(&req).unwrap_err();
        assert_eq!(error.0, 400);
        assert!(error.1.contains("原地"));
        req.token = Some(format!("{}.invalid", now_seconds()));
        assert_eq!(root.transfer(&req).unwrap_err().0, 400);
        assert!(!temp.path().join("source/b.txt").exists());
        assert_eq!(std::fs::read(temp.path().join("source/a.txt")).unwrap(), b"alpha\r\n");
        assert_eq!(std::fs::read(temp.path().join("source/nested/b.txt")).unwrap(), b"beta");
    }
}
