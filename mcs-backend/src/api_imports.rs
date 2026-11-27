//! Protected, actor-scoped archive analysis and durable installer coordination.
//!
//! Archives never come from request paths; analysis and installation share the
//! same service-owned bytes. Uploaded scripts are inspected as data, never
//! executed. All routes are mounted behind [`crate::auth::protected_router`],
//! requiring an online admin session, an exact `Origin` and `X-MCS-Request: 1`
//! for writes. Jobs are persisted atomically next to their archives and expired
//! or interrupted jobs are reconciled on startup.
mod archive;
mod remote;
mod worker;
mod java_runtime;
mod installation_operation;

use crate::application::Application;
use crate::auth::{self, Actor, Authenticator};
use crate::config::ConfigStore;
use crate::fetcher::{ArtifactCacheStore, ArtifactFetcher, DiskCasArtifactCache, ReqwestModpackFetcher};
use crate::instance::ModpackOriginInfo;
use crate::modpack::ModLoaderType;
use crate::jvm::{
    AdoptiumReleaseProvider, ArchiveDownloader, DefaultJvmRuleEngine, InMemoryJvmStore, JvmDownloader,
    JvmManager, JvmProbe, JvmReleaseProvider, JvmStore, SystemProcessProbe,
};
use axum::{
    body::Body,
    extract::{rejection::JsonRejection, ws::{Message, WebSocket, WebSocketUpgrade}, DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Write},
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::io::AsyncWriteExt;
use tokio::sync::{broadcast, Semaphore};

/// Transport safety ceiling. Config Store MB limits are enforced per request.
const UPLOAD_LIMIT: usize = 8192 * 1024 * 1024; // Transport safety ceiling; actual limit is Config Store MB.
/// JSON request bodies (remote import / installation) are capped at 64 KiB.
const JSON_BODY_LIMIT: usize = 64 * 1024;
/// A single upload must make progress and finish within this window.
const UPLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);
/// Retain at most 16 jobs; stored bytes are separately bounded by Config Store.
const MAX_JOBS: usize = 16;
/// Per-owner active-job ceiling, separate from the configured storage quota.
const MAX_ACTIVE_PER_OWNER: usize = 4;
const MAX_LOGS: usize = 500;
const TTL: u64 = 24 * 3600;
const USER_AGENT: &str = crate::fetcher::sources::UA.1;
/// Per-owner live-update fan-out capacity. A subscriber that falls further
/// behind than this is re-synchronized with a fresh `snapshot` frame.
const BROADCAST_CAPACITY: usize = 256;
/// Minimum spacing between coalesced `task` flushes (~5 frames/second).
const STREAM_FLUSH: Duration = Duration::from_millis(200);


mod coordinator;
mod handlers;
mod manual;
mod tasks;
mod types;

use coordinator::{
    cleanup_artifacts, import_http_client, load_jobs, private_dir, Coordinator, UploadGuard,
};
use handlers::{
    delete_import, get_import, get_installation, install, install_base, remote_import, upload,
};
use tasks::{enrich_metadata_task, list_tasks, task_snapshot, task_snapshots, tasks_stream};
pub(crate) use types::RemoteRequest;
use types::{
    epoch, evict_for_capacity, invalid, loader_slug, percent_decode, push_log, random_id, sweep,
    truncate, unavailable, valid_id, valid_name, validate_base, ApiError, ApiResult,
    BaseInstallInput, InstallInput, Record,
};

/// All endpoints share the same online admin/Origin/CSRF policy as instances.
/// The parent router mounts this; handlers only ever see service-owned paths.
pub fn router(app: Arc<Application>, authenticator: Arc<dyn Authenticator>, origin: String) -> Router {
    let data_root = app.config().data_root();
    let root = data_root.join("imports");
    private_dir(&root).expect("Cannot initialize private import storage");
    let root_meta = std::fs::symlink_metadata(&root).expect("import storage metadata");
    assert!(
        root_meta.file_type().is_dir(),
        "import storage root must be a real directory, not a symlink"
    );
    let jobs = load_jobs(&root);

    let config_store: Arc<dyn ConfigStore> = app.config_store();
    let cache = Arc::new(DiskCasArtifactCache::new(data_root.join("cache/cas")));
    let fetcher: Arc<dyn ArtifactFetcher> = Arc::new(ReqwestModpackFetcher::new(
        config_store.clone(),
        Some(cache as Arc<dyn ArtifactCacheStore>),
    ).with_foundation_data_root(data_root.to_path_buf()));
    let jvm_store: Arc<dyn JvmStore> = Arc::new(InMemoryJvmStore::new());
    let jvm_probe: Arc<dyn JvmProbe> = Arc::new(SystemProcessProbe::new());
    let jvm_release: Arc<dyn JvmReleaseProvider> = Arc::new(AdoptiumReleaseProvider::configured(config_store.clone()));
    let jvm_downloader: Arc<dyn JvmDownloader> = Arc::new(ArchiveDownloader::new());
    let runtimes_root = data_root.join("runtimes/java");
    // Shared manager used only to discover already-installed managed JVMs
    // into the shared store. Installation builds a per-job manager whose rule
    // engine is pinned to the Mojang-declared Java major (see worker.rs).
    let scan_manager = Arc::new(JvmManager::new(
        jvm_store.clone(),
        jvm_probe.clone(),
        Arc::new(DefaultJvmRuleEngine::new()),
        jvm_release.clone(),
        jvm_downloader.clone(),
        runtimes_root.clone(),
    ));
    {
        let scan_manager = scan_manager.clone();
        tokio::spawn(async move {
            scan_manager.scan_managed().await;
        });
    }

    let state = Arc::new(Coordinator {
        app,
        root,
        jobs: Mutex::new(jobs),
        broadcasts: Mutex::new(HashMap::new()),
        install_gate: Arc::new(Semaphore::new(1)),
        analysis_gate: Arc::new(Semaphore::new(2)),
        http: import_http_client(),
        fetcher,
        config_store,
        jvm_store,
        jvm_probe,
        jvm_release,
        jvm_downloader,
        runtimes_root,
    });
    {
        let mut jobs = state.jobs.lock().expect("import jobs");
        sweep(&mut jobs, &state.root);
        for (id, record) in jobs.iter() {
            state.persist(id, record).expect("Cannot recover import jobs");
        }
    }

    let routes = Router::new()
        .route("/api/instances/:id/java-runtime", get(java_runtime::info))
        .route("/api/instances/:id/java-runtime/recommended", post(java_runtime::apply))
        .route("/api/imports", post(upload).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)))
        .route("/api/imports/remote", post(remote_import))
        .route("/api/imports/:id", get(get_import).delete(delete_import))
        .route("/api/tasks", get(list_tasks))
        .route("/api/tasks/stream", get(tasks_stream))
        .route("/api/installations", post(install))
        .route("/api/installations/base", post(install_base))
        .route("/api/installations/:id", get(get_installation).delete(manual::cancel))
        .route("/api/installations/:id/resume", post(manual::resume))
        .route("/api/installations/:id/manual-mods", post(manual::upload_matching_limited).layer(DefaultBodyLimit::disable()))
        .route("/api/installations/:id/manual-mods/refresh", post(manual::refresh_links))
        .route("/api/installations/:id/manual-mods/sync-modrinth", post(manual::sync_modrinth))
        .route("/api/installations/:id/manual-mods/:file_id", post(manual::upload_limited).layer(DefaultBodyLimit::disable()))
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
        .with_state(state);
    auth::protected_router(routes, authenticator, origin)
}

#[cfg(test)]
mod tests;
