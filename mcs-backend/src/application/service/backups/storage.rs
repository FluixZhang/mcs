use super::*;
use crate::backup_archive::{BackupArchiveStore, BackupError, BackupRecord};
fn archive_store(dir: &Path) -> BackupArchiveStore {
    BackupArchiveStore::new(dir.join(".mcs/backup"))
}
fn archive_error(e: BackupError) -> AppError {
    tracing::warn!(error=%e,"Archive operation failed");
    match e {
        BackupError::NotFound => AppError::NotFound,
        BackupError::Io(_) => AppError::Conflict("存档文件不可读写，请检查磁盘空间和权限".into()),
        BackupError::Zip(_) => AppError::Invalid("ZIP 存档无效或已损坏".into()),
        _ => AppError::Invalid(e.to_string()),
    }
}
fn catalog(records: &[BackupRecord]) -> Value {
    json!({"items":records,"total_bytes":records.iter().map(|r|r.size_bytes).sum::<u64>()})
}
impl Application {
    pub async fn list_backups(&self, id: &str) -> Result<Value, AppError> {
        let dir = self.store.get_instance(id).await?.metadata.instance_dir;
        tokio::task::spawn_blocking(move || {
            archive_store(&dir)
                .list()
                .map(|items| catalog(&items))
                .map_err(archive_error)
        })
        .await
        .map_err(|_| AppError::Unavailable)?
    }
    pub async fn delete_backup(&self, id: &str, name: String) -> Result<(), AppError> {
        let lease = self.manager.lifecycle_lease(id)?;
        self.delete_backup_with_lease(id, name, &lease).await
    }
    pub(crate) async fn delete_backup_with_lease(
        &self,
        id: &str,
        name: String,
        _lease: &tokio::sync::OwnedRwLockWriteGuard<()>,
    ) -> Result<(), AppError> {
        let _gate = self.gate.lock().await;
        self.writable()?;
        let dir = self.store.get_instance(id).await?.metadata.instance_dir;
        tokio::task::spawn_blocking(move || {
            archive_store(&dir).delete(&name).map_err(archive_error)
        })
        .await
        .map_err(|_| AppError::Unavailable)?
    }
}
pub(super) async fn perform_archive(
    dir: &Path,
    action: &Action,
    settings: BackupSettings,
) -> Result<Value, AppError> {
    let dir = dir.to_owned();
    let action = action.clone();
    tokio::task::spawn_blocking(move || {
        let store = archive_store(&dir);
        match action {
            Action::Create => {
                let record = store.pack(&dir).map_err(archive_error)?;
                // Publication is irreversible at this point. Preserve its identity
                // even if retention or catalog reads fail afterwards.
                let mut summary = json!({"name":record.name, "size_bytes":record.size_bytes});
                let retention = store.apply_retention_preserving(
                    settings.max_count as usize,
                    settings.storage_bytes(),
                    Some(&record.name),
                );
                if let Err(error) = retention {
                    tracing::warn!(%error,"Retention failed after archive publication");
                    summary["warning"] = json!("存档已创建，但无法完成保留策略，请检查备份列表");
                }
                match store.list() {
                    Ok(remaining) => {
                        summary["count"] = json!(remaining.len());
                        summary["total_bytes"] =
                            json!(remaining.iter().map(|r| r.size_bytes).sum::<u64>());
                    }
                    Err(error) => {
                        tracing::warn!(%error,"Catalog failed after archive publication");
                        summary["warning"] = json!("存档已创建，但无法读取备份列表");
                    }
                }
                Ok(summary)
            }
            Action::Managed(name) => {
                store.restore(&name, &dir).map_err(archive_error)?;
                Ok(json!({"name": name}))
            }
            Action::Peer { source, dir: source_dir, name } => {
                archive_store(&source_dir).restore(&name, &dir).map_err(archive_error)?;
                Ok(json!({"source_instance_id": source, "name": name}))
            }
            Action::External(path) => {
                store.restore_external(&path, &dir).map_err(archive_error)?;
                Ok(json!({"path":path}))
            }
        }
    })
    .await
    .map_err(|_| AppError::Unavailable)?
}
