use super::Application;
use crate::application::registration::{canonical_child, normalize_synthetic_origin};
use crate::application::{now, AppError, RegisterInstance, StoredInstance};
use crate::fetcher::ArtifactFetcher;
use crate::instance::{InstanceError, ModpackUpdateNotice};
use serde_json::json;
use std::fs::File;
use std::io::Read;

impl Application {
    /// Suggest an editable ID, not a reservation. The installer must exclusively
    /// create its destination; registration rechecks collisions under the gate.
    pub async fn suggest_instance_id(&self, name: &str) -> Result<String, AppError> {
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        crate::application::registration::validate_name(name)?;
        let mut stem: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        stem = stem.trim_matches('-').chars().take(39).collect();
        if stem.is_empty() {
            stem = "instance".into();
        }
        let existing = self.store.list_instances().await?;
        for _ in 0..16 {
            let mut entropy = [0u8; 12];
            File::open("/dev/urandom")
                .and_then(|mut file| file.read_exact(&mut entropy))
                .map_err(|_| AppError::Unavailable)?;
            let suffix: String = entropy.iter().map(|b| format!("{b:02x}")).collect();
            let id = format!("{stem}-{suffix}");
            if !existing.iter().any(|item| item.metadata.id == id)
                && !self
                    .config
                    .instances_root
                    .join(&id)
                    .try_exists()
                    .map_err(|_| AppError::Unavailable)?
            {
                return Ok(id);
            }
        }
        Err(AppError::Conflict(
            "Unable to allocate a unique instance ID".into(),
        ))
    }

    /// Internal installer handoff, deliberately not a deserializable public
    /// LaunchSpec registration API. Never starts a process.
    pub async fn register_install_result(
        &self,
        name: String,
        result: crate::installer::InstallResult,
    ) -> Result<StoredInstance, AppError> {
        self.register_install_result_logged(name, result, None)
            .await
    }

    pub(crate) async fn register_install_result_logged(
        &self,
        name: String,
        result: crate::installer::InstallResult,
        installation_log: Option<String>,
    ) -> Result<StoredInstance, AppError> {
        // Provenance is captured before the installer result is consumed by the
        // metadata builder; it feeds the `install` timeline event below.
        let provenance = result.receipt.modpack_origin.clone();
        let instance = {
            let _guard = self.gate.lock().await;
            self.writable()?;
            self.reconcile().await?;
            let metadata =
                crate::application::registration::installed_metadata(name, result, &self.config)
                    .await?;
            self.commit_registration(metadata).await?
        };
        // Best-effort bridge installation *after* the durable registration. A
        // bridge that cannot be installed must NEVER fail the instance install;
        // the operator can retry through the bridge API once the store is fixed.
        if let Err(error) = self.install_bridge(&instance.metadata.id).await {
            tracing::warn!(%error, instance = %instance.metadata.id, "Best-effort bridge installation failed; registration preserved");
        }
        let mut details = match &provenance {
            Some(origin) => json!({"provider": origin.provider, "project_id": origin.project_id}),
            None => json!({}),
        };
        if let Some(text) = installation_log {
            let log_id = crate::operation_id("install");
            self.begin_scan_log(
                &instance.metadata.id,
                &log_id,
                "安装任务留存的最近进度记录\n",
            )
            .await?;
            let lines: Vec<_> = text.lines().map(str::to_owned).collect();
            self.append_scan_log(&instance.metadata.id, &log_id, &lines)
                .await?;
            self.finish_scan_log(
                &instance.metadata.id,
                &log_id,
                &["安装文件校验及实例注册已完成；未启动游戏进程".into()],
            )
            .await?;
            details["log_kind"] = json!("scan");
            self.record_mod_event(
                &instance.metadata.id,
                "install",
                format!("已安装实例 {}", instance.metadata.name),
                Some(log_id),
                details,
            )
            .await?;
            return Ok(instance);
        }
        self.record_event(
            &instance.metadata.id,
            "install",
            format!("已安装实例 {}", instance.metadata.name),
            None,
            details,
        )
        .await;
        Ok(instance)
    }

    pub async fn register(&self, request: RegisterInstance) -> Result<StoredInstance, AppError> {
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        let metadata = request.metadata(&self.config).await?;
        self.commit_registration(metadata).await
    }

    // Call only while holding gate: durable uniqueness precedes manager restore.
    pub(super) async fn commit_registration(
        &self,
        metadata: crate::instance::InstanceMetadata,
    ) -> Result<StoredInstance, AppError> {
        self.inspector.ensure_stopped(&metadata.instance_dir)?;
        // Reject nested trees as well as exact duplicates, so two registrations
        // cannot write the same world's descendants concurrently.
        for existing in self.store.list_instances().await? {
            if existing.metadata.id == metadata.id {
                return Err(AppError::Conflict("Instance ID already exists".into()));
            }
            if existing
                .metadata
                .instance_dir
                .starts_with(&metadata.instance_dir)
                || metadata
                    .instance_dir
                    .starts_with(&existing.metadata.instance_dir)
            {
                return Err(AppError::Conflict(
                    "Instance directory overlaps an existing registration".into(),
                ));
            }
        }
        let mut instance = StoredInstance {
            metadata,
            last_error: None,
            recovery_required: false,
        };
        self.store.insert_instance(instance.clone()).await?;
        // The process cannot start until the durable insert succeeds. Restoration
        // failure is fatal to this registration, never permission to spawn.
        self.manager
            .restore_instance(instance.metadata.clone())
            .await?;
        {
            let data_root = self.config.data_root().to_owned();
            let inst_id = instance.metadata.id.clone();
            let inst_dir = instance.metadata.instance_dir.clone();
            let mc_ver = instance.metadata.mc_version.clone();
            tokio::task::spawn_blocking(move || {
                if let Err(e) = crate::foundation_cache::record_instance(
                    &data_root,
                    &inst_id,
                    &inst_dir,
                    Some(&mc_ver),
                ) {
                    tracing::debug!(instance = %inst_id, error = %e, "Foundation cache instance reference update skipped");
                }
            });
        }
        crate::instance::pack_icon::project(&mut instance.metadata);
        Ok(instance)
    }

    // Under the lifecycle gate: flush older pending commits first so they cannot
    // subsequently overwrite a rename, and do not resurrect pending deletions.
    async fn editable_presentation(&self, id: &str) -> Result<StoredInstance, AppError> {
        self.writable()?;
        self.reconcile().await?;
        let instance = self.store.get_instance(id).await?;
        if instance
            .last_error
            .as_deref()
            .is_some_and(|e| e.starts_with("delete_pending:"))
        {
            return Err(AppError::Conflict("Instance is being deleted".into()));
        }
        Ok(instance)
    }

    pub(crate) async fn rename_instance(&self, id: &str, name: String) -> Result<(), AppError> {
        crate::application::registration::validate_name(&name)?;
        let _guard = self.gate.lock().await;
        let mut instance = self.editable_presentation(id).await?;
        let updated_at = now();
        instance.metadata.name = name.clone();
        instance.metadata.updated_at = updated_at.clone();
        self.store.save_instance(instance).await?;
        self.manager.set_display_name(id, name, updated_at).await?;
        Ok(())
    }

    pub(crate) async fn replace_icon(
        &self,
        id: &str,
        icon: crate::mod_enrichment::AssetBytes,
    ) -> Result<(), AppError> {
        let _guard = self.gate.lock().await;
        let instance = self.editable_presentation(id).await?;
        let directory = canonical_child(&instance.metadata.instance_dir, &self.config.instances_root)?;
        if directory != instance.metadata.instance_dir {
            return Err(AppError::Conflict(
                "Registered directory has changed".into(),
            ));
        }
        crate::instance::pack_icon::save(&directory, &icon).map_err(|_| AppError::Unavailable)
    }

    pub async fn pack_icon(
        &self,
        id: &str,
    ) -> Result<Option<crate::mod_enrichment::AssetBytes>, AppError> {
        let (directory, source) = {
            let _guard = self.gate.lock().await;
            let instance = self.store.get_instance(id).await?;
            if instance
                .last_error
                .as_deref()
                .is_some_and(|e| e.starts_with("delete_pending:"))
            {
                return Err(AppError::NotFound);
            }
            let root = self
                .config
                .instances_root
                .canonicalize()
                .map_err(|_| AppError::Unavailable)?;
            let directory = instance
                .metadata
                .instance_dir
                .canonicalize()
                .map_err(|_| AppError::NotFound)?;
            if directory == root
                || !directory.starts_with(root)
                || directory != instance.metadata.instance_dir
            {
                return Err(AppError::NotFound);
            }
            if let Some(icon) = crate::instance::pack_icon::ensure(&directory, None)
                .await
                .map_err(|_| AppError::NotFound)?
            {
                return Ok(Some(icon));
            }
            let source = instance
                .metadata
                .modpack_info
                .as_ref()
                .filter(|o| !o.disabled)
                .and_then(|o| o.icon_url.clone());
            (directory, source)
        };
        // Never hold the lifecycle gate over a CDN request. Recheck registration
        // before persisting, so deletion cannot race a lazy icon write.
        let scratch = self
            .config
            .instances_root
            .parent()
            .unwrap_or(&self.config.instances_root);
        let Some(icon) = crate::instance::pack_icon::download(scratch, source.as_deref()).await
        else {
            return Ok(None);
        };
        let _guard = self.gate.lock().await;
        let current = self.store.get_instance(id).await?;
        if current.metadata.instance_dir != directory
            || current
                .last_error
                .as_deref()
                .is_some_and(|e| e.starts_with("delete_pending:"))
            || current
                .metadata
                .modpack_info
                .as_ref()
                .filter(|o| !o.disabled)
                .and_then(|o| o.icon_url.as_deref())
                != source.as_deref()
        {
            return Err(AppError::NotFound);
        }
        // Re-check local bytes *under the same gate as uploads*, after the CDN await.
        crate::instance::pack_icon::finish_lazy_download(&directory, icon)
            .map(Some)
            .map_err(|_| AppError::NotFound)
    }

    pub async fn list(&self) -> Result<Vec<StoredInstance>, AppError> {
        let _guard = self.gate.lock().await;
        self.reconcile().await?;
        let mut instances = self.store.list_instances().await?;
        // Read-only repair for records that appeared after startup (or predate
        // the startup loop). Never writes on read; the durable copy is fixed by
        // the startup loop or by the next lifecycle write.
        for instance in &mut instances {
            normalize_synthetic_origin(&mut instance.metadata);
            crate::instance::pack_icon::project(&mut instance.metadata);
        }
        Ok(instances)
    }

    pub async fn get(&self, id: &str) -> Result<StoredInstance, AppError> {
        let _guard = self.gate.lock().await;
        self.reconcile().await?;
        let mut instance = self.store.get_instance(id).await?;
        normalize_synthetic_origin(&mut instance.metadata);
        crate::instance::pack_icon::project(&mut instance.metadata);
        Ok(instance)
    }

    /// Read-only modpack update check against the instance's recorded platform
    /// provenance. A missing instance is `NotFound`; any remote lookup failure
    /// (network, provider error) is `Unavailable`, never a client error. Like
    /// `preflight`, this does not take the lifecycle gate because it performs a
    /// network round-trip and mutates no state.
    pub async fn check_for_update(
        &self,
        id: &str,
        fetcher: &dyn ArtifactFetcher,
    ) -> Result<Option<ModpackUpdateNotice>, AppError> {
        match self.manager.check_for_updates(id, fetcher).await {
            Ok(notice) => Ok(notice),
            Err(InstanceError::NotFound(_)) => Err(AppError::NotFound),
            Err(error) => {
                tracing::error!(%error, "Modpack update check failed");
                Err(AppError::Unavailable)
            }
        }
    }
}
