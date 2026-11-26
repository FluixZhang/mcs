//! Backfill old validation installations off the HTTP executor. A verification
//! accepted during startup waits for this one task, not for every history poll.
use super::{
    library_index::{CacheStats, LibraryIndex},
    writer_lock, ROOT,
};
/// Call only while holding this lab's seed writer lock. The startup migration
/// and first provisioning operation share this gate, so an existing deployment
/// is backfilled even if a request wins the startup race. Never put a full
/// filesystem scan on the steady-state validation or stats path.
pub(crate) fn reconcile_index(lab: &Path) -> io::Result<()> {
    reconcile_index_with_instances(lab, None)
}
pub(crate) fn reconcile_index_with_instances(
    lab: &Path,
    instances_root: Option<&Path>,
) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    use std::sync::Mutex;
    static DONE: Mutex<Option<(PathBuf, u64, u64)>> = Mutex::new(None);
    let global = crate::foundation_cache::prepare_locked(lab)?;
    let index = LibraryIndex::open(&global)?;
    let meta = crate::instance::manager::open_directory_nofollow(&global.join("library-index"))?
        .metadata()?;
    let id = (lab.to_owned(), meta.dev(), meta.ino());
    if DONE.lock().unwrap().as_ref() != Some(&id) {
        let default_instances = lab.parent().map(|p| p.join("instances"));
        let target_instances = instances_root.or(default_instances.as_deref());
        index.reconcile_with_instances(lab, target_instances)?;
        *DONE.lock().unwrap() = Some(id);
    }
    Ok(())
}

use std::{
    fs, io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};
use tokio::sync::watch;

fn backfill(root: &Path, instances_root: Option<&Path>) -> io::Result<()> {
    let lab = root.join("bridge-validation");
    match fs::DirBuilder::new().mode(0o700).create(&lab) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    if lab.canonicalize()? != lab {
        return Err(io::Error::other("redirected lab directory"));
    }
    let _lock = writer_lock(&lab)?;
    reconcile_index_with_instances(&lab, instances_root)?;
    let stats = LibraryIndex::open(&root.join(ROOT))?.stats()?;
    tracing::info!(
        unique_files = stats.object_count,
        unique_bytes = stats.total_bytes,
        references = stats.reference_count,
        "Validation library index ready"
    );
    Ok(())
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn start(root: PathBuf) -> watch::Receiver<bool> {
    start_with_instances(root, None)
}

pub(crate) fn start_with_instances(
    root: PathBuf,
    instances_root: Option<PathBuf>,
) -> watch::Receiver<bool> {
    let (tx, rx) = watch::channel(false);
    tokio::spawn(async move {
        while !tx.is_closed() {
            let path = root.clone();
            let inst = instances_root.clone();
            match tokio::task::spawn_blocking(move || backfill(&path, inst.as_deref())).await {
                Ok(Ok(())) => {
                    let _ = tx.send(true);
                    break;
                }
                Ok(Err(e)) if e.kind() == io::ErrorKind::WouldBlock => {
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await
                }
                error => {
                    tracing::error!(?error, "Foundation cache migration/index unavailable; inspect both cache locations before retry");
                    break;
                }
            }
        }
    });
    rx
}

pub(crate) async fn stats(data_root: &Path, ready: bool) -> Option<CacheStats> {
    if !ready {
        return None;
    }
    let root = data_root.join(ROOT);
    tokio::task::spawn_blocking(move || {
        let stats = LibraryIndex::open(&root).and_then(|i| i.stats()).ok()?;
        stats.indexed_at_ms.map(|_| stats)
    })
    .await
    .ok()
    .flatten()
}
