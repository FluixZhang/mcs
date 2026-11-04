use crate::installer::types::*;
use async_trait::async_trait;

/// 安装任务持久化存储抽象
#[async_trait]
pub trait InstallStore: Send + Sync {
    async fn save_job(&self, job: &InstallJobRecord) -> Result<(), InstallerError>;
    async fn get_job(&self, job_id: &str) -> Result<Option<InstallJobRecord>, InstallerError>;
    async fn get_active_job(&self) -> Result<Option<InstallJobRecord>, InstallerError>;
    async fn list_jobs(&self) -> Result<Vec<InstallJobRecord>, InstallerError>;

    /// 物理删除任务记录与关联数据以释放磁盘空间
    async fn delete_job(&self, job_id: &str) -> Result<bool, InstallerError>;
}

/// 分阶段作用域日志存储抽象
#[async_trait]
pub trait JobLogStore: Send + Sync {
    async fn append(&self, entry: JobLogEntry) -> Result<(), InstallerError>;
    async fn get_full_logs(&self, job_id: &str) -> Result<Vec<JobLogEntry>, InstallerError>;
    async fn get_stage_logs(&self, job_id: &str, stage_node: &str) -> Result<Vec<JobLogEntry>, InstallerError>;
}
