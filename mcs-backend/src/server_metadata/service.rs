//! Standalone `ServerMetadataService`: single-flight sync orchestration, cancellation
//! prior to commit, progress broadcast, snapshot reads, and SingleFlight on-demand
//! supplemental lookups.

use super::config::{read_feature_flags, FeatureFlags, UpstreamEndpoints};
use super::prism::{
    build_safe_http_client, check_commit, fetch_and_ingest_tarball, ArchiveLimits,
    CommitCheckResult,
};
use super::store::CatalogStore;
use super::types::*;
use super::upstream::{
    fetch_and_parse_mojang_detail, fetch_fabric_mc_loaders, fetch_fabric_server_json,
    sync_fabric_globals, sync_mojang,
};
use crate::config::ConfigStore;
use crate::secret::SecretStore;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, watch};

struct ActiveSyncHandle {
    run_id: String,
    cancelled: Arc<AtomicBool>,
    committed: Arc<AtomicBool>,
}

struct InFlightQuery {
    done_rx: watch::Receiver<Option<Result<(), MetadataError>>>,
}

pub struct ServerMetadataService {
    store: CatalogStore,
    config_store: Option<Arc<dyn ConfigStore>>,
    secret_store: Option<Arc<dyn SecretStore>>,
    endpoints_override: Option<UpstreamEndpoints>,
    archive_limits: ArchiveLimits,
    active_sync: Mutex<Option<ActiveSyncHandle>>,
    progress_tx: broadcast::Sender<SyncProgressEvent>,
    on_demand_inflight: Arc<Mutex<HashMap<String, InFlightQuery>>>,
}

impl ServerMetadataService {
    pub fn open(
        data_root: &Path,
        config_store: Option<Arc<dyn ConfigStore>>,
        secret_store: Option<Arc<dyn SecretStore>>,
    ) -> Result<Arc<Self>, MetadataError> {
        let store = CatalogStore::open(data_root)?;
        let (progress_tx, _) = broadcast::channel(256);
        Ok(Arc::new(Self {
            store,
            config_store,
            secret_store,
            endpoints_override: None,
            archive_limits: ArchiveLimits::default(),
            active_sync: Mutex::new(None),
            progress_tx,
            on_demand_inflight: Arc::new(Mutex::new(HashMap::new())),
        }))
    }

    /// Constructor for offline/hermetic unit tests with custom endpoints and archive limits.
    #[cfg(test)]
    pub fn open_for_test(
        data_root: &Path,
        endpoints: UpstreamEndpoints,
        archive_limits: ArchiveLimits,
    ) -> Result<Arc<Self>, MetadataError> {
        let store = CatalogStore::open(data_root)?;
        let (progress_tx, _) = broadcast::channel(256);
        Ok(Arc::new(Self {
            store,
            config_store: None,
            secret_store: None,
            endpoints_override: Some(endpoints),
            archive_limits,
            active_sync: Mutex::new(None),
            progress_tx,
            on_demand_inflight: Arc::new(Mutex::new(HashMap::new())),
        }))
    }

    pub fn store(&self) -> &CatalogStore {
        &self.store
    }

    pub async fn feature_flags(&self) -> FeatureFlags {
        read_feature_flags(self.config_store.as_deref()).await
    }

    pub async fn resolve_endpoints(&self) -> UpstreamEndpoints {
        if let Some(ep) = &self.endpoints_override {
            return ep.clone();
        }
        UpstreamEndpoints::resolve(
            self.config_store.as_deref(),
            self.secret_store.as_deref(),
        )
        .await
    }

    pub fn subscribe_progress(&self) -> broadcast::Receiver<SyncProgressEvent> {
        self.progress_tx.subscribe()
    }

    pub fn status(&self) -> Result<CatalogStatusSnapshot, MetadataError> {
        self.store.status_snapshot()
    }

    pub fn get_run(&self, run_id: &str) -> Result<Option<SyncRunRecord>, MetadataError> {
        self.store.get_sync_run(run_id)
    }

    pub fn active_run_id(&self) -> Option<String> {
        self.active_sync
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|h| h.run_id.clone()))
    }

    /// Start a full sync or join the currently active sync run (single-flight).
    /// Returns `(run_id, joined)`.
    pub fn start_sync(self: &Arc<Self>, trigger: &str) -> Result<(String, bool), MetadataError> {
        let mut guard = self
            .active_sync
            .lock()
            .map_err(|_| MetadataError::Storage("active_sync mutex poisoned".into()))?;
        if let Some(active) = guard.as_ref() {
            return Ok((active.run_id.clone(), true));
        }

        let run_id = crate::operation_id("meta-sync");
        let cancelled = Arc::new(AtomicBool::new(false));
        let committed = Arc::new(AtomicBool::new(false));

        let initial_run = SyncRunRecord {
            run_id: run_id.clone(),
            status: "running".into(),
            stage: "check_prism".into(),
            trigger: trigger.to_string(),
            started_at: now_unix_secs(),
            finished_at: None,
            bytes_read: 0,
            entries_read: 0,
            supplemental_fetched: 0,
            prism_not_modified: false,
            published_generation_id: None,
            error: None,
            summary_json: None,
        };
        self.store.save_sync_run(&initial_run)?;

        *guard = Some(ActiveSyncHandle {
            run_id: run_id.clone(),
            cancelled: cancelled.clone(),
            committed: committed.clone(),
        });
        drop(guard);

        let svc = self.clone();
        let rid = run_id.clone();
        let trig = trigger.to_string();
        tokio::spawn(async move {
            svc.execute_sync(rid, trig, cancelled, committed).await;
        });

        Ok((run_id, false))
    }

    /// Cancel an active sync run if it has not yet committed a new generation.
    pub fn cancel_sync(&self, run_id: &str) -> Result<SyncRunRecord, MetadataError> {
        let guard = self
            .active_sync
            .lock()
            .map_err(|_| MetadataError::Storage("active_sync mutex poisoned".into()))?;
        if let Some(active) = guard.as_ref().filter(|h| h.run_id == run_id) {
            if active.committed.load(Ordering::Acquire) {
                return Err(MetadataError::RunAlreadyCommitted(run_id.to_string()));
            }
            active.cancelled.store(true, Ordering::Release);
            drop(guard);
            if let Some(mut run) = self.store.get_sync_run(run_id)? {
                if run.status == "running" {
                    run.status = "cancelling".into();
                    let _ = self.store.save_sync_run(&run);
                }
                return Ok(run);
            }
            return Err(MetadataError::RunNotFound(run_id.to_string()));
        }
        drop(guard);

        match self.store.get_sync_run(run_id)? {
            Some(run) if run.status == "cancelled" => Ok(run),
            Some(_) => Err(MetadataError::RunAlreadyCommitted(run_id.to_string())),
            None => Err(MetadataError::RunNotFound(run_id.to_string())),
        }
    }

    fn emit(&self, event: SyncProgressEvent) {
        let _ = self.progress_tx.send(event);
    }

    async fn execute_sync(
        self: Arc<Self>,
        run_id: String,
        trigger: String,
        cancelled: Arc<AtomicBool>,
        committed: Arc<AtomicBool>,
    ) {
        let started_at = now_unix_secs();
        let bytes_counter = Arc::new(AtomicU64::new(0));
        let entries_counter = Arc::new(AtomicU64::new(0));
        let supp_counter = Arc::new(AtomicU64::new(0));

        let outcome = self
            .run_sync_inner(
                &run_id,
                &trigger,
                started_at,
                cancelled.clone(),
                committed.clone(),
                bytes_counter.clone(),
                entries_counter.clone(),
                supp_counter.clone(),
            )
            .await;

        if let Err(err) = outcome {
            let status = if matches!(err, MetadataError::Cancelled)
                || cancelled.load(Ordering::Acquire)
            {
                "cancelled"
            } else {
                "failed"
            };
            let msg = err.to_string();
            let final_run = SyncRunRecord {
                run_id: run_id.clone(),
                status: status.into(),
                stage: status.into(),
                trigger,
                started_at,
                finished_at: Some(now_unix_secs()),
                bytes_read: bytes_counter.load(Ordering::Acquire),
                entries_read: entries_counter.load(Ordering::Acquire),
                supplemental_fetched: supp_counter.load(Ordering::Acquire),
                prism_not_modified: false,
                published_generation_id: None,
                error: Some(msg.clone()),
                summary_json: None,
            };
            let _ = self.store.save_sync_run(&final_run);
            self.emit(SyncProgressEvent {
                run_id: run_id.clone(),
                status: status.into(),
                stage: status.into(),
                progress: 100.0,
                bytes_read: final_run.bytes_read,
                entries_read: final_run.entries_read,
                supplemental_fetched: final_run.supplemental_fetched,
                message: if status == "cancelled" {
                    "元数据同步已取消".into()
                } else {
                    format!("元数据同步失败：{msg}")
                },
                published_generation_id: None,
                prism_not_modified: false,
                error: Some(msg),
            });
        }

        if let Ok(mut guard) = self.active_sync.lock() {
            if guard.as_ref().is_some_and(|h| h.run_id == run_id) {
                *guard = None;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_sync_inner(
        &self,
        run_id: &str,
        trigger: &str,
        started_at: i64,
        cancelled: Arc<AtomicBool>,
        committed: Arc<AtomicBool>,
        bytes_counter: Arc<AtomicU64>,
        entries_counter: Arc<AtomicU64>,
        supp_counter: Arc<AtomicU64>,
    ) -> Result<(), MetadataError> {
        let endpoints = self.resolve_endpoints().await;
        let client = build_safe_http_client(&endpoints.user_agent)?;
        let active_gen = self.store.active_generation()?;
        let prev_prism = self.store.get_source_state(SOURCE_PRISM)?;
        let prev_mojang = self.store.get_source_state(SOURCE_MOJANG)?;
        let prev_fabric_loader = self.store.get_source_state(SOURCE_FABRIC_LOADER)?;
        let prev_fabric_installer = self.store.get_source_state(SOURCE_FABRIC_INSTALLER)?;
        let now = now_unix_secs();

        // Respect active Prism rate-limit backoff if we already have an active catalog.
        if active_gen.is_some() {
            if let Some(until) = prev_prism.as_ref().and_then(|s| s.retry_after_at) {
                if until > now {
                    return Err(MetadataError::RateLimited {
                        source_name: SOURCE_PRISM.into(),
                        retry_after_secs: (until - now) as u64,
                    });
                }
            }
        }

        self.emit(SyncProgressEvent {
            run_id: run_id.to_string(),
            status: "running".into(),
            stage: "check_prism".into(),
            progress: 5.0,
            bytes_read: 0,
            entries_read: 0,
            supplemental_fetched: 0,
            message: "正在检查 PrismLauncher/meta-launcher 最新提交".into(),
            published_generation_id: None,
            prism_not_modified: false,
            error: None,
        });

        let prism_check = match check_commit(
            &client,
            &endpoints,
            prev_prism.as_ref(),
            active_gen.is_some(),
        )
        .await
        {
            Ok(v) => v,
            Err(MetadataError::RateLimited {
                source_name,
                retry_after_secs,
            }) => {
                let _ = self.store.update_source_states(&[SourceStateRecord {
                    source_name: SOURCE_PRISM.into(),
                    etag: prev_prism.as_ref().and_then(|s| s.etag.clone()),
                    commit_sha: prev_prism.as_ref().and_then(|s| s.commit_sha.clone()),
                    fingerprint: prev_prism.as_ref().and_then(|s| s.fingerprint.clone()),
                    last_checked_at: Some(now_unix_secs()),
                    last_succeeded_at: prev_prism.as_ref().and_then(|s| s.last_succeeded_at),
                    retry_after_at: Some(now_unix_secs() + retry_after_secs as i64),
                    last_error: Some(format!("rate limited; retry after {retry_after_secs}s")),
                }]);
                return Err(MetadataError::RateLimited {
                    source_name,
                    retry_after_secs,
                });
            }
            Err(e) => {
                let _ = self.store.update_source_states(&[SourceStateRecord {
                    source_name: SOURCE_PRISM.into(),
                    etag: prev_prism.as_ref().and_then(|s| s.etag.clone()),
                    commit_sha: prev_prism.as_ref().and_then(|s| s.commit_sha.clone()),
                    fingerprint: prev_prism.as_ref().and_then(|s| s.fingerprint.clone()),
                    last_checked_at: Some(now_unix_secs()),
                    last_succeeded_at: prev_prism.as_ref().and_then(|s| s.last_succeeded_at),
                    retry_after_at: None,
                    last_error: Some(e.to_string()),
                }]);
                return Err(e);
            }
        };

        let (prism_not_modified, prism_sha, prism_etag) = match prism_check {
            CommitCheckResult::NotModified { etag, commit_sha } => (true, commit_sha, etag),
            CommitCheckResult::Updated { etag, commit_sha } => (false, commit_sha, etag),
        };

        if cancelled.load(Ordering::Acquire) {
            return Err(MetadataError::Cancelled);
        }

        // Prepare staging generation.
        let staging_gen_id = self.store.create_staging_generation()?;
        let guard_result = self
            .populate_and_commit_generation(
                run_id,
                trigger,
                started_at,
                staging_gen_id,
                active_gen.as_ref(),
                &client,
                &endpoints,
                prism_not_modified,
                &prism_sha,
                prism_etag.as_deref(),
                prev_mojang.as_ref(),
                prev_fabric_loader.as_ref(),
                prev_fabric_installer.as_ref(),
                cancelled,
                committed,
                bytes_counter,
                entries_counter,
                supp_counter,
            )
            .await;

        if guard_result.is_err() {
            let _ = self.store.abort_staging_generation(staging_gen_id);
        }
        guard_result
    }

    #[allow(clippy::too_many_arguments)]
    async fn populate_and_commit_generation(
        &self,
        run_id: &str,
        trigger: &str,
        started_at: i64,
        staging_gen_id: i64,
        active_gen: Option<&GenerationInfo>,
        client: &reqwest::Client,
        endpoints: &UpstreamEndpoints,
        prism_not_modified: bool,
        prism_sha: &str,
        prism_etag: Option<&str>,
        prev_mojang: Option<&SourceStateRecord>,
        prev_fabric_loader: Option<&SourceStateRecord>,
        prev_fabric_installer: Option<&SourceStateRecord>,
        cancelled: Arc<AtomicBool>,
        committed: Arc<AtomicBool>,
        bytes_counter: Arc<AtomicU64>,
        entries_counter: Arc<AtomicU64>,
        supp_counter: Arc<AtomicU64>,
    ) -> Result<(), MetadataError> {
        let mut prism_java_majors: HashMap<String, Vec<u32>> = HashMap::new();

        if prism_not_modified {
            let prev_gen_id = active_gen
                .map(|g| g.id)
                .ok_or(MetadataError::NotInitialized)?;
            self.emit(SyncProgressEvent {
                run_id: run_id.to_string(),
                status: "running".into(),
                stage: "check_prism".into(),
                progress: 25.0,
                bytes_read: 0,
                entries_read: 0,
                supplemental_fetched: 0,
                message: format!(
                    "Prism 归档未变化（304 / {}），继续核对 Mojang 与 Fabric 上游",
                    &prism_sha[..prism_sha.len().min(8)]
                ),
                published_generation_id: None,
                prism_not_modified: true,
                error: None,
            });
            let store_clone = self.store.clone();
            tokio::task::spawn_blocking(move || {
                store_clone.clone_prism_from_generation(prev_gen_id, staging_gen_id)
            })
            .await
            .map_err(|e| MetadataError::Storage(format!("clone prism failed: {e}")))??;
            // Reload prism_java_majors from previous active mc_detail.
            if let Ok(prev_details) = self.store.list_mc_details_map(prev_gen_id) {
                for (ver, d) in prev_details {
                    if let Some(raw) = d.prism_java_majors_json {
                        if let Ok(arr) = serde_json::from_str::<Vec<u32>>(&raw) {
                            prism_java_majors.insert(ver, arr);
                        }
                    }
                }
            }
        } else {
            self.emit(SyncProgressEvent {
                run_id: run_id.to_string(),
                status: "running".into(),
                stage: "stream_prism".into(),
                progress: 15.0,
                bytes_read: 0,
                entries_read: 0,
                supplemental_fetched: 0,
                message: format!(
                    "正在流式下载并校验 Prism 归档（{}）",
                    &prism_sha[..prism_sha.len().min(8)]
                ),
                published_generation_id: None,
                prism_not_modified: false,
                error: None,
            });

            let summary = fetch_and_ingest_tarball(
                client,
                endpoints,
                prism_sha,
                &self.store,
                staging_gen_id,
                self.archive_limits,
                cancelled.clone(),
                bytes_counter.clone(),
                entries_counter.clone(),
            )
            .await?;

            prism_java_majors = summary.prism_java_majors;
            let store_clone = self.store.clone();
            let releases = summary.releases;
            tokio::task::spawn_blocking(move || {
                for chunk in releases.chunks(250) {
                    store_clone.stage_releases(staging_gen_id, chunk)?;
                }
                Ok::<(), MetadataError>(())
            })
            .await
            .map_err(|e| MetadataError::Storage(format!("stage prism releases panicked: {e}")))??;

            self.emit(SyncProgressEvent {
                run_id: run_id.to_string(),
                status: "running".into(),
                stage: "verify_prism".into(),
                progress: 50.0,
                bytes_read: summary.compressed_bytes,
                entries_read: summary.entries_read,
                supplemental_fetched: 0,
                message: format!(
                    "Prism 归档校验完成（已读 {} 条目），开始同步 Mojang 清单",
                    summary.entries_read
                ),
                published_generation_id: None,
                prism_not_modified: false,
                error: None,
            });
        }

        if cancelled.load(Ordering::Acquire) {
            return Err(MetadataError::Cancelled);
        }

        // Load staged Prism MC and Fabric Loader releases so Mojang & Fabric Meta merge cleanly.
        let prism_mc_map: HashMap<String, ReleaseRecord> = self
            .store
            .list_releases_by_component(staging_gen_id, UID_MINECRAFT)?
            .into_iter()
            .map(|r| (r.version.clone(), r))
            .collect();
        let prism_loader_map: HashMap<String, ReleaseRecord> = self
            .store
            .list_releases_by_component(staging_gen_id, UID_FABRIC_LOADER)?
            .into_iter()
            .map(|r| (r.version.clone(), r))
            .collect();

        // Step 2: Mojang manifest & release details (Plan A).
        self.emit(SyncProgressEvent {
            run_id: run_id.to_string(),
            status: "running".into(),
            stage: "sync_mojang".into(),
            progress: 60.0,
            bytes_read: bytes_counter.load(Ordering::Acquire),
            entries_read: entries_counter.load(Ordering::Acquire),
            supplemental_fetched: supp_counter.load(Ordering::Acquire),
            message: "正在核对 Mojang 版本总清单与正式版服务端详情".into(),
            published_generation_id: None,
            prism_not_modified,
            error: None,
        });

        let mojang_res = sync_mojang(
            client,
            endpoints,
            &self.store,
            &prism_mc_map,
            &prism_java_majors,
            cancelled.clone(),
            supp_counter.clone(),
        )
        .await?;

        {
            let store_clone = self.store.clone();
            let releases = mojang_res.releases;
            let details = mojang_res.details;
            tokio::task::spawn_blocking(move || {
                for chunk in releases.chunks(250) {
                    store_clone.stage_releases(staging_gen_id, chunk)?;
                }
                for chunk in details.chunks(250) {
                    store_clone.stage_mc_details(staging_gen_id, chunk)?;
                }
                Ok::<(), MetadataError>(())
            })
            .await
            .map_err(|e| MetadataError::Storage(format!("stage mojang panicked: {e}")))??;
        }

        if cancelled.load(Ordering::Acquire) {
            return Err(MetadataError::Cancelled);
        }

        // Step 3: Fabric global loader & installer lists.
        self.emit(SyncProgressEvent {
            run_id: run_id.to_string(),
            status: "running".into(),
            stage: "sync_fabric".into(),
            progress: 82.0,
            bytes_read: bytes_counter.load(Ordering::Acquire),
            entries_read: entries_counter.load(Ordering::Acquire),
            supplemental_fetched: supp_counter.load(Ordering::Acquire),
            message: "正在同步 Fabric Loader 与 Installer 官方清单".into(),
            published_generation_id: None,
            prism_not_modified,
            error: None,
        });

        let fabric_res = sync_fabric_globals(
            client,
            endpoints,
            &self.store,
            &prism_loader_map,
            cancelled.clone(),
            supp_counter.clone(),
        )
        .await?;

        {
            let store_clone = self.store.clone();
            let loaders = fabric_res.loader_releases;
            let installers = fabric_res.installer_releases;
            tokio::task::spawn_blocking(move || {
                store_clone.stage_releases(staging_gen_id, &loaders)?;
                store_clone.stage_releases(staging_gen_id, &installers)?;
                Ok::<(), MetadataError>(())
            })
            .await
            .map_err(|e| MetadataError::Storage(format!("stage fabric panicked: {e}")))??;
        }

        // Check whether all global fingerprints and parser version are identical to active generation -> no-op 304 check.
        let unchanged = prism_not_modified
            && active_gen
                .is_some_and(|g| g.parser_version == PARSER_VERSION)
            && prev_mojang.and_then(|s| s.fingerprint.as_deref())
                == Some(mojang_res.fingerprint.as_str())
            && prev_fabric_loader.and_then(|s| s.fingerprint.as_deref())
                == Some(fabric_res.loader_fingerprint.as_str())
            && prev_fabric_installer.and_then(|s| s.fingerprint.as_deref())
                == Some(fabric_res.installer_fingerprint.as_str())
            && mojang_res.fetched_details == 0
            && fabric_res.checksums_fetched == 0;

        let now = now_unix_secs();
        let source_updates = vec![
            SourceStateRecord {
                source_name: SOURCE_PRISM.into(),
                etag: prism_etag.map(str::to_owned),
                commit_sha: Some(prism_sha.to_string()),
                fingerprint: Some(prism_sha.to_string()),
                last_checked_at: Some(now),
                last_succeeded_at: Some(now),
                retry_after_at: None,
                last_error: None,
            },
            SourceStateRecord {
                source_name: SOURCE_MOJANG.into(),
                etag: None,
                commit_sha: None,
                fingerprint: Some(mojang_res.fingerprint.clone()),
                last_checked_at: Some(now),
                last_succeeded_at: Some(now),
                retry_after_at: None,
                last_error: (mojang_res.failed_details > 0)
                    .then(|| format!("{} Mojang release detail(s) failed", mojang_res.failed_details)),
            },
            SourceStateRecord {
                source_name: SOURCE_FABRIC_LOADER.into(),
                etag: None,
                commit_sha: None,
                fingerprint: Some(fabric_res.loader_fingerprint.clone()),
                last_checked_at: Some(now),
                last_succeeded_at: Some(now),
                retry_after_at: None,
                last_error: None,
            },
            SourceStateRecord {
                source_name: SOURCE_FABRIC_INSTALLER.into(),
                etag: None,
                commit_sha: None,
                fingerprint: Some(fabric_res.installer_fingerprint.clone()),
                last_checked_at: Some(now),
                last_succeeded_at: Some(now),
                retry_after_at: None,
                last_error: None,
            },
        ];

        // Final cancellation barrier right before atomic commit.
        if cancelled.load(Ordering::Acquire) {
            return Err(MetadataError::Cancelled);
        }
        committed.store(true, Ordering::Release);

        let summary_json = serde_json::json!({
            "prism_not_modified": prism_not_modified,
            "unchanged": unchanged,
            "prism_sha": prism_sha,
            "mojang_fetched_details": mojang_res.fetched_details,
            "mojang_failed_details": mojang_res.failed_details,
            "fabric_installer_checksums_fetched": fabric_res.checksums_fetched,
        })
        .to_string();

        if unchanged {
            let active_id = active_gen.unwrap().id;
            let _ = self.store.abort_staging_generation(staging_gen_id);
            let final_run = SyncRunRecord {
                run_id: run_id.to_string(),
                status: "succeeded".into(),
                stage: "complete".into(),
                trigger: trigger.to_string(),
                started_at,
                finished_at: Some(now),
                bytes_read: bytes_counter.load(Ordering::Acquire),
                entries_read: entries_counter.load(Ordering::Acquire),
                supplemental_fetched: supp_counter.load(Ordering::Acquire),
                prism_not_modified: true,
                published_generation_id: Some(active_id),
                error: None,
                summary_json: Some(summary_json),
            };
            self.store.update_source_states(&source_updates)?;
            self.store.save_sync_run(&final_run)?;
            self.emit(SyncProgressEvent {
                run_id: run_id.to_string(),
                status: "succeeded".into(),
                stage: "complete".into(),
                progress: 100.0,
                bytes_read: final_run.bytes_read,
                entries_read: final_run.entries_read,
                supplemental_fetched: final_run.supplemental_fetched,
                message: format!("上游无变化，保留当前目录 Generation #{active_id}"),
                published_generation_id: Some(active_id),
                prism_not_modified: true,
                error: None,
            });
            return Ok(());
        }

        let final_run = SyncRunRecord {
            run_id: run_id.to_string(),
            status: "succeeded".into(),
            stage: "complete".into(),
            trigger: trigger.to_string(),
            started_at,
            finished_at: Some(now),
            bytes_read: bytes_counter.load(Ordering::Acquire),
            entries_read: entries_counter.load(Ordering::Acquire),
            supplemental_fetched: supp_counter.load(Ordering::Acquire),
            prism_not_modified,
            published_generation_id: Some(staging_gen_id),
            error: None,
            summary_json: Some(summary_json),
        };

        self.store.commit_generation(
            staging_gen_id,
            Some(prism_sha),
            Some(&mojang_res.fingerprint),
            Some(&fabric_res.loader_fingerprint),
            Some(&fabric_res.installer_fingerprint),
            &source_updates,
            &final_run,
        )?;

        self.emit(SyncProgressEvent {
            run_id: run_id.to_string(),
            status: "succeeded".into(),
            stage: "complete".into(),
            progress: 100.0,
            bytes_read: final_run.bytes_read,
            entries_read: final_run.entries_read,
            supplemental_fetched: final_run.supplemental_fetched,
            message: format!("已发布新的服务端版本元数据目录 Generation #{staging_gen_id}"),
            published_generation_id: Some(staging_gen_id),
            prism_not_modified,
            error: None,
        });
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Read & On-Demand SingleFlight Supplemental APIs
    // -------------------------------------------------------------------------

    pub fn active_generation(&self) -> Result<GenerationInfo, MetadataError> {
        self.store
            .active_generation()?
            .ok_or(MetadataError::NotInitialized)
    }

    pub fn open_generation(&self, generation_id: i64) -> Result<GenerationInfo, MetadataError> {
        self.store.open_generation(generation_id)
    }

    /// On-demand backfill of a single pending Mojang detail (e.g. a snapshot version under Plan A).
    pub async fn ensure_mc_detail(
        &self,
        generation_id: i64,
        mc_version: &str,
    ) -> Result<Option<(McDetailRecord, Option<AssetRecord>)>, MetadataError> {
        let existing = self.store.get_mc_detail(generation_id, mc_version)?;
        let Some((detail, asset)) = existing else {
            return Ok(None);
        };
        if detail.detail_status != "pending" {
            return Ok(Some((detail, asset)));
        }
        let Some(url) = detail.mojang_detail_url.clone() else {
            return Ok(Some((detail, asset)));
        };

        let key = format!("mojang_detail:{generation_id}:{mc_version}");
        let store = self.store.clone();
        let config_store = self.config_store.clone();
        let secret_store = self.secret_store.clone();
        let endpoints_override = self.endpoints_override.clone();
        let mc_owned = mc_version.to_string();
        let expected_sha1 = detail.mojang_detail_sha1.clone();
        let prism_java = detail.prism_java_majors_json.clone();
        self.run_singleflight(&key, move || async move {
            // Re-check after acquiring slot.
            if let Ok(Some((d, _))) = store.get_mc_detail(generation_id, &mc_owned) {
                if d.detail_status != "pending" {
                    return Ok(());
                }
            }
            let endpoints = Self::resolve_endpoints_from(
                endpoints_override.as_ref(),
                config_store.as_deref(),
                secret_store.as_deref(),
            )
            .await;
            let client = build_safe_http_client(&endpoints.user_agent)?;
            match fetch_and_parse_mojang_detail(
                &client,
                &mc_owned,
                &url,
                expected_sha1.as_deref(),
                prism_java,
                &endpoints.user_agent,
                endpoints.request_timeout,
            )
            .await
            {
                Ok(staged) => store.backfill_mc_detail(generation_id, &staged),
                Err((_, _, _, err_msg)) => Err(MetadataError::Upstream {
                    source_name: SOURCE_MOJANG.into(),
                    message: err_msg,
                }),
            }
        })
        .await?;

        self.store.get_mc_detail(generation_id, mc_version)
    }

    /// Read or refresh Fabric Meta `/v2/versions/loader/{mc}` with per-key SingleFlight.
    /// Does NOT create a new catalog generation.
    pub async fn get_or_fetch_fabric_mc_loaders(
        &self,
        mc_version: &str,
    ) -> Result<ProviderAnswerRecord, MetadataError> {
        let now = now_unix_secs();
        if let Some(existing) = self.store.get_provider_answer(
            PROVIDER_FABRIC,
            QUERY_FABRIC_MC_LOADERS,
            mc_version,
        )? {
            let fresh = existing.expires_at > now;
            let has_usable_payload =
                matches!(existing.status.as_str(), "listed" | "empty_or_unsupported");
            if fresh && has_usable_payload {
                return Ok(existing);
            }
            if existing.retry_after_at.is_some_and(|t| t > now) && has_usable_payload {
                return Ok(existing);
            }
        }

        let key = format!("fabric_mc_loaders:{mc_version}");
        let store = self.store.clone();
        let config_store = self.config_store.clone();
        let secret_store = self.secret_store.clone();
        let endpoints_override = self.endpoints_override.clone();
        let mc_owned = mc_version.to_string();
        let fetch_res = self
            .run_singleflight(&key, move || async move {
                // Re-check freshness in case leader just refreshed it.
                let now2 = now_unix_secs();
                if let Some(existing) = store.get_provider_answer(
                    PROVIDER_FABRIC,
                    QUERY_FABRIC_MC_LOADERS,
                    &mc_owned,
                )? {
                    if existing.expires_at > now2
                        && matches!(existing.status.as_str(), "listed" | "empty_or_unsupported")
                    {
                        return Ok(());
                    }
                }
                let endpoints = Self::resolve_endpoints_from(
                    endpoints_override.as_ref(),
                    config_store.as_deref(),
                    secret_store.as_deref(),
                )
                .await;
                let client = build_safe_http_client(&endpoints.user_agent)?;
                fetch_fabric_mc_loaders(&client, &endpoints, &store, &mc_owned).await?;
                Ok(())
            })
            .await;

        match self.store.get_provider_answer(
            PROVIDER_FABRIC,
            QUERY_FABRIC_MC_LOADERS,
            mc_version,
        )? {
            Some(ans) if matches!(ans.status.as_str(), "listed" | "empty_or_unsupported") => {
                // Return fresh or stale usable answer if fetch failed transiently?
                // Only if fetch succeeded or we had an unexpired usable answer; otherwise propagate error
                // when there is NO usable prior answer.
                match fetch_res {
                    Ok(_) => Ok(ans),
                    Err(error) => {
                        if ans.payload_json.is_some() {
                            Ok(ans)
                        } else {
                            Err(error)
                        }
                    }
                }
            }
            _ => Err(fetch_res.err().unwrap_or_else(|| MetadataError::Upstream {
                source_name: PROVIDER_FABRIC.into(),
                message: format!("no Fabric loader answer available for MC {mc_version}"),
            })),
        }
    }

    /// Read or refresh Fabric Meta `/v2/versions/loader/{mc}/{loader}/server/json` (SingleFlight).
    pub async fn get_or_fetch_fabric_server_json(
        &self,
        mc_version: &str,
        loader_version: &str,
    ) -> Result<ProviderAnswerRecord, MetadataError> {
        let query_key = format!("{mc_version}+{loader_version}");
        let now = now_unix_secs();
        if let Some(existing) = self.store.get_provider_answer(
            PROVIDER_FABRIC,
            QUERY_FABRIC_SERVER_JSON,
            &query_key,
        )? {
            if existing.expires_at > now
                && matches!(existing.status.as_str(), "listed" | "empty_or_unsupported")
            {
                return Ok(existing);
            }
        }

        let key = format!("fabric_server_json:{query_key}");
        let store = self.store.clone();
        let config_store = self.config_store.clone();
        let secret_store = self.secret_store.clone();
        let endpoints_override = self.endpoints_override.clone();
        let mc_owned = mc_version.to_string();
        let loader_owned = loader_version.to_string();
        let fetch_res = self
            .run_singleflight(&key, move || async move {
                let endpoints = Self::resolve_endpoints_from(
                    endpoints_override.as_ref(),
                    config_store.as_deref(),
                    secret_store.as_deref(),
                )
                .await;
                let client = build_safe_http_client(&endpoints.user_agent)?;
                fetch_fabric_server_json(
                    &client,
                    &endpoints,
                    &store,
                    &mc_owned,
                    &loader_owned,
                )
                .await?;
                Ok(())
            })
            .await;

        match self.store.get_provider_answer(
            PROVIDER_FABRIC,
            QUERY_FABRIC_SERVER_JSON,
            &query_key,
        )? {
            Some(ans) if matches!(ans.status.as_str(), "listed" | "empty_or_unsupported") => {
                Ok(ans)
            }
            _ => Err(fetch_res.err().unwrap_or_else(|| MetadataError::Upstream {
                source_name: PROVIDER_FABRIC.into(),
                message: format!("no Fabric server/json available for {query_key}"),
            })),
        }
    }

    async fn resolve_endpoints_from(
        endpoints_override: Option<&UpstreamEndpoints>,
        config_store: Option<&dyn ConfigStore>,
        secret_store: Option<&dyn SecretStore>,
    ) -> UpstreamEndpoints {
        if let Some(ep) = endpoints_override {
            return ep.clone();
        }
        UpstreamEndpoints::resolve(config_store, secret_store).await
    }

    /// Cancellation-safe, panic-safe SingleFlight:
    /// - The leader work runs on a detached `tokio::spawn` task so an aborted HTTP request
    ///   (e.g. browser `AbortController`) cannot cancel the in-flight entry and leave
    ///   subsequent callers permanently stuck.
    /// - A `Drop` guard always removes `key` from `on_demand_inflight` and publishes a
    ///   terminal value on the `watch` channel (eliminating both cancellation leaks and
    ///   `Notify` lost-wakeup races).
    async fn run_singleflight<F, Fut>(&self, key: &str, work: F) -> Result<(), MetadataError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(), MetadataError>> + Send + 'static,
    {
        let mut rx = {
            let mut map = self
                .on_demand_inflight
                .lock()
                .map_err(|_| MetadataError::Storage("singleflight mutex poisoned".into()))?;
            if let Some(existing) = map.get(key) {
                existing.done_rx.clone()
            } else {
                let (tx, rx) = watch::channel::<Option<Result<(), MetadataError>>>(None);
                map.insert(
                    key.to_string(),
                    InFlightQuery {
                        done_rx: rx.clone(),
                    },
                );
                let inflight = self.on_demand_inflight.clone();
                let owned_key = key.to_string();
                let fut = work();
                tokio::spawn(async move {
                    struct CleanupGuard {
                        inflight: Arc<Mutex<HashMap<String, InFlightQuery>>>,
                        key: String,
                        tx: watch::Sender<Option<Result<(), MetadataError>>>,
                        result: Option<Result<(), MetadataError>>,
                    }
                    impl Drop for CleanupGuard {
                        fn drop(&mut self) {
                            if let Ok(mut map) = self.inflight.lock() {
                                map.remove(&self.key);
                            }
                            let final_res = self.result.take().unwrap_or_else(|| {
                                Err(MetadataError::Storage(
                                    "singleflight background task aborted or panicked".into(),
                                ))
                            });
                            let _ = self.tx.send(Some(final_res));
                        }
                    }

                    let mut guard = CleanupGuard {
                        inflight,
                        key: owned_key,
                        tx,
                        result: None,
                    };
                    guard.result = Some(fut.await);
                });
                rx
            }
        };

        let res = match rx.wait_for(|v| v.is_some()).await {
            Ok(guard) => guard.as_ref().cloned().unwrap_or(Ok(())),
            Err(_) => Err(MetadataError::Storage(
                "singleflight channel closed unexpectedly".into(),
            )),
        };
        res
    }
}
