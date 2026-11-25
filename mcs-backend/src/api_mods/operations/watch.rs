//! Independent, debounced filesystem observation. GETs never enqueue work.
//! Only stat signatures are observed; parsing/network work uses normal audited jobs.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

const MAX_ENTRIES: usize = 10_000;
const MAX_INSTANCES_PER_TICK: usize = 128;
const MAX_ACTIVE_AUTO: usize = 2;
pub(crate) const NAMESPACE: &str = "mod_watcher";
const INTERVAL_KEY: &str = "poll_interval_secs";
const DEFAULT_INTERVAL_SECS: u64 = 5;

pub(crate) fn schema() -> Vec<crate::config::ConfigFieldDef> {
    use crate::config::{ConfigFieldDef, ConfigFieldType, ConfigValue};
    vec![ConfigFieldDef {
        key: INTERVAL_KEY.into(), label: "模组目录检查间隔（秒）".into(),
        description: "后台检查 mods 目录的周期；调大可减少磁盘访问，但会延迟发现外部改动。下次检查时采用新值。".into(),
        field_type: ConfigFieldType::Integer { min: Some(1), max: Some(300) },
        default_value: ConfigValue::Integer(DEFAULT_INTERVAL_SECS as i64),
        requires_restart: false, group: "文件监测".into(),
    }]
}
async fn refresh_interval(timer: &mut tokio::time::Interval, store: &dyn crate::config::ConfigStore) {
    let Ok(value) = store.get(NAMESPACE, INTERVAL_KEY).await else { return };
    let Some(secs) = value.as_u64().filter(|n| (1..=300).contains(n)) else { return };
    let period = Duration::from_secs(secs);
    if period != timer.period() {
        *timer = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    }
}
const PROBE_CHANGED: &str = "directory changed during observation";
fn probe_error(error: std::io::Error) -> String {
    if error.kind()==std::io::ErrorKind::NotFound { PROBE_CHANGED.into() } else { error.to_string() }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Signature { digest: String, has_mods: bool }

fn signature(root: &std::path::Path) -> Result<Signature, String> {
    use crate::instance::manager::{open_directory_nofollow, open_relative};
    let root = open_directory_nofollow(root).map_err(probe_error)?;
    let stat = root.metadata().map_err(|e|e.to_string())?;
    let mut digest = Sha256::new();
    digest.update(stat.dev().to_le_bytes()); digest.update(stat.ino().to_le_bytes());
    let mods = match open_relative(&root, "mods".as_ref(), libc::O_RDONLY|libc::O_DIRECTORY|libc::O_NOFOLLOW) {
        Ok(file) => file,
        Err(error) if error.kind()==std::io::ErrorKind::NotFound => return Ok(Signature {digest:format!("{:x}",digest.finalize()),has_mods:false}),
        Err(error) => return Err(error.to_string()),
    };
    let stat = mods.metadata().map_err(|e|e.to_string())?;
    digest.update(stat.dev().to_le_bytes()); digest.update(stat.ino().to_le_bytes());
    let path = std::path::PathBuf::from(format!("/proc/self/fd/{}",mods.as_raw_fd()));
    let mut entries = Vec::new(); let mut has_mods = false;
    for entry in std::fs::read_dir(path).map_err(|e|e.to_string())? {
        if entries.len()>=MAX_ENTRIES { return Err("mods目录条目超过自动检测预算".into()); }
        let entry=entry.map_err(|e|e.to_string())?;
        let name=entry.file_name();
        let stat=std::fs::symlink_metadata(entry.path()).map_err(probe_error)?;
        has_mods |= name.to_str().is_some_and(|name|split_state(name).is_some());
        entries.push((name,stat));
    }
    entries.sort_by(|a,b|a.0.cmp(&b.0));
    for (name,stat) in entries {
        digest.update((name.as_bytes().len() as u64).to_le_bytes()); digest.update(name.as_bytes());
        for value in [stat.dev(),stat.ino(),stat.len(),stat.nlink(),stat.mode() as u64,stat.mtime() as u64,stat.mtime_nsec() as u64,stat.ctime() as u64,stat.ctime_nsec() as u64] { digest.update(value.to_le_bytes()); }
    }
    Ok(Signature {digest:format!("{:x}",digest.finalize()),has_mods})
}

#[derive(Default)]
struct Observed { last: String, pending: bool, stable: bool }
impl Observed {
    fn observe(&mut self, digest: &str) {
        if self.last != digest { self.last=digest.into(); self.pending=true; self.stable=false; }
        else { self.stable=true; }
    }
    fn eligible(&self) -> bool { self.pending && self.stable }
    fn submitted(&mut self) { self.pending=false; }
}

pub(crate) fn spawn(app: Weak<Application>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut timer=tokio::time::interval(Duration::from_secs(DEFAULT_INTERVAL_SECS));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut observed:HashMap<String,Observed>=HashMap::new();
        let mut errors:HashMap<String,String>=HashMap::new();
        let mut cursor=0usize;
        loop {
            timer.tick().await;
            let Some(app)=app.upgrade() else { break; };
            if app.is_closing() { break; }
            refresh_interval(&mut timer, app.config_store().as_ref()).await;
            let instances=match app.list().await { Ok(v)=>v,Err(_)=>continue };
            let live:HashSet<_>=instances.iter().map(|i|i.metadata.id.clone()).collect();
            observed.retain(|id,_|live.contains(id)); errors.retain(|id,_|live.contains(id));
            if instances.is_empty() { continue; }
            let ops=app.mod_operations();
            let mut active=instances.iter().filter(|i|ops.tasks.busy(&i.metadata.id)).count();
            let count=instances.len().min(MAX_INSTANCES_PER_TICK);
            for offset in 0..count {
                if app.is_closing() { break; }
                let instance=instances[(cursor+offset)%instances.len()].clone();
                if instance.last_error.as_deref().is_some_and(|e|e.starts_with("delete_pending:")) { continue; }
                let ctx=context_from_instance(instance);
                let root=ctx.dir.clone();
                let sample=match tokio::task::spawn_blocking(move ||signature(&root)).await {
                    Ok(Ok(sample))=>{errors.remove(&ctx.id);sample},
                    result=>{
                        let message=match result { Ok(Err(e))=>e,Err(e)=>e.to_string(),_=>unreachable!() };
                        if message==PROBE_CHANGED { continue; } // Discard a torn sample, never publish a partial inventory.
                        if errors.get(&ctx.id)!=Some(&message) { tracing::warn!(instance=%ctx.id,error=%message,"Automatic mod observation unavailable"); errors.insert(ctx.id.clone(),message); }
                        continue;
                    }
                };
                if observed.get(&ctx.id).is_none_or(|entry| entry.last != sample.digest) {
                    app.mod_status.inventory(&ctx.id);
                }
                if !observed.contains_key(&ctx.id) {
                    // Startup catches changes made while offline, but doesn't
                    // re-run analysis just because a previous analysis failed.
                    let pending=match ops.native.cache(&ctx,false).await {
                        Ok(Some(cache))=>cache.scanner.stale(&ctx.id,&ctx.mods_dir()).await.map(|s|s.stale).unwrap_or(false),
                        Ok(None)=>sample.has_mods,
                        Err(_)=>false,
                    };
                    observed.insert(ctx.id.clone(),Observed {last:sample.digest.clone(),pending,stable:false});
                    continue;
                }
                let entry=observed.get_mut(&ctx.id).unwrap(); entry.observe(&sample.digest);
                if !entry.eligible() || ops.tasks.busy(&ctx.id) || active>=MAX_ACTIVE_AUTO { continue; }
                // A managed mutation may already have completed its refresh.
                if matches!(ops.native.diagnostic(&ctx).await,Ok(Some(_))) { entry.submitted(); continue; }
                match app.request_mod_operation(&ctx.id,Kind::Diagnose,"filesystem_change").await {
                    Ok(_)=>{entry.submitted();active+=1;},
                    Err(error)=>{
                        // Defer only a real admission race. Persistent storage or
                        // validation failures do not retry forever without change.
                        if !ops.tasks.busy(&ctx.id) {
                            entry.submitted();
                            tracing::warn!(instance=%ctx.id,error=%error,"Automatic mod refresh could not be admitted; explicit retry or another change required");
                        }
                    }
                }
            }
            cursor=(cursor+count)%instances.len();
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn watcher_interval_tracks_valid_edits_and_reset() {
        use crate::config::{ConfigStore, ConfigValue, InMemoryConfigStore};
        let store = InMemoryConfigStore::new();
        crate::api_ops::register_default_schemas(&store).await;
        let mut timer = tokio::time::interval(Duration::from_secs(42));
        assert!(store.set(NAMESPACE, INTERVAL_KEY, ConfigValue::Integer(0)).await.is_err());
        store.set(NAMESPACE, INTERVAL_KEY, ConfigValue::Integer(12)).await.unwrap();
        refresh_interval(&mut timer, &store).await;
        assert_eq!(timer.period(), Duration::from_secs(12));
        store.reset(NAMESPACE, INTERVAL_KEY).await.unwrap();
        refresh_interval(&mut timer, &store).await;
        assert_eq!(timer.period(), Duration::from_secs(DEFAULT_INTERVAL_SECS));
    }
    #[test]
    fn changes_debounce_and_failed_work_is_not_automatically_retried() {
        let mut state=Observed {last:"first".into(),pending:false,stable:false};
        state.observe("second"); assert!(!state.eligible());
        state.observe("third"); assert!(!state.eligible());
        state.observe("third"); assert!(state.eligible());
        state.submitted();
        for _ in 0..5 {state.observe("third");assert!(!state.eligible());}
        state.observe("fourth");state.observe("fourth");assert!(state.eligible());
    }
    #[test]
    fn signatures_detect_add_change_disable_delete_and_do_not_read_jars() {
        let temp=tempfile::tempdir().unwrap(); let root=temp.path();
        let missing=signature(root).unwrap(); assert!(!missing.has_mods);
        std::fs::create_dir(root.join("mods")).unwrap();
        let empty=signature(root).unwrap();assert_ne!(missing,empty);
        std::fs::write(root.join("mods/a.jar"),b"not a ZIP").unwrap();
        let added=signature(root).unwrap();assert!(added.has_mods);assert_ne!(empty,added);
        std::fs::write(root.join("mods/a.jar"),b"changed bytes").unwrap();
        let changed=signature(root).unwrap();assert_ne!(added,changed);
        std::fs::rename(root.join("mods/a.jar"),root.join("mods/a.jar.disabled")).unwrap();
        let disabled=signature(root).unwrap();assert_ne!(changed,disabled);
        std::fs::remove_file(root.join("mods/a.jar.disabled")).unwrap();
        assert_eq!(signature(root).unwrap(),empty);
    }
    #[test]
    fn observation_never_follows_a_mods_symlink() {
        let root=tempfile::tempdir().unwrap();let outside=tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(),root.path().join("mods")).unwrap();
        assert!(signature(root.path()).is_err());
    }
}
