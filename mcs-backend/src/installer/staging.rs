use crate::installer::types::*;
use std::path::{Path, PathBuf};

/// RAII 沙箱异常守护者 (异常退出自动清理临时目录，提交成功后取消清理)
pub struct StagingGuard {
    staging_dir: PathBuf,
    committed: bool,
}

impl StagingGuard {
    pub async fn create(base_staging_root: &Path, job_id: &str) -> Result<Self, InstallerError> {
        let staging_dir = base_staging_root.join(format!("staging_{}", job_id));
        tokio::fs::create_dir_all(&staging_dir).await?;
        Ok(Self {
            staging_dir,
            committed: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.staging_dir
    }

    /// 标记成功提交，防止 Drop 时销毁
    pub fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if !self.committed && self.staging_dir.exists() {
            let _ = std::fs::remove_dir_all(&self.staging_dir);
        }
    }
}

/// 彻底解除硬链接并原子提交到最终实例目录
pub async fn finalize_unlink_and_commit(
    staging_dir: &Path,
    target_dir: &Path,
    force_overwrite: bool,
) -> Result<(), InstallerError> {
    if target_dir.exists() {
        if force_overwrite {
            tokio::fs::remove_dir_all(target_dir).await?;
        } else {
            // 如果非空且不允许覆盖，抛出错误
            let mut read = tokio::fs::read_dir(target_dir).await?;
            if read.next_entry().await?.is_some() {
                return Err(InstallerError::Io(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!("Target directory is not empty: {:?}", target_dir),
                )));
            }
        }
    }

    tokio::fs::create_dir_all(target_dir).await?;

    // 递归遍历 staging 目录，执行去硬链接复制 (保证实例文件绝对物理独立)
    copy_dir_unlinking(staging_dir, target_dir).await?;

    // 成功后移除沙箱暂存目录
    let _ = tokio::fs::remove_dir_all(staging_dir).await;

    Ok(())
}

fn copy_dir_unlinking<'a>(src: &'a Path, dst: &'a Path) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), InstallerError>> + Send + 'a>> {
    Box::pin(async move {
        let mut entries = tokio::fs::read_dir(src).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            let dest_child = dst.join(entry.file_name());

            if path.is_dir() {
                tokio::fs::create_dir_all(&dest_child).await?;
                copy_dir_unlinking(&path, &dest_child).await?;
            } else {
                // 读取并写入独立副本，破除与全局 CAS 缓存池的硬链接共享
                tokio::fs::copy(&path, &dest_child).await?;
            }
        }
        Ok(())
    })
}
