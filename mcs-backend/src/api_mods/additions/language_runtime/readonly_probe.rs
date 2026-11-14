//! Explicitly opted-in static audit only. No Application, ConfigStore or watchers.
use super::*;
use rusqlite::{Connection, DatabaseName, OpenFlags};

fn read_instance(database: &Path, id: &str) -> StoredInstance {
    assert!(database.is_absolute(), "audit DB path must be explicit and absolute");
    let parent = open_directory_nofollow(database.parent().expect("database parent required")).expect("audit DB parent is unsafe");
    let file = open_relative(&parent, database.file_name().expect("database filename required"), libc::O_RDONLY | libc::O_NONBLOCK).expect("audit DB open failed");
    require_single_link_regular(&file).expect("audit DB must be a single-link regular file");
    let mut uri = reqwest::Url::from_file_path(database).expect("audit DB URI failed");
    // immutable=1 would IGNORE live WAL frames and can return stale metadata.
    // SQLite's readonly_shm=1 instead opens the existing WAL shared-memory file
    // read-only too. If its state cannot be used without writes, fail closed.
    uri.set_query(Some("mode=ro&readonly_shm=1"));
    let connection = Connection::open_with_flags(uri.as_str(), OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .unwrap_or_else(|_| panic!("READ_ONLY SQLite open failed; no write fallback"));
    assert!(connection.is_readonly(DatabaseName::Main).expect("cannot verify READ_ONLY"));
    connection.busy_timeout(std::time::Duration::from_secs(2)).expect("cannot set bounded read wait");
    let mut query = connection.prepare("SELECT metadata, last_error, recovery_required FROM instances WHERE id = ?1 AND length(metadata) <= 1048576 AND coalesce(length(last_error), 0) <= 65536")
        .unwrap_or_else(|_| panic!("read-only instance query preparation failed"));
    assert!(query.readonly());
    let (metadata, last_error, recovery_required): (String, Option<String>, bool) = query.query_row([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap_or_else(|_| panic!("bounded read-only instance query failed; no migration or write fallback"));
    StoredInstance { metadata: serde_json::from_str(&metadata).unwrap_or_else(|_| panic!("stored instance metadata is invalid; contents suppressed")), last_error, recovery_required }
}

#[test]
#[ignore = "explicit READ_ONLY audit: requires MCS_LANGUAGE_READONLY_AUDIT=1 and explicit DB/INSTANCE/ROOT; never initializes Application"]
fn readonly_current_launch_spec_three_pass_audit() {
    assert_eq!(std::env::var("MCS_LANGUAGE_READONLY_AUDIT").as_deref(), Ok("1"), "explicit audit opt-in required");
    let database = std::path::PathBuf::from(std::env::var_os("MCS_LANGUAGE_AUDIT_DB").expect("explicit DB required"));
    let id = std::env::var("MCS_LANGUAGE_AUDIT_INSTANCE").expect("explicit instance id required");
    let expected_root = std::path::PathBuf::from(std::env::var_os("MCS_LANGUAGE_AUDIT_ROOT").expect("explicit root required"));
    let stored = read_instance(&database, &id);
    if let Ok(expected) = std::env::var("MCS_LANGUAGE_AUDIT_EXPECT_METADATA_SHA256") {
        assert!(format!("{:x}", Sha256::digest(serde_json::to_vec(&stored.metadata).unwrap())) == expected,
            "read-only metadata digest differs from the explicit fixture expectation");
    }
    assert!(stored.metadata.id == id, "stored identity mismatch");
    assert!(stored.metadata.instance_dir == expected_root, "namespace mismatch: configured instance_dir != explicit root; do not rewrite launch metadata");
    let root = open_directory_nofollow(&expected_root).expect("explicit root is unsafe or unavailable in this namespace");
    let mut previous = None;
    for pass in 1..=3 {
        audit::begin();
        let started = std::time::Instant::now();
        let result = collect(&stored, &root);
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        let trace = audit::end();
        let evidence = result.unwrap_or_else(|_| panic!("static evidence collection failed; no path/config dump"));
        let stable = previous.as_ref().is_none_or(|fingerprint| fingerprint == &evidence.fingerprint);
        let supported = !evidence.versions.is_empty();
        let byte_budget = 116 * 1024 * 1024 + 4 * 128 * 1024 + 134;
        println!("{}", serde_json::json!({"pass":pass,"versions":evidence.versions,"supported":supported,
            "fingerprint":evidence.fingerprint,"stable_fingerprint":stable,"elapsed_ms":elapsed_ms,
            "read_attempt_budget":134,"read_byte_budget":byte_budget,"budget":trace}));
        assert!(trace.read_attempts <= 134 && trace.bytes_read <= byte_budget, "read budget exceeded");
        assert!(stable, "selected runtime evidence changed between audit passes");
        previous = Some(evidence.fingerprint);
        assert!(read_instance(&database, &id) == stored, "stored launch context changed during read-only audit");
    }
}

#[test]
fn readonly_sqlite_probe_observes_current_wal_without_mutating_database_wal_or_shm() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("audit.sqlite3");
    let writer = Connection::open(&database).unwrap();
    writer.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE instances(id TEXT PRIMARY KEY, metadata TEXT, last_error TEXT, recovery_required INTEGER);").unwrap();
    let mut instance = StoredInstance {
        metadata: crate::instance::InstanceMetadata {
            id:"fixture".into(), name:"before".into(), mc_version:"1.20.6".into(), loader:Some(ModLoaderType::NeoForge), loader_version:Some("20.6.144".into()),
            instance_dir:temp.path().into(), launch_spec:crate::installer::types::LaunchSpec { java_path:"/not-executed".into(), working_dir:temp.path().into(), jvm_args:vec![], env:Default::default() },
            jvm_options:None, state:crate::instance::InstanceState::Stopped, pid:None, modpack_info:None, created_at:"fixture".into(), updated_at:"fixture".into(),
        }, last_error:Some("not printed".into()), recovery_required:false,
    };
    writer.execute("INSERT INTO instances VALUES (?1,?2,?3,0)", rusqlite::params![instance.metadata.id, serde_json::to_string(&instance.metadata).unwrap(), instance.last_error]).unwrap();
    writer.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    instance.metadata.name = "current-uncheckpointed-wal-value".into();
    writer.execute("UPDATE instances SET metadata=?1 WHERE id='fixture'", [serde_json::to_string(&instance.metadata).unwrap()]).unwrap();
    let files = [database.clone(), database.with_file_name("audit.sqlite3-wal"), database.with_file_name("audit.sqlite3-shm")];
    let before: Vec<_> = files.iter().map(|path| std::fs::read(path).unwrap()).collect();
    // A same-process RW fixture connection shares SQLite's existing writable
    // ShmNode and would defeat this URI option. The real probe is a fresh process
    // with NO Application/SQLite writer, so exercise precisely that boundary.
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "api_mods::additions::language_runtime::readonly_probe::readonly_current_launch_spec_three_pass_audit", "--ignored", "--nocapture"])
        .env("MCS_LANGUAGE_READONLY_AUDIT", "1")
        .env("MCS_LANGUAGE_AUDIT_DB", &database).env("MCS_LANGUAGE_AUDIT_INSTANCE", "fixture")
        .env("MCS_LANGUAGE_AUDIT_ROOT", temp.path())
        .env("MCS_LANGUAGE_AUDIT_EXPECT_METADATA_SHA256", format!("{:x}", Sha256::digest(serde_json::to_vec(&instance.metadata).unwrap())))
        .output().unwrap();
    assert!(output.status.success(), "isolated readonly probe failed: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout).lines().filter(|line| line.starts_with('{')).count(), 3);
    for (path, bytes) in files.iter().zip(before) { assert!(std::fs::read(path).unwrap() == bytes, "READ_ONLY audit changed a SQLite file"); }
}
