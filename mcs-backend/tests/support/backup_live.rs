use super::*;
use std::{io::Write, process::Command};

fn env_path(key: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(key).unwrap_or_else(|| panic!("Set {key}"))).canonicalize().unwrap()
}

async fn boot(h: &Harness, id: &str, dir: &Path) {
    // Minecraft rotates latest.log on launch. Do not mistake the previous run for readiness.
    let log = dir.join("logs/latest.log");
    if log.exists() { fs::remove_file(&log).unwrap(); }
    h.action(id, "start", 200).await;
    tokio::time::timeout(Duration::from_secs(180), async {
        loop {
            let text = fs::read_to_string(&log).unwrap_or_default();
            if text.contains("Done (") { break; }
            let d = h.detail(id).await;
            assert!(matches!(d["metadata"]["state"].as_str(), Some("starting" | "running")), "{id}: {d}, {text}");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }).await.expect("Minecraft did not become ready");
}

async fn halt(h: &Harness, id: &str) {
    h.action(id, "stop", 200).await;
    tokio::time::timeout(Duration::from_secs(60), async {
        while h.detail(id).await["metadata"]["state"] != "stopped" { tokio::time::sleep(Duration::from_millis(300)).await; }
    }).await.expect("Minecraft did not stop");
}

async fn finished(h: &Harness, id: &str, accepted: Value, want: &str) {
    let op = accepted["operation_id"].as_str().expect("accepted operation");
    let path = format!("/api/instances/{id}/operations/{op}");
    tokio::time::timeout(Duration::from_secs(150), async {
        loop {
            let body = h.json(Method::GET, &path, None, 200).await;
            if body["operation"]["status"] == "finished" {
                assert_eq!(body["operation"]["result"]["code"],want,"{body}");
                assert!(!body["operation"]["logs"].as_array().unwrap().is_empty());
                assert!(!body["events"].as_array().unwrap().is_empty(),"{body}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }).await.expect("operation did not finish");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "requires real Minecraft 1.20.6 artifacts and a Java 21 runtime"]
async fn real_vanilla_and_neoforge_backup_restore() {
    let java = env_path("MCS_TEST_JAVA");
    let jar = env_path("MCS_TEST_VANILLA_JAR");
    let libraries = env_path("MCS_TEST_NEO_LIBRARIES");
    let mut fixture = Fixture::new();
    fixture.config.java_roots = vec![java.parent().unwrap().parent().unwrap().to_path_buf()];
    fixture.java = java;
    let h = fixture.open().await;
    for id in ["vanilla", "neoforge"] {
        let dir = fixture.config.instances_root.join(id);
        let mut registration = fixture.registration(id);
        registration["mc_version"] = json!("1.20.6");
        registration["max_memory_mb"] = json!(1536);
        fs::copy(&jar,dir.join("server.jar")).unwrap();
        let mut props = fs::OpenOptions::new().append(true).open(dir.join("server.properties")).unwrap();
        writeln!(props,"server-ip=127.0.0.1\nonline-mode=false\nview-distance=3\nsimulation-distance=3\nlevel-seed=2142").unwrap();
        if id == "neoforge" {
            assert!(Command::new("cp").arg("-R").arg(&libraries).arg(dir.join("libraries")).status().unwrap().success());
            registration["loader"] = json!("neoforge");
            registration["entrypoint"] = json!({"kind":"args_file", "path":"libraries/net/neoforged/neoforge/20.6.144/unix_args.txt"});
        }
        h.register(registration).await;
        boot(&h,id,&dir).await;
        verify_backup(&h,id,&dir).await;
        boot(&h,id,&dir).await;
        halt(&h,id).await;
        println!("PASS: {id} 1.20.6 real backup, restore and reload");
    }
    h.close().await;
}

async fn verify_backup(h: &Harness, id: &str, dir: &Path) {
    let base = format!("/api/instances/{id}/backups");
    let marker = dir.join("world/mcs-roundtrip.txt");
    fs::write(&marker,"before").unwrap();
    let accepted = h.json(Method::POST,&base,None,202).await;
    h.json(Method::POST,&base,None,409).await;
    finished(h,id,accepted,"succeeded").await;
    let backups = dir.join(".mcs/backup");
    let entry = fs::read_dir(&backups).unwrap().map(Result::unwrap).find(|e| e.path().extension().is_some_and(|ext| ext=="zip")).unwrap();
    let name = entry.file_name().into_string().unwrap();
    {
        let mut zip = zip::ZipArchive::new(fs::File::open(entry.path()).unwrap()).unwrap();
        assert!(zip.by_name("level.dat").is_ok());
        assert!(zip.by_name("world/level.dat").is_err());
    }
    let list = h.json(Method::GET,&base,None,200).await;
    assert_eq!(list["items"][0]["name"], name);
    assert!(list["total_bytes"].as_u64().unwrap() > 0);
    tokio::time::timeout(Duration::from_secs(10),async {
        loop {
            let log = fs::read_to_string(dir.join("logs/latest.log")).unwrap_or_default();
            if log.contains("Automatic saving is now enabled") && log.contains(&name) { break; }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }).await.expect("save-on / completion announcement did not reach game");
    let restore = format!("{base}/restore");
    let managed = json!({"name":name});
    h.json(Method::POST,&restore,Some(managed.clone()),409).await;
    halt(h,id).await;
    fs::write(&marker,"after").unwrap();
    let op = h.json(Method::POST,&restore,Some(managed),202).await;
    finished(h,id,op,"succeeded").await;
    assert_eq!(fs::read_to_string(&marker).unwrap(),"before");
    fs::copy(entry.path(),dir.join("external.zip")).unwrap();
    fs::remove_file(&marker).unwrap();
    let external = json!({"path":"external.zip"});
    let op = h.json(Method::POST,&restore,Some(external.clone()),202).await;
    finished(h,id,op,"succeeded").await;
    assert_eq!(fs::read_to_string(&marker).unwrap(),"before");
    fs::write(dir.join("external.zip"),"not a zip").unwrap();
    let op = h.json(Method::POST,&restore,Some(external),202).await;
    finished(h,id,op,"failed").await;
    assert_eq!(fs::read_to_string(&marker).unwrap(),"before");
    let op = h.json(Method::POST,&base,None,202).await;
    finished(h,id,op,"succeeded").await;
}
