use crate::config::traits::ConfigStore;
use crate::fetcher::traits::ArtifactFetcher;
use crate::installer::paper::PaperPipeline;
use crate::installer::traits::{InstallStore, JobLogStore};
use crate::installer::types::*;
use crate::installer::vanilla::VanillaPipeline;
use crate::installer::curseforge::CurseForgePipeline;
use crate::jvm::manager::JvmManager;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::info;

pub struct InstallService {
    store: Arc<dyn InstallStore>,
    log_store: Arc<dyn JobLogStore>,
    config_store: Arc<dyn ConfigStore>,
    jvm_manager: Arc<JvmManager>,
    fetcher: Arc<dyn ArtifactFetcher>,
    staging_root: PathBuf,
    active_lock: Arc<Mutex<()>>,
}

impl InstallService {
    pub fn new(
        store: Arc<dyn InstallStore>,
        log_store: Arc<dyn JobLogStore>,
        config_store: Arc<dyn ConfigStore>,
        jvm_manager: Arc<JvmManager>,
        fetcher: Arc<dyn ArtifactFetcher>,
        staging_root: PathBuf,
    ) -> Self {
        Self {
            store,
            log_store,
            config_store,
            jvm_manager,
            fetcher,
            staging_root,
            active_lock: Arc::new(Mutex::new(())),
        }
    }

    /// 提交并以独占方式同步执行安装任务 (单任务独占模型，拒绝排队并发)
    pub async fn install(
        &self,
        req: InstallRequest,
        server_jar_override: Option<(String, String)>,
    ) -> Result<InstallResult, InstallerError> {
        self.install_with_progress(req, server_jar_override, None).await
    }

    /// 提交并以独占方式执行安装任务，支持通过 channel 实时广播细粒度下载与阶段进度
    pub async fn install_with_progress(
        &self,
        req: InstallRequest,
        server_jar_override: Option<(String, String)>,
        progress_tx: Option<ProgressSender>,
    ) -> Result<InstallResult, InstallerError> {
        let _guard = match self.active_lock.try_lock() {
            Ok(lock) => lock,
            Err(_) => {
                let active = self.store.get_active_job().await?.map(|j| j.job_id).unwrap_or_else(|| "unknown".into());
                return Err(InstallerError::ConflictBusy(active));
            }
        };

        // 再次核实数据库中是否有活跃任务
        if let Some(active) = self.store.get_active_job().await? {
            return Err(InstallerError::ConflictBusy(active.job_id));
        }

        let job_id = format!("job_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
        let staging_dir = self.staging_root.join(format!("staging_{}", job_id));

        let initial_record = InstallJobRecord {
            job_id: job_id.clone(),
            instance_id: req.instance_id.clone(),
            instance_name: req.instance_name.clone(),
            overall_status: JobStatus::Running,
            current_node: "resolving".to_string(),
            active_blocker: None,
            progress_percent: 10.0,
            transition_history: vec![StateTransitionRecord {
                from_node: "start".into(),
                to_node: "resolving".into(),
                reason: "Job initiated".into(),
                entered_at: chrono_like_now(),
                duration_ms: None,
            }],
            staging_dir: staging_dir.to_string_lossy().to_string(),
            created_at: chrono_like_now(),
            updated_at: chrono_like_now(),
            error_summary: None,
        };

        self.store.save_job(&initial_record).await?;
        info!("Started single-active installation job {} for instance {}", job_id, req.instance_id);

        let result = match &req.target {
            InstallTarget::Vanilla { mc_version } => {
                VanillaPipeline::execute(
                    &job_id,
                    &req,
                    mc_version,
                    &self.staging_root,
                    &self.jvm_manager,
                    self.fetcher.as_ref(),
                    self.config_store.as_ref(),
                    self.log_store.clone(),
                    server_jar_override,
                    progress_tx.clone(),
                )
                .await
            }
            InstallTarget::Paper { mc_version, build } => {
                PaperPipeline::execute(
                    &job_id,
                    &req,
                    mc_version,
                    *build,
                    &self.staging_root,
                    &self.jvm_manager,
                    self.fetcher.as_ref(),
                    self.config_store.as_ref(),
                    self.log_store.clone(),
                    None,
                    progress_tx.clone(),
                )
                .await
            }
            InstallTarget::CurseForge {
                mod_id,
                file_id,
                file_url,
            } => {
                CurseForgePipeline::execute(
                    &job_id,
                    &req,
                    *mod_id,
                    *file_id,
                    file_url.clone(),
                    &self.staging_root,
                    &self.jvm_manager,
                    self.fetcher.as_ref(),
                    self.config_store.as_ref(),
                    self.log_store.clone(),
                    progress_tx.clone(),
                )
                .await
            }
            InstallTarget::Modrinth {
                project_id_or_slug,
                version_id,
                file_url,
            } => {
                crate::installer::modrinth::ModrinthPipeline::execute(
                    &job_id,
                    &req,
                    project_id_or_slug,
                    version_id.as_deref(),
                    file_url.clone(),
                    &self.staging_root,
                    &self.jvm_manager,
                    self.fetcher.as_ref(),
                    self.config_store.as_ref(),
                    self.log_store.clone(),
                    progress_tx.clone(),
                )
                .await
            }
            // Uploaded archives reuse the exact same pipelines: the pipeline reads
            // `archive_path`/`origin` straight from `req.target`, so the remote-only
            // acquisition arguments below are intentionally ignored.
            InstallTarget::LocalArchive { format, .. } => {
                match format.as_str() {
                    "curseforge" => CurseForgePipeline::execute(
                        &job_id, &req, 0, None, None, &self.staging_root,
                        &self.jvm_manager, self.fetcher.as_ref(), self.config_store.as_ref(),
                        self.log_store.clone(), progress_tx.clone(),
                    ).await,
                    "modrinth" => crate::installer::modrinth::ModrinthPipeline::execute(
                        &job_id, &req, "", None, None, &self.staging_root,
                        &self.jvm_manager, self.fetcher.as_ref(), self.config_store.as_ref(),
                        self.log_store.clone(), progress_tx.clone(),
                    ).await,
                    _ => Err(InstallerError::ExecutionFailed(format!(
                        "Unsupported local archive format: {} (expected curseforge or modrinth)", format
                    ))),
                }
            }
            // A provider-linked server archive (CF serverPackFileId/isServerPack): the
            // trusted Minecraft/loader metadata comes from the paired client manifest and
            // is validated against archive evidence inside the pipeline.
            InstallTarget::ServerArchive { archive_path, mc_version, loader, loader_version, .. } => {
                CurseForgePipeline::execute_server_archive(
                    &job_id, &req, archive_path, mc_version, *loader, loader_version.clone(),
                    &self.staging_root, &self.jvm_manager, self.fetcher.as_ref(),
                    self.config_store.as_ref(), self.log_store.clone(), progress_tx.clone(),
                ).await
            }
            other => {
                Err(InstallerError::VersionNotFound(format!("Target {:?} not yet implemented in MVP", other)))
            }
        };

        match result {
            Ok(res) => {
                let mut record = initial_record;
                record.overall_status = JobStatus::Succeeded;
                record.current_node = "succeeded".to_string();
                record.progress_percent = 100.0;
                record.updated_at = chrono_like_now();
                record.transition_history.push(StateTransitionRecord {
                    from_node: "finalize_commit".into(),
                    to_node: "succeeded".into(),
                    reason: "Installation successfully finished".into(),
                    entered_at: chrono_like_now(),
                    duration_ms: None,
                });
                self.store.save_job(&record).await?;
                info!("Installation job {} finished SUCCEEDED.", job_id);
                Ok(res)
            }
            Err(e) => {
                let mut record = initial_record;
                if let InstallerError::ManualModsRequired(mods) = &e {
                    record.overall_status = JobStatus::Blocked;
                    record.active_blocker = Some(BlockerDetail::AwaitingRestrictedMods {
                        missing_mods: mods.iter().filter(|m| !m.uploaded).map(|m| m.filename.clone()).collect(),
                    });
                    record.current_node = "awaiting_restricted_mods".into();
                } else {
                    record.overall_status = JobStatus::Failed;
                    record.error_summary = Some(e.to_string());
                }
                record.updated_at = chrono_like_now();
                self.store.save_job(&record).await?;
                info!("Installation job {} failed: {}", job_id, e);
                Err(e)
            }
        }
    }

    /// 删除任务记录以释放磁盘空间
    pub async fn delete_job(&self, job_id: &str) -> Result<bool, InstallerError> {
        let deleted = self.store.delete_job(job_id).await?;
        if deleted {
            let orphan_staging = self.staging_root.join(format!("staging_{}", job_id));
            if orphan_staging.exists() {
                let _ = tokio::fs::remove_dir_all(&orphan_staging).await;
            }
        }
        Ok(deleted)
    }

    pub async fn get_job(&self, job_id: &str) -> Result<Option<InstallJobRecord>, InstallerError> {
        self.store.get_job(job_id).await
    }

    pub async fn list_jobs(&self) -> Result<Vec<InstallJobRecord>, InstallerError> {
        self.store.list_jobs().await
    }
}

fn chrono_like_now() -> String {
    let now = std::time::SystemTime::now();
    let d = now.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("timestamp:{}", d.as_secs())
}
