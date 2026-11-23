//! Deliberately restricted to the standard, single data-volume layout. Never initialize
//! a supervisor, reconcile runs, create missing lockfiles, or sweep orphaned CAS files.
use mcs_backend::bridge::artifact::{
    safe_artifact_id, BridgeArtifactConfig, BridgeArtifactManager, BridgeArtifactManifest,
    BridgeInstallReceipt, MANAGED_JAR,
};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    error::Error,
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
type R<T> = Result<T, Box<dyn Error>>;
const JAR_MAX: u64 = 128 << 20;
fn present(p: &Path) -> R<bool> {
    match fs::symlink_metadata(p) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
fn checked(p: &Path, dir: bool) -> R<()> {
    if p.canonicalize()? != p || !(if dir { p.is_dir() } else { p.is_file() }) {
        return Err(format!("unexpected path/type: {}", p.display()).into());
    }
    Ok(())
}
fn bytes(p: &Path, max: u64) -> R<Vec<u8>> {
    checked(p, false)?;
    let mut b = Vec::new();
    File::open(p)?.take(max + 1).read_to_end(&mut b)?;
    if b.len() as u64 > max {
        return Err("file over size limit".into());
    }
    Ok(b)
}
fn hash(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
fn lock(p: PathBuf) -> R<File> {
    checked(&p, false)?;
    let f = File::open(&p)?;
    f.try_lock()
        .map_err(|_| format!("offline lock unavailable: {}", p.display()))?;
    Ok(f)
}
fn catalog(store: &Path) -> R<BTreeMap<String, BridgeArtifactManifest>> {
    let mut all = BTreeMap::new();
    let dir = store.join("manifests");
    checked(&dir, true)?;
    checked(&store.join("objects"), true)?;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let m: BridgeArtifactManifest = serde_json::from_slice(&bytes(&path, 65536)?)?;
        m.validate(JAR_MAX)?;
        if path.file_name() != Some(format!("{}.json", m.artifact_id).as_ref()) || all.len() >= 4096
        {
            return Err("unexpected manifest name/count".into());
        }
        all.insert(m.artifact_id.clone(), m);
    }
    Ok(all)
}
fn receipts(
    root: &Path,
    target: &BridgeArtifactManifest,
    all: &BTreeMap<String, BridgeArtifactManifest>,
) -> R<()> {
    for entry in fs::read_dir(root)? {
        let e = entry?;
        let d = e.path();
        if e.file_name() == ".mcs-supervisor.lock" {
            checked(&d, false)?;
            continue;
        }
        checked(&d, true)?;
        let mods = d.join("mods");
        let mcs = d.join(".mcs");
        for sub in [&mods, &mcs] {
            if present(sub)? {
                checked(sub, true)?
            }
        }
        if present(&mods.join(format!("{MANAGED_JAR}.disabled")))? {
            return Err(format!("unexpected disabled managed JAR: {}", d.display()).into());
        }
        let jar = mods.join(MANAGED_JAR);
        let receipt = mcs.join("bridge-install.json");
        if !present(&receipt)? && !present(&jar)? {
            continue;
        }
        let r: BridgeInstallReceipt = serde_json::from_slice(&bytes(&receipt, 65536)?)?;
        if r.artifact_id == target.artifact_id || r.sha256 == target.sha256 {
            return Err(format!("receipt reference: {}", receipt.display()).into());
        }
        let m = all.get(&r.artifact_id).ok_or("receipt artifact absent")?;
        if Some(r.instance_id.as_ref()) != d.file_name()
            || r.schema != 1
            || r.protocol != 1
            || r.mod_id != "mcs_bridge"
            || r.file != MANAGED_JAR
            || r.bridge_version != m.bridge_version
            || r.sha256 != m.sha256
            || r.size != m.size
            || hash(&bytes(&jar, JAR_MAX)?) != r.sha256
        {
            return Err(format!("inconsistent installation: {}", d.display()).into());
        }
    }
    Ok(())
}
fn write_backup(path: &Path, b: &[u8]) -> R<()> {
    let mut f = File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(b)?;
    f.sync_all()?;
    if bytes(path, b.len() as u64)? != b {
        return Err("backup verification failed".into());
    }
    Ok(())
}
fn offline(data: &Path) -> R<((File, File), Connection)> {
    checked(data, true)?;
    let store = data.join("bridge-artifacts");
    let root = data.join("instances");
    let db = data.join("state/mcs.sqlite3");
    checked(&store, true)?;
    checked(&root, true)?;
    checked(&db, false)?;
    let _db_lock = lock(db.with_extension("supervisor.lock"))?;
    let _root_lock = lock(root.join(".mcs-supervisor.lock"))?;
    let c = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let busy: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM runs WHERE ended_at IS NULL)
         OR EXISTS(SELECT 1 FROM instances WHERE recovery_required != 0)
         OR EXISTS(SELECT 1 FROM operations WHERE status != 'finished' OR cleanup != 'retained')",
        [],
        |r| r.get(0),
    )?;
    if busy {
        return Err("unclosed run, active operation or recovery required".into());
    }
    let container = mcs_backend::application::ApplicationConfig::from_env()?;
    let mut q = c.prepare("SELECT id,canonical_dir FROM instances")?;
    for row in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (id, path) = row?;
        if !safe_artifact_id(&id)
            || !(Path::new(&path) == root.join(&id)
                || Path::new(&path) == container.instances_root.join(&id))
        {
            return Err("nonstandard registered instance path".into());
        }
        checked(&root.join(id), true)?;
    }
    drop(q);
    Ok(((_db_lock, _root_lock), c))
}
pub(super) fn run(a: &[String]) -> R<()> {
    let [mode, data, id, sha] = a else {
        return Err(
            "retire-offline {check|apply} ABSOLUTE_DATA_ROOT ARTIFACT_ID EXPECTED_SHA256".into(),
        );
    };
    if !matches!(mode.as_str(), "check" | "apply") || !safe_artifact_id(id) {
        return Err("invalid retirement arguments".into());
    }
    let data = Path::new(data);
    let (_locks, _c) = offline(data)?;
    let store = data.join("bridge-artifacts");
    let root = data.join("instances");
    let mut all = catalog(&store)?;
    let m = all.get(id).ok_or("missing artifact")?;
    if sha != &m.sha256 {
        return Err("unexpected digest".into());
    }
    receipts(&root, m, &all)?;
    let obj = store.join("objects").join(format!("{sha}.jar"));
    let jar = bytes(&obj, JAR_MAX)?;
    m.verify_release(&jar)?;
    let mf = store.join("manifests").join(format!("{id}.json"));
    let manifest = bytes(&mf, 65536)?;
    if serde_json::from_slice::<BridgeArtifactManifest>(&manifest)? != *m {
        return Err("manifest changed".into());
    }
    if mode == "check" {
        println!("Eligible (offline snapshot only): {id} {sha}");
        return Ok(());
    }
    let backups = data.join("backups");
    checked(&backups, true)?;
    let dest = backups.join(format!("bridge-retire-{id}-{sha}"));
    fs::DirBuilder::new().mode(0o700).create(&dest)?;
    write_backup(&dest.join("manifest.json"), &manifest)?;
    write_backup(&dest.join(&m.file), &jar)?;
    File::open(&dest)?.sync_all()?;
    File::open(&backups)?.sync_all()?;
    let manager = BridgeArtifactManager::new(BridgeArtifactConfig::new(&store))?;
    if !manager.remove(id)? {
        return Err("not removed; inspect backup and store".into());
    }
    all.remove(id);
    if catalog(&store)? != all || present(&obj)? != all.values().any(|m| &m.sha256 == sha) {
        return Err("postcondition failed; retain backup and investigate".into());
    }
    println!(
        "Retired {id} {sha}; verified rollback pair: {}",
        dest.display()
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::{tempdir, TempDir};
    fn fixture() -> (TempDir, Vec<String>) {
        let t = tempdir().unwrap();
        let data = t.path();
        for d in [
            "state",
            "instances",
            "backups",
            "bridge-artifacts/manifests",
            "bridge-artifacts/objects",
        ] {
            fs::create_dir_all(data.join(d)).unwrap();
        }
        for l in [
            "instances/.mcs-supervisor.lock",
            "state/mcs.supervisor.lock",
        ] {
            File::create(data.join(l)).unwrap();
        }
        let db = Connection::open(data.join("state/mcs.sqlite3")).unwrap();
        db.execute_batch("CREATE TABLE instances(id,canonical_dir,recovery_required);CREATE TABLE runs(ended_at);CREATE TABLE operations(status,cleanup);").unwrap();
        let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::<u8>::new()));
        zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(br#"{"id":"mcs_bridge","version":"1.0"}"#)
            .unwrap();
        let jar = zip.finish().unwrap().into_inner();
        let sha = hash(&jar);
        let m = serde_json::json!({"schema":1,"artifact_id":"bridge-test","bridge_version":"1.0","protocol":1,"loader":"fabric","mc_versions":["1.20"],"loader_versions":["0.14"],"java_major":17,"sha256":sha,"size":jar.len(),"file":"test.jar"});
        fs::write(
            data.join("bridge-artifacts/manifests/bridge-test.json"),
            m.to_string(),
        )
        .unwrap();
        fs::write(
            data.join(format!("bridge-artifacts/objects/{sha}.jar")),
            jar,
        )
        .unwrap();
        let args = vec![
            "apply".into(),
            data.to_str().unwrap().into(),
            "bridge-test".into(),
            sha,
        ];
        (t, args)
    }
    #[test]
    fn locked_live_run_and_recovery_are_refused() {
        let (t, a) = fixture();
        for l in [
            "instances/.mcs-supervisor.lock",
            "state/mcs.supervisor.lock",
        ] {
            let _held = lock(t.path().join(l)).unwrap();
            assert!(run(&a).unwrap_err().to_string().contains("offline lock"));
        }
        let c = Connection::open(t.path().join("state/mcs.sqlite3")).unwrap();
        c.execute_batch("insert into runs values(NULL)").unwrap();
        assert!(run(&a).is_err());
        c.execute_batch("delete from runs;insert into instances values('i','/data/instances/i',1)")
            .unwrap();
        assert!(run(&a).is_err());
    }
    #[test]
    fn unregistered_id_or_sha_and_broken_receipts_block() {
        let (t, a) = fixture();
        let d = t.path().join("instances/unregistered/.mcs");
        fs::create_dir_all(&d).unwrap();
        for (id, sha) in [("bridge-test", "bad"), ("different", a[3].as_str())] {
            let r = serde_json::json!({"schema":1,"instance_id":"unregistered","artifact_id":id,"bridge_version":"1.0","mod_id":"mcs_bridge","protocol":1,"sha256":sha,"size":1,"file":MANAGED_JAR});
            fs::write(d.join("bridge-install.json"), r.to_string()).unwrap();
            assert!(run(&a)
                .unwrap_err()
                .to_string()
                .contains("receipt reference"));
        }
        fs::write(d.join("bridge-install.json"), "{}").unwrap();
        assert!(run(&a).is_err());
        assert_eq!(fs::read_dir(t.path().join("backups")).unwrap().count(), 0);
    }
    #[test]
    fn check_is_non_destructive_apply_is_restorable() {
        let (t, mut a) = fixture();
        let data = t.path();
        a[0] = "check".into();
        run(&a).unwrap();
        assert_eq!(fs::read_dir(data.join("backups")).unwrap().count(), 0);
        a[0] = "apply".into();
        run(&a).unwrap();
        let backup = fs::read_dir(data.join("backups"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let manager =
            BridgeArtifactManager::new(BridgeArtifactConfig::new(data.join("bridge-artifacts")))
                .unwrap();
        assert!(manager.list().unwrap().is_empty());
        assert_eq!(
            manager
                .import(backup.join("manifest.json"), backup.join("test.jar"))
                .unwrap()
                .sha256,
            a[3]
        );
        assert!(run(&a).is_err());
        assert_eq!(manager.list().unwrap().len(), 1);
    }
    #[test]
    fn bad_digest_or_unreadable_catalog_refused() {
        let (t, mut a) = fixture();
        let sha = a[3].clone();
        a[3] = "wrong".into();
        assert!(run(&a).is_err());
        a[3] = sha;
        fs::write(t.path().join("bridge-artifacts/manifests/bad.json"), "{}").unwrap();
        assert!(run(&a).is_err());
    }
}

/// Digest-pin release admission while the same supervisor/registry guards are held.
pub(super) async fn import(a: &[String]) -> R<()> {
    let [data, manifest, jar, id, sha] = a else {
        return Err("import-offline DATA MANIFEST JAR ID SHA256".into());
    };
    let data = Path::new(data);
    let (_locks, _c) = offline(data)?;
    let m: BridgeArtifactManifest = serde_json::from_slice(&bytes(Path::new(manifest), 65536)?)?;
    let config = super::managed_config(data).await?;
    m.validate(config.max_jar_bytes)?;
    if &m.artifact_id != id
        || &m.sha256 != sha
        || Path::new(jar).file_name() != Some(m.file.as_ref())
    {
        return Err("release pin mismatch".into());
    }
    let b = bytes(Path::new(jar), config.max_jar_bytes)?;
    m.verify_release(&b)?;
    // Import from a private copy of the verified bytes, not mutable build output.
    let t = tempfile::tempdir()?;
    let mf = t.path().join("manifest.json");
    let jf = t.path().join(&m.file);
    fs::write(&mf, serde_json::to_vec(&m)?)?;
    fs::write(&jf, b)?;
    let mgr = BridgeArtifactManager::new(config)?;
    if mgr.import(mf, jf)? != m {
        return Err("unexpected import result".into());
    }
    println!("Imported {id} {sha}");
    Ok(())
}

/// Replace only an explicitly pinned, registered, stopped, enabled installation.
pub(super) async fn upgrade(a: &[String]) -> R<()> {
    use mcs_backend::instance::{InstanceMetadata, InstanceState, ModpackInstanceManager};
    use std::sync::Arc;
    let [data, id, from, old_sha, to, new_sha] = a else {
        return Err("upgrade-offline DATA INSTANCE_ID OLD_ID OLD_SHA256 NEW_ID NEW_SHA256".into());
    };
    if ![id, from, to].iter().all(|x| safe_artifact_id(x)) || from == to {
        return Err("invalid upgrade IDs".into());
    }
    let data = Path::new(data);
    let (_locks, c) = offline(data)?;
    let (path, meta): (String, String) = c.query_row(
        "SELECT canonical_dir,metadata FROM instances WHERE id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut inst: InstanceMetadata = serde_json::from_str(&meta)?;
    if inst.id != *id
        || inst.instance_dir != Path::new(&path)
        || inst.launch_spec.working_dir != inst.instance_dir
        || inst.state != InstanceState::Stopped
        || inst.pid.is_some()
    {
        return Err("inconsistent or non-stopped registry entry".into());
    }
    inst.instance_dir = data.join("instances").join(id);
    inst.launch_spec.working_dir = inst.instance_dir.clone();
    // The persisted runtime path is in the container namespace. Only permit the
    // managed runtimes tree, never an instance-supplied executable or PATH fallback.
    let container = mcs_backend::application::ApplicationConfig::from_env()?;
    let rel = inst
        .launch_spec
        .java_path
        .strip_prefix(data.join("runtimes/java"))
        .or_else(|_| inst.launch_spec.java_path.strip_prefix(&container.java_roots[0]))?;
    if rel
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
        || !rel.ends_with("bin/java")
    {
        return Err("nonstandard Java path".into());
    }
    inst.launch_spec.java_path = data.join("runtimes/java").join(rel);
    checked(&inst.launch_spec.java_path, false)?;
    let mcs = inst.instance_dir.join(".mcs");
    checked(&mcs, true)?;
    checked(&inst.instance_dir.join("mods"), true)?;
    if present(&mcs.join("bridge-disabled"))? {
        return Err("disabled bridge; skipping upgrade".into());
    }
    let store = data.join("bridge-artifacts");
    let all = catalog(&store)?;
    let old = all.get(from).ok_or("old release missing")?;
    let new = all.get(to).ok_or("new release missing")?;
    if &old.sha256 != old_sha || &new.sha256 != new_sha {
        return Err("store pin mismatch".into());
    }
    let config = super::managed_config(data).await?;
    for m in [old, new] {
        m.validate(config.max_jar_bytes)?;
        m.verify_release(&bytes(
            &store.join("objects").join(format!("{}.jar", m.sha256)),
            config.max_jar_bytes,
        )?)?;
    }
    let artifacts = Arc::new(BridgeArtifactManager::new(config)?);
    let receipt = artifacts
        .inspect_installed(&inst)?
        .ok_or("not an existing managed installation")?;
    if receipt.artifact_id != *from || receipt.sha256 != *old_sha {
        return Err("old receipt changed".into());
    }
    let im = ModpackInstanceManager::new();
    im.restore_instance(inst.clone()).await?;
    let target = im.resolve_bridge_target(id).await?;
    if !new.is_compatible(&target) {
        return Err("target not compatible".into());
    }
    let backups = data.join("backups");
    checked(&backups, true)?;
    let dest = backups.join(format!("bridge-upgrade-{id}-{new_sha}"));
    fs::DirBuilder::new().mode(0o700).create(&dest)?;
    write_backup(
        &dest.join("bridge-install.json"),
        &bytes(&mcs.join("bridge-install.json"), 65536)?,
    )?;
    write_backup(
        &dest.join("manifest.json"),
        &bytes(&store.join("manifests").join(format!("{from}.json")), 65536)?,
    )?;
    write_backup(
        &dest.join(&old.file),
        &bytes(&inst.instance_dir.join("mods").join(MANAGED_JAR), JAR_MAX)?,
    )?;
    File::open(&dest)?.sync_all()?;
    File::open(&backups)?.sync_all()?;
    let got = im.install_bridge(id, artifacts.clone(), to, target).await?;
    if got.sha256 != *new_sha
        || got.artifact_id != *to
        || artifacts.inspect_installed(&inst)?.as_ref() != Some(&got)
    {
        return Err("installed pair did not verify".into());
    }
    println!("{id}: {from} {old_sha} -> {to} {new_sha}; verified; no game started");
    Ok(())
}
