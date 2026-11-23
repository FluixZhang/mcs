use std::{
    path::Path,
    process::{Command, Output, Stdio},
};

fn invoke(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mcs-backend"))
        .env_clear()
        .env("MCS_DATA_PATH", root)
        // Legacy per-path settings cannot redirect credentials elsewhere.
        .env("MCS_DATABASE_PATH", root.join("ignored.sqlite3"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn credentials(output: Output) -> (String, String) {
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut lines = stdout.lines();
    let name = lines.next().unwrap().strip_prefix("Username: ").unwrap();
    assert!(name.starts_with("admin-") && name.len() > 12);
    let password = lines.next().unwrap().strip_prefix("Password: ").unwrap();
    assert_eq!(password.len(), 43); // unpadded base64url of 256 random bits
    assert!(lines.next().is_none());
    (name.into(), password.into())
}

fn check_failure(output: Output) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("Password: "));
}

#[test]
fn generates_one_time_credentials_and_preserves_username_on_reset() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("primary");
    check_failure(invoke(&db, &["--reset-admin"]));
    let (username, first) = credentials(invoke(&db, &["--init-admin"]));
    assert!(db.join("state/mcs.sqlite3").is_file());
    assert!(!db.join("ignored.sqlite3").exists());
    check_failure(invoke(&db, &["--init-admin"]));
    check_failure(invoke(&db, &["--reset-admin", "admin"]));
    let (same_name, second) = credentials(invoke(&db, &["--reset-admin"]));
    assert_eq!(same_name, username);
    assert_ne!(first, second);
    let (other, third) = credentials(invoke(
        &temp.path().join("other"),
        &["--init-admin"],
    ));
    assert_ne!(other, username);
    assert_ne!(first, third);
}
