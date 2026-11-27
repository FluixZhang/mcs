//! Validation lab disk usage accounting (`(dev, ino)`-deduplicated), safe manual
//! & automatic cleanup, retention eviction, and startup orphan sweep.

use super::{failure, library_index::LibraryIndex, seed, valid_build, Error, Lab, Target};
use crate::application::Application;
use crate::bridge::manual_validation::valid_mc;
use crate::foundation_cache::ROOT as FOUNDATION_ROOT;
use axum::{extract::State, http::StatusCode, Json};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

const MAX_SCAN_ENTRIES: usize = 500_000;
const MAX_SCAN_DEPTH: usize = 40;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct FilesystemUsage {
    pub(super) total_bytes: u64,
    pub(super) available_bytes: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct FoundationCacheView {
    pub(super) object_count: usize,
    pub(super) total_bytes: u64,
    pub(super) reference_count: usize,
    pub(super) indexed_at_ms: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct SeedStorageItem {
    pub(super) loader: String,
    pub(super) mc_version: String,
    pub(super) loader_version: String,
    pub(super) logical_bytes: u64,
    pub(super) unique_bytes: u64,
    pub(super) modified_at_ms: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct SeedsStorage {
    pub(super) count: usize,
    pub(super) logical_bytes: u64,
    pub(super) unique_bytes: u64,
    pub(super) shared_bytes: u64,
    pub(super) items: Vec<SeedStorageItem>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct WorkDirItem {
    pub(super) name: String,
    pub(super) retained: bool,
    pub(super) mc_version: Option<String>,
    pub(super) loader: Option<String>,
    pub(super) loader_version: Option<String>,
    pub(super) run_id: Option<String>,
    pub(super) bytes: u64,
    pub(super) modified_at_ms: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct WorkDirsStorage {
    pub(super) count: usize,
    pub(super) retained_count: usize,
    pub(super) orphaned_count: usize,
    pub(super) total_bytes: u64,
    pub(super) items: Vec<WorkDirItem>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct RuntimeItem {
    pub(super) name: String,
    pub(super) bytes: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct RuntimesStorage {
    pub(super) count: usize,
    pub(super) total_bytes: u64,
    pub(super) items: Vec<RuntimeItem>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct CandidatesStorage {
    pub(super) count: usize,
    pub(super) total_bytes: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct LabStorage {
    pub(super) filesystem: FilesystemUsage,
    pub(super) total_lab_unique_bytes: u64,
    pub(super) foundation_cache: FoundationCacheView,
    pub(super) seeds: SeedsStorage,
    pub(super) work_dirs: WorkDirsStorage,
    pub(super) runtimes: RuntimesStorage,
    pub(super) candidates: CandidatesStorage,
    pub(super) journal_bytes: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct LabStorageSummary {
    pub(super) total_lab_unique_bytes: u64,
    pub(super) seeds_count: usize,
    pub(super) seeds_unique_bytes: u64,
    pub(super) work_dirs_count: usize,
    pub(super) retained_work_dirs_count: usize,
    pub(super) work_dirs_bytes: u64,
    pub(super) runtimes_count: usize,
    pub(super) runtimes_bytes: u64,
}

impl LabStorage {
    pub(super) fn summary(&self) -> LabStorageSummary {
        LabStorageSummary {
            total_lab_unique_bytes: self.total_lab_unique_bytes,
            seeds_count: self.seeds.count,
            seeds_unique_bytes: self.seeds.unique_bytes,
            work_dirs_count: self.work_dirs.count,
            retained_work_dirs_count: self.work_dirs.retained_count,
            work_dirs_bytes: self.work_dirs.total_bytes,
            runtimes_count: self.runtimes.count,
            runtimes_bytes: self.runtimes.total_bytes,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CleanupScope {
    WorkDirs,
    OrphanedWorkDirs,
    SelectedWorkDirs,
    Seeds,
    SelectedSeeds,
    Runtimes,
    AllLab,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CleanupRequest {
    pub(super) scope: CleanupScope,
    #[serde(default)]
    pub(super) mc_version: Option<String>,
    #[serde(default)]
    pub(super) loader: Option<String>,
    #[serde(default)]
    pub(super) targets: Vec<Target>,
    #[serde(default)]
    pub(super) work_dir_names: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct CleanupResponse {
    pub(super) removed_seeds: usize,
    pub(super) removed_work_dirs: usize,
    pub(super) removed_runtimes: usize,
    pub(super) freed_bytes: u64,
    pub(super) storage: LabStorage,
}

#[derive(Deserialize)]
struct RetainedMarker {
    #[serde(default)]
    mc_version: Option<String>,
    #[serde(default)]
    loader: Option<String>,
    #[serde(default)]
    loader_version: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    retained_at_ms: Option<i64>,
}

fn mtime_ms(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn filesystem_usage(path: &Path) -> FilesystemUsage {
    let Ok(cstr) = CString::new(path.as_os_str().as_bytes()) else {
        return FilesystemUsage::default();
    };
    let mut buf = std::mem::MaybeUninit::uninit();
    if unsafe { libc::statvfs(cstr.as_ptr(), buf.as_mut_ptr()) } < 0 {
        return FilesystemUsage::default();
    }
    let v = unsafe { buf.assume_init() };
    FilesystemUsage {
        total_bytes: (v.f_blocks as u64).saturating_mul(v.f_frsize as u64),
        available_bytes: (v.f_bavail as u64).saturating_mul(v.f_frsize as u64),
    }
}

/// Collect `(dev, ino)` pairs of immutable objects currently in `server-foundation/library-cache`
/// so seed files hard-linked to the shared cache are accounted as `shared_bytes` and never
/// double-counted in `total_lab_unique_bytes`.
fn foundation_cache_inodes(data_root: &Path) -> HashSet<(u64, u64)> {
    let mut inodes = HashSet::new();
    let cache_dir = data_root.join(FOUNDATION_ROOT).join("library-cache");
    let Ok(entries) = fs::read_dir(&cache_dir) else {
        return inodes;
    };
    for (idx, ent) in entries.enumerate() {
        if idx >= MAX_SCAN_ENTRIES {
            break;
        }
        let Ok(ent) = ent else { continue };
        let Ok(meta) = fs::symlink_metadata(ent.path()) else {
            continue;
        };
        if meta.is_file() {
            inodes.insert((meta.dev(), meta.ino()));
        }
    }
    inodes
}

struct TreeScanStats {
    logical_bytes: u64,
    unique_bytes: u64,
    shared_bytes: u64,
    newest_mtime_ms: i64,
}

fn scan_tree(
    root: &Path,
    cache_inodes: &HashSet<(u64, u64)>,
    lab_seen: &mut HashSet<(u64, u64)>,
    budget: &mut usize,
) -> TreeScanStats {
    let mut stats = TreeScanStats {
        logical_bytes: 0,
        unique_bytes: 0,
        shared_bytes: 0,
        newest_mtime_ms: 0,
    };
    let mut local_seen = HashSet::new();
    walk_tree(
        root,
        0,
        cache_inodes,
        &mut local_seen,
        lab_seen,
        budget,
        &mut stats,
    );
    stats
}

fn walk_tree(
    dir: &Path,
    depth: usize,
    cache_inodes: &HashSet<(u64, u64)>,
    local_seen: &mut HashSet<(u64, u64)>,
    lab_seen: &mut HashSet<(u64, u64)>,
    budget: &mut usize,
    stats: &mut TreeScanStats,
) {
    if depth > MAX_SCAN_DEPTH || *budget == 0 {
        return;
    }
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    stats.newest_mtime_ms = stats.newest_mtime_ms.max(mtime_ms(&meta));
    if !meta.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for ent in entries {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let Ok(ent) = ent else { continue };
        let path = ent.path();
        let Ok(m) = fs::symlink_metadata(&path) else {
            continue;
        };
        stats.newest_mtime_ms = stats.newest_mtime_ms.max(mtime_ms(&m));
        if m.is_dir() {
            walk_tree(
                &path,
                depth + 1,
                cache_inodes,
                local_seen,
                lab_seen,
                budget,
                stats,
            );
        } else if m.is_file() {
            let len = m.len();
            let key = (m.dev(), m.ino());
            stats.logical_bytes = stats.logical_bytes.saturating_add(len);
            if cache_inodes.contains(&key) {
                stats.shared_bytes = stats.shared_bytes.saturating_add(len);
            } else {
                if local_seen.insert(key) {
                    if m.nlink() == 1 {
                        stats.unique_bytes = stats.unique_bytes.saturating_add(len);
                    } else if lab_seen.contains(&key) {
                        stats.shared_bytes = stats.shared_bytes.saturating_add(len);
                    } else {
                        stats.unique_bytes = stats.unique_bytes.saturating_add(len);
                    }
                }
                lab_seen.insert(key);
            }
        }
    }
}

fn scan_plain_dir_bytes(
    dir: &Path,
    lab_seen: &mut HashSet<(u64, u64)>,
    budget: &mut usize,
) -> (u64, i64) {
    let empty = HashSet::new();
    let stats = scan_tree(dir, &empty, lab_seen, budget);
    (stats.unique_bytes, stats.newest_mtime_ms)
}

fn valid_work_dir_name(name: &str) -> bool {
    name.starts_with("mcs-validation-")
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !name.contains("..")
}

fn valid_runtime_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !name.contains("..")
}

fn file_size_if_exists(path: &Path) -> u64 {
    fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .unwrap_or(0)
}

pub(super) fn scan_storage(data_root: &Path, journal_path: &Path, validation_active: bool) -> LabStorage {
    let mut storage = LabStorage {
        filesystem: filesystem_usage(data_root),
        ..Default::default()
    };

    // Foundation cache stats
    if let Ok(idx) = LibraryIndex::open(&data_root.join(FOUNDATION_ROOT)) {
        if let Ok(stats) = idx.stats() {
            storage.foundation_cache = FoundationCacheView {
                object_count: stats.object_count as usize,
                total_bytes: stats.total_bytes,
                reference_count: stats.reference_count as usize,
                indexed_at_ms: stats.indexed_at_ms.and_then(|v| i64::try_from(v).ok()),
            };
        }
    }

    let cache_inodes = foundation_cache_inodes(data_root);
    let mut lab_seen: HashSet<(u64, u64)> = HashSet::new();
    let mut budget = MAX_SCAN_ENTRIES;
    let lab = data_root.join("bridge-validation");

    // 1. Seeds: bridge-validation/seeds/<loader>/<mc>/<build>
    let seeds_root = lab.join("seeds");
    if let Ok(loaders) = fs::read_dir(&seeds_root) {
        for loader_ent in loaders.flatten() {
            let Some(loader) = loader_ent.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !super::sync_jobs::LOADERS.contains(&loader.as_str()) {
                continue;
            }
            let Ok(mcs) = fs::read_dir(loader_ent.path()) else {
                continue;
            };
            for mc_ent in mcs.flatten() {
                let Some(mc) = mc_ent.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if !valid_mc(&mc) {
                    continue;
                }
                let Ok(builds) = fs::read_dir(mc_ent.path()) else {
                    continue;
                };
                for build_ent in builds.flatten() {
                    let Some(build) = build_ent.file_name().to_str().map(str::to_owned) else {
                        continue;
                    };
                    if build.starts_with('.') || !valid_build(&build) {
                        continue;
                    }
                    let path = build_ent.path();
                    let Ok(meta) = fs::symlink_metadata(&path) else {
                        continue;
                    };
                    if !meta.is_dir() {
                        continue;
                    }
                    let stats = scan_tree(&path, &cache_inodes, &mut lab_seen, &mut budget);
                    storage.seeds.count += 1;
                    storage.seeds.logical_bytes =
                        storage.seeds.logical_bytes.saturating_add(stats.logical_bytes);
                    storage.seeds.unique_bytes =
                        storage.seeds.unique_bytes.saturating_add(stats.unique_bytes);
                    storage.seeds.shared_bytes =
                        storage.seeds.shared_bytes.saturating_add(stats.shared_bytes);
                    storage.seeds.items.push(SeedStorageItem {
                        loader: loader.clone(),
                        mc_version: mc.clone(),
                        loader_version: build,
                        logical_bytes: stats.logical_bytes,
                        unique_bytes: stats.unique_bytes,
                        modified_at_ms: stats.newest_mtime_ms.max(mtime_ms(&meta)),
                    });
                }
            }
        }
    }
    storage
        .seeds
        .items
        .sort_by(|a, b| b.modified_at_ms.cmp(&a.modified_at_ms));

    // 2. Work dirs: bridge-validation/work/mcs-validation-*
    let work_root = lab.join("work");
    if let Ok(entries) = fs::read_dir(&work_root) {
        for ent in entries.flatten() {
            let Some(name) = ent.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_work_dir_name(&name) {
                continue;
            }
            let path = ent.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_dir() {
                continue;
            }
            let marker_path = path.join(".mcs-retained.json");
            let marker: Option<RetainedMarker> = fs::symlink_metadata(&marker_path)
                .ok()
                .filter(|m| m.is_file() && m.len() <= 16 * 1024)
                .and_then(|_| fs::read(&marker_path).ok())
                .and_then(|bytes| serde_json::from_slice(&bytes).ok());
            let retained = marker.is_some();
            let (bytes, newest) = scan_plain_dir_bytes(&path, &mut lab_seen, &mut budget);
            let modified_at_ms = marker
                .as_ref()
                .and_then(|m| m.retained_at_ms)
                .unwrap_or_else(|| newest.max(mtime_ms(&meta)));
            storage.work_dirs.count += 1;
            if retained {
                storage.work_dirs.retained_count += 1;
            } else if !validation_active {
                storage.work_dirs.orphaned_count += 1;
            }
            storage.work_dirs.total_bytes = storage.work_dirs.total_bytes.saturating_add(bytes);
            storage.work_dirs.items.push(WorkDirItem {
                name,
                retained,
                mc_version: marker.as_ref().and_then(|m| m.mc_version.clone()),
                loader: marker.as_ref().and_then(|m| m.loader.clone()),
                loader_version: marker.as_ref().and_then(|m| m.loader_version.clone()),
                run_id: marker.as_ref().and_then(|m| m.run_id.clone()),
                bytes,
                modified_at_ms,
            });
        }
    }
    storage
        .work_dirs
        .items
        .sort_by(|a, b| b.modified_at_ms.cmp(&a.modified_at_ms));

    // 3. Runtimes: bridge-validation/runtimes/*
    let runtimes_root = lab.join("runtimes");
    if let Ok(entries) = fs::read_dir(&runtimes_root) {
        for ent in entries.flatten() {
            let Some(name) = ent.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_runtime_name(&name) {
                continue;
            }
            let path = ent.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_dir() {
                continue;
            }
            let (bytes, _) = scan_plain_dir_bytes(&path, &mut lab_seen, &mut budget);
            storage.runtimes.count += 1;
            storage.runtimes.total_bytes = storage.runtimes.total_bytes.saturating_add(bytes);
            storage.runtimes.items.push(RuntimeItem { name, bytes });
        }
    }
    storage.runtimes.items.sort_by(|a, b| a.name.cmp(&b.name));

    // 4. Lab-only candidates: bridge-validation/candidates
    let candidates_root = lab.join("candidates");
    if fs::symlink_metadata(&candidates_root)
        .map(|m| m.is_dir())
        .unwrap_or(false)
    {
        if let Ok(manifests) = fs::read_dir(candidates_root.join("manifests")) {
            storage.candidates.count = manifests
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
                .count();
        }
        let (bytes, _) = scan_plain_dir_bytes(&candidates_root, &mut lab_seen, &mut budget);
        storage.candidates.total_bytes = bytes;
    }

    // 5. Validation journal SQLite + WAL/SHM
    let mut journal_bytes = file_size_if_exists(journal_path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = journal_path.as_os_str().to_os_string();
        os.push(suffix);
        journal_bytes = journal_bytes.saturating_add(file_size_if_exists(Path::new(&os)));
    }
    storage.journal_bytes = journal_bytes;

    storage.total_lab_unique_bytes = storage
        .seeds
        .unique_bytes
        .saturating_add(storage.work_dirs.total_bytes)
        .saturating_add(storage.runtimes.total_bytes)
        .saturating_add(storage.candidates.total_bytes)
        .saturating_add(storage.journal_bytes);

    storage
}

fn remove_seed_dir_locked(data_root: &Path, target: &Target) -> io::Result<(bool, u64)> {
    let lab = data_root.join("bridge-validation");
    let seed_dir = lab
        .join("seeds")
        .join(&target.loader)
        .join(&target.mc_version)
        .join(&target.loader_version);
    let meta = match fs::symlink_metadata(&seed_dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((false, 0)),
        Err(e) => return Err(e),
    };
    if !meta.is_dir() {
        return Ok((false, 0));
    }
    let cache_inodes = foundation_cache_inodes(data_root);
    let mut seen = HashSet::new();
    let mut budget = MAX_SCAN_ENTRIES;
    let unique_bytes = scan_tree(&seed_dir, &cache_inodes, &mut seen, &mut budget).unique_bytes;
    fs::remove_dir_all(&seed_dir)?;
    // Prune empty parent directories (<mc> then <loader>) without failing if non-empty.
    if let Some(mc_dir) = seed_dir.parent() {
        let _ = fs::remove_dir(mc_dir);
        if let Some(loader_dir) = mc_dir.parent() {
            let _ = fs::remove_dir(loader_dir);
        }
    }
    if let Ok(index) = LibraryIndex::open(&data_root.join(FOUNDATION_ROOT)) {
        let _ = index.remove_seed_refs(&target.loader, &target.mc_version, &target.loader_version);
    }
    Ok((true, unique_bytes))
}

fn remove_work_dir(data_root: &Path, name: &str) -> io::Result<(bool, u64)> {
    if !valid_work_dir_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid work dir name",
        ));
    }
    let path = data_root.join("bridge-validation").join("work").join(name);
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((false, 0)),
        Err(e) => return Err(e),
    };
    if !meta.is_dir() {
        return Ok((false, 0));
    }
    let mut seen = HashSet::new();
    let mut budget = MAX_SCAN_ENTRIES;
    let (bytes, _) = scan_plain_dir_bytes(&path, &mut seen, &mut budget);
    fs::remove_dir_all(&path)?;
    Ok((true, bytes))
}

/// Remove a single target's prepared seed after its verification finishes.
pub(super) async fn cleanup_seed_after_target(app: &Application, target: &Target) {
    let data_root = app.config().data_root().to_path_buf();
    let target = target.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let lab = data_root.join("bridge-validation");
        if !lab.is_dir() {
            return;
        }
        let Ok(_lock) = seed::writer_lock(&lab) else {
            return;
        };
        if let Err(err) = remove_seed_dir_locked(&data_root, &target) {
            tracing::warn!(%err, loader = %target.loader, mc = %target.mc_version, build = %target.loader_version, "failed to clean up seed after target");
        }
    })
    .await;
}

/// Remove a batch of seeds after an auto-match job finishes (`after_job` policy).
pub(super) async fn cleanup_seeds_batch(app: &Application, targets: Vec<Target>) {
    if targets.is_empty() {
        return;
    }
    let data_root = app.config().data_root().to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        let lab = data_root.join("bridge-validation");
        if !lab.is_dir() {
            return;
        }
        let Ok(_lock) = seed::writer_lock(&lab) else {
            return;
        };
        for target in &targets {
            let _ = remove_seed_dir_locked(&data_root, target);
        }
    })
    .await;
}

/// Evict oldest retained seeds when `max_retained_seeds > 0` under `retain` policy.
pub(super) async fn enforce_seed_retention_cap(app: &Application, max_retained_seeds: usize) {
    if max_retained_seeds == 0 {
        return;
    }
    let data_root = app.config().data_root().to_path_buf();
    let journal_path = app
        .config()
        .database_path
        .with_file_name("bridge-validation.sqlite3");
    let _ = tokio::task::spawn_blocking(move || {
        let lab = data_root.join("bridge-validation");
        if !lab.is_dir() {
            return;
        }
        let Ok(_lock) = seed::writer_lock(&lab) else {
            return;
        };
        let storage = scan_storage(&data_root, &journal_path, false);
        if storage.seeds.items.len() <= max_retained_seeds {
            return;
        }
        // Items are sorted newest-first; evict from the tail (oldest first).
        for item in &storage.seeds.items[max_retained_seeds..] {
            let target = Target {
                mc_version: item.mc_version.clone(),
                loader: item.loader.clone(),
                loader_version: item.loader_version.clone(),
            };
            let _ = remove_seed_dir_locked(&data_root, &target);
        }
    })
    .await;
}

/// Evict oldest retained failed work dirs beyond `max_retained_work_dirs`.
pub(super) async fn enforce_retained_work_dir_cap(
    app: &Application,
    max_retained_work_dirs: usize,
) {
    let data_root = app.config().data_root().to_path_buf();
    let journal_path = app
        .config()
        .database_path
        .with_file_name("bridge-validation.sqlite3");
    let _ = tokio::task::spawn_blocking(move || {
        let storage = scan_storage(&data_root, &journal_path, false);
        let retained: Vec<&WorkDirItem> = storage
            .work_dirs
            .items
            .iter()
            .filter(|w| w.retained)
            .collect();
        if retained.len() <= max_retained_work_dirs {
            return;
        }
        // Sorted newest-first; remove oldest excess retained dirs.
        for item in &retained[max_retained_work_dirs..] {
            let _ = remove_work_dir(&data_root, &item.name);
        }
    })
    .await;
}

/// Sweep stale staging temp dirs (`.seed-install-*`, `.seed-publish-*`) and
/// orphaned non-retained `work/mcs-validation-*` left behind by abrupt crashes.
pub(super) fn sweep_orphans_sync(data_root: &Path) -> (usize, usize) {
    let lab = data_root.join("bridge-validation");
    if !lab.is_dir() {
        return (0, 0);
    }
    let Ok(_lock) = seed::writer_lock(&lab) else {
        return (0, 0);
    };
    let mut removed_staging = 0usize;
    let mut removed_work = 0usize;

    let seeds_root = lab.join("seeds");
    if let Ok(loaders) = fs::read_dir(&seeds_root) {
        for loader_ent in loaders.flatten() {
            let Ok(mcs) = fs::read_dir(loader_ent.path()) else {
                continue;
            };
            for mc_ent in mcs.flatten() {
                let Ok(entries) = fs::read_dir(mc_ent.path()) else {
                    continue;
                };
                for ent in entries.flatten() {
                    let Some(name) = ent.file_name().to_str().map(str::to_owned) else {
                        continue;
                    };
                    if name.starts_with(".seed-install-") || name.starts_with(".seed-publish-") {
                        let path = ent.path();
                        if fs::symlink_metadata(&path)
                            .map(|m| m.is_dir())
                            .unwrap_or(false)
                            && fs::remove_dir_all(&path).is_ok()
                        {
                            removed_staging += 1;
                        }
                    }
                }
            }
        }
    }

    let work_root = lab.join("work");
    if let Ok(entries) = fs::read_dir(&work_root) {
        for ent in entries.flatten() {
            let Some(name) = ent.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_work_dir_name(&name) {
                continue;
            }
            let path = ent.path();
            if !fs::symlink_metadata(&path)
                .map(|m| m.is_dir())
                .unwrap_or(false)
            {
                continue;
            }
            // Keep explicitly retained failure work dirs; sweep orphaned ones.
            if fs::symlink_metadata(path.join(".mcs-retained.json")).is_ok() {
                continue;
            }
            if fs::remove_dir_all(&path).is_ok() {
                removed_work += 1;
            }
        }
    }

    (removed_staging, removed_work)
}

fn has_orphans_to_sweep(data_root: &Path) -> bool {
    let lab = data_root.join("bridge-validation");
    if !lab.is_dir() {
        return false;
    }
    let seeds_root = lab.join("seeds");
    if let Ok(loaders) = fs::read_dir(&seeds_root) {
        for loader_ent in loaders.flatten() {
            if let Ok(mcs) = fs::read_dir(loader_ent.path()) {
                for mc_ent in mcs.flatten() {
                    if let Ok(entries) = fs::read_dir(mc_ent.path()) {
                        for ent in entries.flatten() {
                            if let Some(name) = ent.file_name().to_str() {
                                if name.starts_with(".seed-install-")
                                    || name.starts_with(".seed-publish-")
                                {
                                    return true;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let work_root = lab.join("work");
    if let Ok(entries) = fs::read_dir(&work_root) {
        for ent in entries.flatten() {
            let Some(name) = ent.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_work_dir_name(&name) {
                continue;
            }
            let path = ent.path();
            if fs::symlink_metadata(&path)
                .map(|m| m.is_dir())
                .unwrap_or(false)
                && fs::symlink_metadata(path.join(".mcs-retained.json")).is_err()
            {
                return true;
            }
        }
    }
    false
}

pub(super) fn spawn_startup_orphan_sweep(s: Arc<Lab>) {
    tokio::spawn(async move {
        // Wait for initial foundation cache backfill to finish so startup never contends
        // on `writer_lock(&lab)` with `foundation_cache::startup::start`.
        let mut ready = s.cache_ready.clone();
        let _ = ready.wait_for(|v| *v).await;
        let data_root = s.app.config().data_root().to_path_buf();
        let scan_root = data_root.clone();
        let has_orphans = tokio::task::spawn_blocking(move || has_orphans_to_sweep(&scan_root))
            .await
            .unwrap_or(false);
        if !has_orphans {
            return;
        }
        let Ok(_slot) = s.active.clone().try_acquire_owned() else {
            return;
        };
        if let Ok((staging, work)) =
            tokio::task::spawn_blocking(move || sweep_orphans_sync(&data_root)).await
        {
            if staging > 0 || work > 0 {
                tracing::info!(
                    removed_staging = staging,
                    removed_work_dirs = work,
                    "Swept orphaned bridge validation staging/work directories on startup"
                );
            }
        }
    });
}

pub(super) async fn summary_for(s: &Lab) -> LabStorageSummary {
    let data_root = s.app.config().data_root().to_path_buf();
    let journal_path = s
        .app
        .config()
        .database_path
        .with_file_name("bridge-validation.sqlite3");
    let active = s.active.available_permits() == 0;
    tokio::task::spawn_blocking(move || scan_storage(&data_root, &journal_path, active).summary())
        .await
        .unwrap_or_default()
}

pub(super) async fn get_storage(State(s): State<Arc<Lab>>) -> Result<Json<LabStorage>, Error> {
    let data_root = s.app.config().data_root().to_path_buf();
    let journal_path = s
        .app
        .config()
        .database_path
        .with_file_name("bridge-validation.sqlite3");
    let active = s.active.available_permits() == 0;
    let storage =
        tokio::task::spawn_blocking(move || scan_storage(&data_root, &journal_path, active))
            .await
            .map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE, "storage_scan_unavailable"))?;
    Ok(Json(storage))
}

pub(super) async fn cleanup(
    State(s): State<Arc<Lab>>,
    Json(req): Json<CleanupRequest>,
) -> Result<Json<CleanupResponse>, Error> {
    if let Some(loader) = &req.loader {
        if !super::sync_jobs::LOADERS.contains(&loader.as_str()) {
            return Err(failure(StatusCode::BAD_REQUEST, "invalid_cleanup_filter"));
        }
    }
    if let Some(mc) = &req.mc_version {
        if !valid_mc(mc) {
            return Err(failure(StatusCode::BAD_REQUEST, "invalid_cleanup_filter"));
        }
    }
    if req.scope == CleanupScope::SelectedSeeds {
        if req.targets.is_empty() {
            return Err(failure(StatusCode::BAD_REQUEST, "empty_cleanup_selection"));
        }
        for t in &req.targets {
            if !super::sync_jobs::LOADERS.contains(&t.loader.as_str())
                || !valid_mc(&t.mc_version)
                || !valid_build(&t.loader_version)
            {
                return Err(failure(StatusCode::BAD_REQUEST, "invalid_cleanup_target"));
            }
        }
    }
    if req.scope == CleanupScope::SelectedWorkDirs {
        if req.work_dir_names.is_empty() {
            return Err(failure(StatusCode::BAD_REQUEST, "empty_cleanup_selection"));
        }
        if req.work_dir_names.iter().any(|n| !valid_work_dir_name(n)) {
            return Err(failure(StatusCode::BAD_REQUEST, "invalid_work_dir_name"));
        }
    }

    let _slot = s
        .active
        .clone()
        .try_acquire_owned()
        .map_err(|_| failure(StatusCode::CONFLICT, "validation_in_progress"))?;

    let data_root = s.app.config().data_root().to_path_buf();
    let journal_path = s
        .app
        .config()
        .database_path
        .with_file_name("bridge-validation.sqlite3");

    let resp = tokio::task::spawn_blocking(move || -> Result<CleanupResponse, Error> {
        let lab = data_root.join("bridge-validation");
        let _lock = if lab.is_dir() {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            let file = loop {
                match seed::writer_lock(&lab) {
                    Ok(lock) => break lock,
                    Err(e)
                        if e.kind() == io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        return Err(failure(StatusCode::CONFLICT, "validation_lab_busy"));
                    }
                    Err(e) => {
                        tracing::warn!(%e, "could not lock validation lab for cleanup");
                        return Err(failure(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "cleanup_unavailable",
                        ));
                    }
                }
            };
            Some(file)
        } else {
            None
        };

        let mut removed_seeds = 0usize;
        let mut removed_work_dirs = 0usize;
        let mut removed_runtimes = 0usize;
        let mut freed_bytes = 0u64;

        let before = scan_storage(&data_root, &journal_path, false);

        match req.scope {
            CleanupScope::WorkDirs => {
                for w in &before.work_dirs.items {
                    if let Ok((true, bytes)) = remove_work_dir(&data_root, &w.name) {
                        removed_work_dirs += 1;
                        freed_bytes = freed_bytes.saturating_add(bytes);
                    }
                }
            }
            CleanupScope::OrphanedWorkDirs => {
                for w in before.work_dirs.items.iter().filter(|w| !w.retained) {
                    if let Ok((true, bytes)) = remove_work_dir(&data_root, &w.name) {
                        removed_work_dirs += 1;
                        freed_bytes = freed_bytes.saturating_add(bytes);
                    }
                }
            }
            CleanupScope::SelectedWorkDirs => {
                let mut seen_names = HashSet::new();
                for name in &req.work_dir_names {
                    if !seen_names.insert(name) {
                        continue;
                    }
                    if let Ok((true, bytes)) = remove_work_dir(&data_root, name) {
                        removed_work_dirs += 1;
                        freed_bytes = freed_bytes.saturating_add(bytes);
                    }
                }
            }
            CleanupScope::Seeds => {
                let filtered: Vec<Target> = before
                    .seeds
                    .items
                    .iter()
                    .filter(|s| {
                        req.mc_version
                            .as_deref()
                            .is_none_or(|mc| s.mc_version == mc)
                            && req.loader.as_deref().is_none_or(|l| s.loader == l)
                    })
                    .map(|s| Target {
                        mc_version: s.mc_version.clone(),
                        loader: s.loader.clone(),
                        loader_version: s.loader_version.clone(),
                    })
                    .collect();
                let unfiltered = req.mc_version.is_none() && req.loader.is_none();
                for t in &filtered {
                    if let Ok((true, bytes)) = remove_seed_dir_locked(&data_root, t) {
                        removed_seeds += 1;
                        freed_bytes = freed_bytes.saturating_add(bytes);
                    }
                }
                if unfiltered {
                    if let Ok(index) = LibraryIndex::open(&data_root.join(FOUNDATION_ROOT)) {
                        let _ = index.clear_all_seed_refs();
                    }
                }
            }
            CleanupScope::SelectedSeeds => {
                let mut seen_targets = HashSet::new();
                for t in &req.targets {
                    let key = (
                        t.mc_version.clone(),
                        t.loader.clone(),
                        t.loader_version.clone(),
                    );
                    if !seen_targets.insert(key) {
                        continue;
                    }
                    if let Ok((true, bytes)) = remove_seed_dir_locked(&data_root, t) {
                        removed_seeds += 1;
                        freed_bytes = freed_bytes.saturating_add(bytes);
                    }
                }
            }
            CleanupScope::Runtimes => {
                let runtimes_root = lab.join("runtimes");
                for rt in &before.runtimes.items {
                    let path = runtimes_root.join(&rt.name);
                    if fs::symlink_metadata(&path)
                        .map(|m| m.is_dir())
                        .unwrap_or(false)
                        && fs::remove_dir_all(&path).is_ok()
                    {
                        removed_runtimes += 1;
                        freed_bytes = freed_bytes.saturating_add(rt.bytes);
                    }
                }
            }
            CleanupScope::AllLab => {
                for w in &before.work_dirs.items {
                    if let Ok((true, bytes)) = remove_work_dir(&data_root, &w.name) {
                        removed_work_dirs += 1;
                        freed_bytes = freed_bytes.saturating_add(bytes);
                    }
                }
                for s in &before.seeds.items {
                    let t = Target {
                        mc_version: s.mc_version.clone(),
                        loader: s.loader.clone(),
                        loader_version: s.loader_version.clone(),
                    };
                    if let Ok((true, bytes)) = remove_seed_dir_locked(&data_root, &t) {
                        removed_seeds += 1;
                        freed_bytes = freed_bytes.saturating_add(bytes);
                    }
                }
                if let Ok(index) = LibraryIndex::open(&data_root.join(FOUNDATION_ROOT)) {
                    let _ = index.clear_all_seed_refs();
                }
                let runtimes_root = lab.join("runtimes");
                for rt in &before.runtimes.items {
                    let path = runtimes_root.join(&rt.name);
                    if fs::symlink_metadata(&path)
                        .map(|m| m.is_dir())
                        .unwrap_or(false)
                        && fs::remove_dir_all(&path).is_ok()
                    {
                        removed_runtimes += 1;
                        freed_bytes = freed_bytes.saturating_add(rt.bytes);
                    }
                }
            }
        }

        let after = scan_storage(&data_root, &journal_path, false);
        Ok(CleanupResponse {
            removed_seeds,
            removed_work_dirs,
            removed_runtimes,
            freed_bytes,
            storage: after,
        })
    })
    .await
    .map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE, "cleanup_unavailable"))??;

    let payload = serde_json::json!({
        "removed_seeds": resp.removed_seeds,
        "removed_work_dirs": resp.removed_work_dirs,
        "removed_runtimes": resp.removed_runtimes,
        "freed_bytes": resp.freed_bytes,
    });
    s.app.system_tasks().record_short(
        "bridge_lab_cleanup",
        "清理 Bridge 验证实验室存储",
        "succeeded",
        "completed",
        Some(payload),
        None,
        format!(
            "已清理：{} 个 Seed、{} 个工作目录、{} 个运行时，释放 {}",
            resp.removed_seeds,
            resp.removed_work_dirs,
            resp.removed_runtimes,
            crate::foundation_cache::format_bytes(resp.freed_bytes)
        ),
    );
    Ok(Json(resp))
}
