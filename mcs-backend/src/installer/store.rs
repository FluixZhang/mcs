use crate::installer::traits::{InstallStore, JobLogStore};
use crate::installer::types::*;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 纯内存安装任务存储
#[derive(Debug, Default, Clone)]
pub struct InMemoryInstallStore {
    jobs: Arc<RwLock<HashMap<String, InstallJobRecord>>>,
    logs: Arc<RwLock<HashMap<String, Vec<JobLogEntry>>>>,
}

impl InMemoryInstallStore {
    pub fn new() -> Self {
        Self {
            jobs: Arc::new(RwLock::new(HashMap::new())),
            logs: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

#[async_trait]
impl InstallStore for InMemoryInstallStore {
    async fn save_job(&self, job: &InstallJobRecord) -> Result<(), InstallerError> {
        let mut lock = self.jobs.write().await;
        lock.insert(job.job_id.clone(), job.clone());
        Ok(())
    }

    async fn get_job(&self, job_id: &str) -> Result<Option<InstallJobRecord>, InstallerError> {
        let lock = self.jobs.read().await;
        Ok(lock.get(job_id).cloned())
    }

    async fn get_active_job(&self) -> Result<Option<InstallJobRecord>, InstallerError> {
        let lock = self.jobs.read().await;
        let active = lock
            .values()
            .find(|j| j.overall_status == JobStatus::Running || j.overall_status == JobStatus::Blocked)
            .cloned();
        Ok(active)
    }

    async fn list_jobs(&self) -> Result<Vec<InstallJobRecord>, InstallerError> {
        let lock = self.jobs.read().await;
        Ok(lock.values().cloned().collect())
    }

    async fn delete_job(&self, job_id: &str) -> Result<bool, InstallerError> {
        let mut jobs_lock = self.jobs.write().await;
        if let Some(job) = jobs_lock.get(job_id) {
            if job.overall_status == JobStatus::Running || job.overall_status == JobStatus::Blocked {
                return Err(InstallerError::CannotDeleteActiveJob(job_id.to_string()));
            }
        } else {
            return Ok(false);
        }

        let removed = jobs_lock.remove(job_id).is_some();
        if removed {
            // 同步清理内存日志
            let mut logs_lock = self.logs.write().await;
            logs_lock.remove(job_id);
        }
        Ok(removed)
    }
}

#[async_trait]
impl JobLogStore for InMemoryInstallStore {
    async fn append(&self, entry: JobLogEntry) -> Result<(), InstallerError> {
        let mut lock = self.logs.write().await;
        lock.entry(entry.job_id.clone())
            .or_default()
            .push(entry);
        Ok(())
    }

    async fn get_full_logs(&self, job_id: &str) -> Result<Vec<JobLogEntry>, InstallerError> {
        let lock = self.logs.read().await;
        Ok(lock.get(job_id).cloned().unwrap_or_default())
    }

    async fn get_stage_logs(&self, job_id: &str, stage_node: &str) -> Result<Vec<JobLogEntry>, InstallerError> {
        let lock = self.logs.read().await;
        let list = lock
            .get(job_id)
            .map(|entries| {
                entries
                    .iter()
                    .filter(|e| e.stage_node == stage_node)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        Ok(list)
    }
}
