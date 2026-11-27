use super::Application;
use crate::application::{model, now, AppError, InstanceEvent, StoredInstance};
use crate::instance::InstanceState;
use serde_json::json;
use std::fs::File;
use std::sync::Arc;

impl Application {
    pub(crate) async fn request_mod_operation(
        self: &Arc<Self>,
        id: &str,
        kind: crate::mod_operations::Kind,
        source: &str,
    ) -> Result<crate::mod_operations::View, AppError> {
        let _admission = self.mod_edit_lease(id).await?;
        let _lease = self.mutation_lease(id)?;
        let _guard = self.gate.lock().await;
        self.writable()?;
        let instance = self.store.get_instance(id).await?;
        if instance
            .last_error
            .as_deref()
            .is_some_and(|error| error.starts_with("delete_pending:"))
        {
            return Err(AppError::Conflict("实例正在删除".into()));
        }
        let operations = self.mod_operations();
        match kind {
            crate::mod_operations::Kind::Sync => operations.tasks.sync(id, source),
            crate::mod_operations::Kind::Diagnose => operations.tasks.diagnose(id, source),
        }
        .map_err(AppError::Conflict)
    }

    /// Pin the registered incarnation and its status under the lifecycle gate.
    /// Tile fan-out does not reconcile every supervised process for every PNG.
    pub(crate) async fn world_read_context(
        &self,
        id: &str,
        status: bool,
    ) -> Result<(File, StoredInstance, Option<String>), AppError> {
        let _guard = self.gate.lock().await;
        if status {
            self.reconcile().await?;
        }
        let instance = self.store.get_instance(id).await?;
        let fd = crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir)
            .map_err(|_| AppError::Conflict("实例目录不可访问".into()))?;
        let run = if status {
            self.active_run_log_id(id).await
        } else {
            None
        };
        Ok((fd, instance, run))
    }

    /// Pin the request's instance incarnation while registration/deletion is
    /// excluded. Keeping this FD alive prevents inode reuse after deletion.
    pub(crate) async fn pin_mod_write_instance(&self, id: &str) -> Result<File, AppError> {
        let _lease = self.mutation_lease(id)?;
        let _guard = self.gate.lock().await;
        self.writable()?;
        let instance = self.store.get_instance(id).await?;
        crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir)
            .map_err(|_| AppError::Conflict("实例目录不可用，请刷新后重试".into()))
    }

    pub(super) fn check_mod_write_instance(instance: &StoredInstance, pinned: &File) -> Result<(), AppError> {
        use std::os::unix::fs::MetadataExt;
        let changed = || AppError::Conflict("实例已删除或重建，请刷新后重试".into());
        let current =
            crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir)
                .map_err(|_| changed())?;
        let expected = pinned.metadata().map_err(|_| changed())?;
        let actual = current.metadata().map_err(|_| changed())?;
        if (expected.dev(), expected.ino()) != (actual.dev(), actual.ino()) {
            return Err(changed());
        }
        Ok(())
    }

    /// Local metadata clear/mutation only; no network work may hold this gate.
    /// Validate the pinned incarnation before exposing the lock-local snapshot.
    pub(crate) async fn mod_metadata_write<
        T,
        F: std::future::Future<Output = Result<T, AppError>>,
    >(
        &self,
        id: &str,
        pinned: &File,
        work: impl FnOnce(StoredInstance) -> F,
    ) -> Result<T, AppError> {
        self.mod_task_admission(id, pinned, |instance| async {
            if self
                .mod_operations
                .get()
                .is_some_and(|ops| ops.tasks.busy(id))
            {
                return Err(AppError::Conflict(
                    "请先取消正在进行的模组任务，并等待它结束".into(),
                ));
            }
            work(instance).await
        })
        .await
    }

    /// Short, incarnation-bound task admission/audit only. Native work and its
    /// drain must run AFTER this gate is released; this does not authorize files
    /// publication or reading a cache concurrently with an active native writer.
    pub(crate) async fn mod_task_admission<
        T,
        F: std::future::Future<Output = Result<T, AppError>>,
    >(
        &self,
        id: &str,
        pinned: &File,
        work: impl FnOnce(StoredInstance) -> F,
    ) -> Result<T, AppError> {
        let _lease = self.mutation_lease(id)?;
        let _guard = self.gate.lock().await;
        self.writable()?;
        let instance = self.store.get_instance(id).await?;
        Self::check_mod_write_instance(&instance, pinned)?;
        if instance
            .last_error
            .as_deref()
            .is_some_and(|e| e.starts_with("delete_pending:"))
        {
            return Err(AppError::Conflict("实例正在删除".into()));
        }
        work(instance).await
    }

    pub(crate) async fn mod_files_write<
        T,
        E: From<AppError>,
        F: std::future::Future<Output = Result<T, E>>,
    >(
        &self,
        id: &str,
        pinned: &File,
        work: impl FnOnce(StoredInstance) -> F,
    ) -> Result<T, E> {
        let _lease = self.mutation_lease(id)?;
        let _guard = self.gate.lock().await;
        self.writable().map_err(E::from)?;
        self.reconcile().await.map_err(E::from)?;
        let instance = self
            .store
            .get_instance(id)
            .await
            .map_err(|error| E::from(AppError::from(error)))?;
        Self::check_mod_write_instance(&instance, pinned).map_err(E::from)?;
        if instance.recovery_required {
            return Err(E::from(AppError::Conflict(
                "实例进程归属未知，请先确认实例已停止并完成恢复".into(),
            )));
        }
        if !matches!(
            instance.metadata.state,
            InstanceState::Stopped | InstanceState::Crashed
        ) {
            return Err(E::from(AppError::Conflict(
                "实例正在运行中或切换状态，请先停止实例".into(),
            )));
        }
        if self
            .mod_operations
            .get()
            .is_some_and(|ops| ops.tasks.busy(id))
        {
            return Err(E::from(AppError::Conflict(
                "请先取消正在进行的模组任务，并等待它结束".into(),
            )));
        }
        if instance.metadata.pid.is_some()
            || instance
                .last_error
                .as_deref()
                .is_some_and(|e| e.starts_with("delete_pending:"))
        {
            return Err(E::from(AppError::Conflict("实例未安全停止或正在删除".into())));
        }
        self.inspector
            .ensure_stopped(&instance.metadata.instance_dir)
            .map_err(E::from)?;
        work(instance).await
    }

    /// Called only inside mod_files_write's lifecycle lease. Conservative global
    /// reserve for one maximum-sized backup bundle across registered instances.
    pub(crate) async fn check_file_backup_budget(&self, reserve: u64) -> Result<(), AppError> {
        let instances = self.store.list_instances().await?;
        tokio::task::spawn_blocking(move || {
            let mut total = 0u64;
            for instance in instances {
                let fd = crate::instance::manager::open_directory_nofollow(
                    &instance.metadata.instance_dir,
                )
                .map_err(|_| AppError::Unavailable)?;
                let bytes = crate::instance_files::Root::backup_bytes_at(fd)
                    .map_err(|_| AppError::Unavailable)?;
                total = total.saturating_add(bytes);
                if total.saturating_add(reserve).saturating_add(8192) > 100 * 1024 * 1024 {
                    return Err(AppError::Conflict(
                        "实例文件备份达到全局100MiB预算，请先由运维归档".into(),
                    ));
                }
            }
            Ok(())
        })
        .await
        .map_err(|_| AppError::Unavailable)?
    }

    /// Passive read for status subscribers: do not drive lifecycle reconciliation.
    pub(crate) async fn mod_status_instance(
        &self,
        id: &str,
        actor: &str,
    ) -> Result<(StoredInstance, u64), AppError> {
        Ok(self.store.mod_status_instance(id, actor).await?)
    }

    // -- Durable scanner event persistence ----------------------------------

    /// Append one durable scanner event, validating instance membership first.
    ///
    /// Unlike the best-effort lifecycle [`Self::record_event`], this returns the
    /// storage error so a caller can refuse to report a scan as successful when
    /// the audit trail was not written.
    pub async fn record_mod_event(
        &self,
        instance_id: &str,
        kind: &str,
        message: impl Into<String>,
        log_id: Option<String>,
        mut details: serde_json::Value,
    ) -> Result<(), AppError> {
        self.store.get_instance(instance_id).await?;
        // All logs written by these helpers live in .mcs/operations/<category>, not runs.
        // Persist the routing contract so new operation kinds need no UI guesses.
        if log_id.as_deref().is_some_and(model::valid_scan_log_id) {
            if let Some(fields) = details.as_object_mut() {
                fields
                    .entry("log_kind")
                    .or_insert_with(|| json!(model::log_kind::SCAN));
            }
        }
        let event = InstanceEvent {
            id: 0,
            instance_id: instance_id.to_owned(),
            kind: kind.to_owned(),
            created_at: now(),
            log_id,
            message: message.into(),
            details,
        };
        self.store.append_event(event).await?;
        Ok(())
    }
}
