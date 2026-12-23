use super::{Application, PendingCommit};
use crate::application::registration::canonical_child;
use crate::application::{now, AppError, Operation, RunRecord, StoredInstance};
use crate::bridge::artifact::BridgeWritePolicy;
use crate::instance::{InstanceError, InstanceState};
use serde_json::json;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

impl Application {
    pub async fn preflight(
        &self,
        id: &str,
    ) -> Result<crate::instance::preflight::PreflightReport, AppError> {
        let _guard = self.gate.lock().await;
        let instance = self.store.get_instance(id).await?;
        self.validate_paths(&instance).await?;
        let _admission = self.mod_launch_lease(&instance).await?;
        self.check_mod_additions_before_start(&instance).await?;
        Ok(self.manager.run_preflight(id).await?)
    }

    /// Called while the lifecycle gate is held. An unreadable or unfinished
    /// publication journal is not proof that the mods directory is safe to run.
    pub(super) async fn check_mod_additions_before_start(
        &self,
        instance: &StoredInstance,
    ) -> Result<(), AppError> {
        if self
            .mod_operations
            .get()
            .is_some_and(|ops| ops.additions.busy(&instance.metadata.id))
        {
            return Err(AppError::Conflict(
                "请先等待模组新增任务结束，或取消后等待其完全退出".into(),
            ));
        }
        let dir = instance.metadata.instance_dir.clone();
        let pending = tokio::task::spawn_blocking(move || {
            crate::api_mods::additions::storage::pending_commit(&dir)
        })
        .await
        .map_err(|_| AppError::Unavailable)?
        .map_err(AppError::Conflict)?;
        if pending {
            return Err(AppError::Conflict(
                "存在未完成的模组发布记录，请先核对并恢复模组操作，暂不能启动实例".into(),
            ));
        }
        Ok(())
    }

    async fn validate_paths(&self, instance: &StoredInstance) -> Result<(), AppError> {
        let meta = &instance.metadata;
        let dir = canonical_child(&meta.instance_dir, &self.config.instances_root)?;
        if dir != meta.instance_dir || meta.launch_spec.working_dir != dir {
            return Err(AppError::Invalid("Registered directory has changed".into()));
        }
        let java = meta
            .launch_spec
            .java_path
            .canonicalize()
            .map_err(|_| AppError::Invalid("Java executable is unavailable".into()))?;
        if java != meta.launch_spec.java_path || !self.config.contains_java(&java) {
            return Err(AppError::Invalid("Registered Java path has changed".into()));
        }
        let args = &meta.launch_spec.jvm_args;
        let jar = args
            .windows(2)
            .find(|pair| pair[0] == "-jar")
            .map(|pair| pair[1].as_str());
        let file = jar
            .or_else(|| args.iter().find_map(|arg| arg.strip_prefix('@')))
            .ok_or_else(|| AppError::Invalid("Registered entrypoint is unavailable".into()))?;
        if !canonical_child(&dir.join(file), &dir)?.is_file() {
            return Err(AppError::Invalid("Entrypoint is unavailable".into()));
        }
        Ok(())
    }

    pub async fn start(&self, id: &str, actor_sub: &str) -> Result<StoredInstance, AppError> {
        let _lease = self.manager.lifecycle_lease(id)?;
        let _guard = self.gate.lock().await;
        self.start_locked(id, actor_sub).await
    }

    pub(super) async fn start_locked(
        &self,
        id: &str,
        actor_sub: &str,
    ) -> Result<StoredInstance, AppError> {
        self.writable()?;
        if let Err(error) = self.reconcile().await {
            eprintln!("DIAG start[{id}] reconcile failed: {error}");
            return Err(error);
        }
        let mut instance = self.store.get_instance(id).await?;
        if instance.recovery_required || instance.metadata.state != InstanceState::Stopped {
            eprintln!("DIAG start[{id}] rejected state={:?} recovery_required={}", instance.metadata.state, instance.recovery_required);
            return Err(AppError::Conflict(
                "Instance is not stopped or requires explicit recovery".into(),
            ));
        }
        eprintln!("DIAG start[{id}] state ok");
        let (_admission, bridge_policy) = self.mod_launch_lease(&instance).await?;
        self.check_mod_additions_before_start(&instance).await?;
        // The instance is provably stopped here, so the manager's stopped-state
        // bridge install is legal. Best-effort: a missing target/artifact or any
        // install error leaves the instance without a bridge and never fails the
        // start (the result is deliberately discarded rather than propagated).
        // Review can launch the existing inventory, but may not repair a broken
        // Bridge receipt or jar. Never silently fall back after failed verification.
        let bridge = self.ensure_bridge_locked(id, bridge_policy).await;
        if bridge_policy == BridgeWritePolicy::VerifyOnly {
            bridge?;
        }
        let validation = self
            .validate_paths(&instance)
            .await
            .and_then(|_| self.inspector.ensure_stopped(&instance.metadata.instance_dir));
        if let Err(error) = validation {
            instance.last_error = Some(error.to_string());
            instance.metadata.updated_at = now();
            self.store.save_instance(instance).await?;
            return Err(error);
        }
        let report = self.manager.run_preflight(id).await?;
        if !report.passed {
            let reason = report
                .checks
                .iter()
                .find(|check| check.status == crate::instance::preflight::PreflightStatus::Failed)
                .map(|check| check.message.as_str())
                .unwrap_or("Unknown preflight failure");
            instance.last_error = Some(format!("Preflight checks failed: {reason}"));
            instance.metadata.updated_at = now();
            self.store.save_instance(instance).await?;
            return Err(AppError::Preflight(report));
        }
        let mut entropy = [0u8; 16];
        File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(&mut entropy))
            .map_err(|_| AppError::Unavailable)?;
        let mut run = RunRecord {
            id: entropy.iter().map(|b| format!("{b:02x}")).collect(),
            instance_id: id.into(),
            actor_sub: actor_sub.into(),
            started_at: now(),
            ended_at: None,
            pid: None,
            process_identity: None,
            outcome: "starting".into(),
            error: None,
            exit_code: None,
        };
        instance.metadata.state = InstanceState::Starting;
        instance.metadata.updated_at = now();
        instance.last_error = None;
        self.store.begin_run(&instance, &run).await?;
        // Instances installed before the pause fix still carry the vanilla
        // `pause-when-empty-seconds=60`: the dedicated server would stop reading
        // its console and ticking telemetry once empty. Best-effort patch before
        // the spawn; an unwritable or absent properties file must never fail the
        // start (the pause property is unknown to old Minecraft versions, which
        // ignore it).
        match crate::installer::staging::ensure_pause_when_empty_disabled(
            &instance.metadata.instance_dir,
        )
        .await
        {
            Ok(true) => tracing::info!(
                instance = id,
                "Disabled pause-when-empty-seconds so the server keeps running with no players"
            ),
            Ok(false) => {}
            Err(error) => tracing::warn!(%error, instance = id, "Best-effort pause-when-empty patch failed; start continues"),
        }
        match self.manager.start_instance_owned(id, bridge_policy).await {
            Ok(pid) => {
                run.pid = Some(pid);
                run.process_identity = self.inspector.identity(pid);
                run.outcome = "running".into();
                let operation_id = Operation::from_run(&run).id;
                self.active.lock().await.insert(id.into(), run);
                // Record the start before the running-state reconcile below: a
                // child that exits immediately can be detected as a crash there,
                // and the crash must sort after the start it belongs to.
                let known_log = self.manager.current_run_log(id).await.map(|info| info.id);
                let log_id = self.current_log_id(id).await;
                let operation_log_reliable = known_log.is_some() && known_log == log_id;
                self.record_event(
                    id,
                    "start",
                    "实例已启动",
                    log_id,
                    json!({"pid": pid, "unified_operation_id": operation_id, "operation_log_reliable": operation_log_reliable}),
                )
                .await;
                // If persistence is lost after spawning, reap our owned process
                // rather than acknowledge an untracked successful launch.
                if let Err(error) = self.reconcile().await {
                    let _ = self.manager.stop_instance_owned(id).await;
                    let _ = self.reconcile().await;
                    return Err(error);
                }
                Ok(self.store.get_instance(id).await?)
            }
            Err(error) => {
                instance.metadata = self
                    .manager
                    .get_instance(id)
                    .await
                    .ok_or(AppError::NotFound)?;
                instance.last_error = Some(error.to_string());
                instance.metadata.updated_at = now();
                run.outcome = "spawn_failed".into();
                run.error = instance.last_error.clone();
                run.ended_at = Some(now());
                self.pending.lock().await.insert(
                    id.into(),
                    PendingCommit {
                        instance,
                        run: Some(run),
                    },
                );
                self.flush_pending().await?;
                Err(error.into())
            }
        }
    }

    pub async fn stop(&self, id: &str) -> Result<StoredInstance, AppError> {
        let _lease = self.manager.lifecycle_lease(id)?;
        let _guard = self.gate.lock().await;
        self.stop_locked(id).await
    }

    pub(super) async fn stop_locked(&self, id: &str) -> Result<StoredInstance, AppError> {
        self.writable()?;
        self.reconcile().await?;
        let mut instance = self.store.get_instance(id).await?;
        if instance.recovery_required {
            return Err(AppError::Conflict(
                "Interrupted instance requires recovery; MCS does not own its old PID".into(),
            ));
        }
        if instance.metadata.state == InstanceState::Stopped {
            return Ok(instance);
        }
        if instance.metadata.state == InstanceState::Crashed {
            return Err(AppError::Conflict(
                "Crashed instance requires explicit recovery".into(),
            ));
        }
        // Capture the run identity/log before the child is asked to stop.
        let previous_pid = instance.metadata.pid;
        let known_log = self.manager.current_run_log(id).await.map(|info| info.id);
        let log_id = self.current_log_id(id).await;
        let operation_log_reliable = known_log.is_some() && known_log == log_id;
        let operation_id = self
            .active
            .lock()
            .await
            .get(id)
            .map(|run| Operation::from_run(run).id);
        instance.metadata.state = InstanceState::Stopping;
        instance.metadata.updated_at = now();
        if let Some(run) = self.active.lock().await.get(id).cloned() {
            self.store.save_state(&instance, &run).await?;
        }
        self.manager.stop_instance_owned(id).await?;
        self.reconcile().await?;
        let stopped = self.store.get_instance(id).await?;
        self.record_event(
            id,
            "stop",
            "实例已停止",
            log_id,
            json!({"pid": previous_pid, "unified_operation_id": operation_id, "operation_log_reliable": operation_log_reliable}),
        )
        .await;
        Ok(stopped)
    }

    /// Explicit administrative acknowledgement, not automatic adoption or kill.
    pub async fn recover(&self, id: &str) -> Result<StoredInstance, AppError> {
        let lease = self.manager.lifecycle_lease(id)?;
        self.recover_with_lease(id, &lease).await
    }

    pub(crate) async fn recover_with_lease(
        &self,
        id: &str,
        _lease: &tokio::sync::OwnedRwLockWriteGuard<()>,
    ) -> Result<StoredInstance, AppError> {
        let _guard = self.gate.lock().await;
        self.writable()?;
        if let Err(error) = self.reconcile().await {
            eprintln!("DIAG recover[{id}] reconcile failed: {error}");
            return Err(error);
        }
        let mut instance = self.store.get_instance(id).await?;
        eprintln!("DIAG recover[{id}] state={:?}", instance.metadata.state);
        if instance
            .last_error
            .as_deref()
            .is_some_and(|e| e.starts_with("delete_pending:"))
        {
            return Err(AppError::Conflict(
                "删除尚未完成，禁止恢复启动；请重试删除实例".into(),
            ));
        }
        if instance.metadata.state != InstanceState::Crashed {
            return Err(AppError::Conflict(
                "Only crashed instances may be recovered".into(),
            ));
        }
        self.validate_paths(&instance).await?;
        self.inspector
            .ensure_stopped(&instance.metadata.instance_dir)?;
        // Check historical PID identity too: cwd may have changed after spawn.
        if let Some(run) = self.store.list_runs(id, 1).await?.first() {
            if run
                .pid
                .zip(run.process_identity.as_ref())
                .is_some_and(|(pid, identity)| {
                    self.inspector.identity(pid).as_ref() == Some(identity)
                })
            {
                return Err(AppError::Conflict(
                    "Previous process still exists; stop it externally before recovery".into(),
                ));
            }
        }
        instance.metadata = self.manager.acknowledge_crash(id).await?;
        eprintln!("DIAG recover[{id}] acknowledged state={:?}", instance.metadata.state);
        instance.recovery_required = false;
        instance.metadata.updated_at = now();
        self.pending.lock().await.insert(
            id.into(),
            PendingCommit {
                instance: instance.clone(),
                run: None,
            },
        );
        self.flush_pending().await?;
        self.record_event(id, "recover", "已确认崩溃并恢复为停止状态", None, json!({}))
            .await;
        Ok(instance)
    }

    pub async fn apply_recommended_java(
        &self,
        id: &str,
        revision: &str,
        java: &Path,
        major: u32,
        mc_version: &str,
    ) -> Result<crate::instance::jvm_parameters::ParameterView, AppError> {
        let _lease = self.mutation_lease(id)?;
        use crate::jvm::{JvmProbe, SystemProcessProbe};
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        let mut instance = self.store.get_instance(id).await?;
        if instance.recovery_required
            || instance.metadata.pid.is_some()
            || !matches!(
                instance.metadata.state,
                InstanceState::Stopped | InstanceState::Crashed
            )
        {
            return Err(AppError::Conflict("请先停止实例并处理恢复状态".into()));
        }
        if revision != crate::instance::jvm_parameters::revision(&instance.metadata.launch_spec)
            || instance.metadata.mc_version != mc_version
        {
            return Err(AppError::Conflict("实例配置已改变，请刷新后重试".into()));
        }
        let old_java = instance.metadata.launch_spec.java_path.clone();
        instance.metadata.launch_spec.java_path = java.to_path_buf();
        self.validate_paths(&instance).await?;
        self.inspector
            .ensure_stopped(&instance.metadata.instance_dir)?;
        let runtime = SystemProcessProbe::new()
            .probe(java)
            .await
            .map_err(|e| AppError::Invalid(e.to_string()))?;
        if runtime.major_version != major {
            return Err(AppError::Invalid(format!(
                "推荐 Java {major}，实际探测为 Java {}",
                runtime.major_version
            )));
        }
        instance.metadata = self
            .manager
            .apply_managed_java(id, runtime.java_path.clone())
            .await?;
        instance.metadata.updated_at = now();
        self.pending.lock().await.insert(
            id.into(),
            PendingCommit {
                instance: instance.clone(),
                run: None,
            },
        );
        self.flush_pending().await?;
        self.record_event(
            id,
            "java_runtime",
            "已切换到推荐的 Java 主版本（未启动游戏）",
            None,
            json!({"major": major, "old_java": old_java, "java": runtime.java_path}),
        )
        .await;
        Ok(crate::instance::jvm_parameters::view(&instance.metadata))
    }

    pub async fn launch_parameters(
        &self,
        id: &str,
    ) -> Result<crate::instance::jvm_parameters::ParameterView, AppError> {
        let instance = self.get(id).await?;
        let mut view = crate::instance::jvm_parameters::view(&instance.metadata);
        view.editable &= !instance.recovery_required;
        Ok(view)
    }

    pub async fn update_launch_parameters(
        &self,
        id: &str,
        change: crate::instance::jvm_parameters::ParameterChange,
    ) -> Result<crate::instance::jvm_parameters::ParameterView, AppError> {
        let _lease = self.mutation_lease(id)?;
        use crate::instance::jvm_parameters as parameters;
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        let mut instance = self.store.get_instance(id).await?;
        if instance.recovery_required
            || instance.metadata.pid.is_some()
            || !matches!(
                instance.metadata.state,
                InstanceState::Stopped | InstanceState::Crashed
            )
        {
            return Err(AppError::Conflict(
                "请先停止实例；中断恢复状态不可编辑 JVM 参数".into(),
            ));
        }
        self.validate_paths(&instance).await?;
        self.inspector
            .ensure_stopped(&instance.metadata.instance_dir)?;
        let previous = parameters::read_manifest(&instance.metadata.instance_dir);
        let (spec, options, manifest) = match change {
            parameters::ParameterChange::Edit(input) => {
                if input.revision != parameters::revision(&instance.metadata.launch_spec) {
                    return Err(AppError::Conflict("启动参数已改变，请刷新后重试".into()));
                }
                let (spec, options, manifest) =
                    parameters::prepare_update(&instance.metadata.launch_spec, &input, &previous)
                        .map_err(AppError::Invalid)?;
                (spec, Some(options), manifest)
            }
            parameters::ParameterChange::Import { revision } => {
                if revision != parameters::revision(&instance.metadata.launch_spec) {
                    return Err(AppError::Conflict("启动参数已改变，请刷新后重试".into()));
                }
                let (spec, manifest) = parameters::plan_pack_arguments(
                    &instance.metadata.instance_dir,
                    &instance.metadata.launch_spec,
                )
                .map_err(|e| AppError::Invalid(e.to_string()))?
                .ok_or_else(|| AppError::Invalid("未找到 user_jvm_args.txt".into()))?;
                let options = crate::application::registration::structured_options(&spec);
                (spec, options, manifest)
            }
        };
        let end = parameters::entrypoint(&spec.jvm_args)
            .ok_or_else(|| AppError::Invalid("启动入口不可识别".into()))?;
        let flags: Vec<_> = spec.jvm_args[..end]
            .iter()
            .filter(|s| !s.starts_with("-Xms") && !s.starts_with("-Xmx"))
            .cloned()
            .collect();
        parameters::validate_with_java(&spec.java_path, &flags)
            .await
            .map_err(AppError::Invalid)?;
        // Write provenance through pinned directory descriptors. On any failure
        // launch configuration remains unchanged, and mismatching old provenance
        // is ignored by the view rather than falsely attached to a new value.
        parameters::save_manifest(&instance.metadata.instance_dir, &manifest)
            .await
            .map_err(|_| AppError::Unavailable)?;
        instance.metadata = self
            .manager
            .apply_managed_jvm_parameters(id, spec, options)
            .await?;
        instance.metadata.updated_at = now();
        self.pending.lock().await.insert(
            id.into(),
            PendingCommit {
                instance: instance.clone(),
                run: None,
            },
        );
        self.flush_pending().await?;
        self.record_event(
            id,
            "jvm_config",
            "已校验并保存 JVM 启动参数（未启动游戏）",
            None,
            json!({"count": instance.metadata.launch_spec.jvm_args.len()}),
        )
        .await;
        Ok(parameters::view(&instance.metadata))
    }

    /// Delete the entire dedicated tree and only then remove the durable record.
    /// A persisted intent blocks starts/recovery after a partial failure or crash;
    /// retrying DELETE can finish it, even if the tree is already absent.
    pub async fn delete(&self, id: &str, delete_files: bool) -> Result<(), AppError> {
        let _lease = self.manager.lifecycle_lease(id)?;
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        if self
            .mod_operations
            .get()
            .is_some_and(|ops| ops.tasks.busy(id) || ops.additions.busy(id))
        {
            return Err(AppError::Conflict(
                "请先取消正在进行的模组任务，并等待它结束".into(),
            ));
        }
        let mut instance = self.store.get_instance(id).await?;
        if !delete_files {
            return Err(AppError::Invalid(
                "删除实例必须同时删除专属数据目录；不再支持仅移除记录".into(),
            ));
        }
        let deleting = instance
            .last_error
            .as_deref()
            .is_some_and(|e| e.starts_with("delete_pending:"));
        if instance.metadata.pid.is_some()
            || !matches!(
                instance.metadata.state,
                InstanceState::Stopped | InstanceState::Crashed
            )
            || (instance.recovery_required && !deleting)
        {
            return Err(AppError::Conflict(
                "删除前必须停止实例并确认中断恢复状态".into(),
            ));
        }
        self.inspector
            .ensure_stopped(&instance.metadata.instance_dir)?;
        match self.manager.check_removable(id).await {
            Ok(()) | Err(InstanceError::NotFound(_)) => (),
            Err(error) => return Err(AppError::Conflict(error.to_string())),
        }
        let target = self.deletion_target(&instance).await?;
        instance.recovery_required = true;
        instance.last_error =
            Some("delete_pending: 实例目录删除尚未完成；禁止启动，请重试删除。".into());
        self.store.save_instance(instance.clone()).await?;
        if let Some(target) = target {
            // Unix remove_dir_all uses descriptor-relative traversal and does not
            // follow internal symlinks. Large trees must not block Tokio workers.
            let result = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(target))
                .await
                .map_err(|_| AppError::Unavailable)?;
            if let Err(error) = result {
                tracing::error!(%error, instance = id, "Instance directory deletion incomplete; durable intent retained");
                self.record_event(
                    id,
                    "delete_failed",
                    "实例目录删除未完成，记录已保留且禁止启动；请处理权限/占用后重试删除",
                    None,
                    json!({}),
                )
                .await;
                return Err(AppError::Conflict("实例目录未能完全删除。记录已保留且禁止启动，请检查文件权限/占用后重试删除；部分文件可能已经删除。".into()));
            }
        }
        match self.manager.remove_instance(id).await {
            Ok(()) | Err(InstanceError::NotFound(_)) => (),
            Err(error) => return Err(error.into()),
        }
        if !self.store.delete_instance(id).await? {
            return Err(AppError::NotFound);
        }
        {
            let data_root = self.config.data_root().to_owned();
            let inst_id = id.to_owned();
            tokio::task::spawn_blocking(move || {
                if let Err(e) =
                    crate::foundation_cache::remove_instance_refs(&data_root, &inst_id)
                {
                    tracing::debug!(instance = %inst_id, error = %e, "Foundation cache instance reference cleanup skipped");
                }
            });
        }
        if let Some(operations) = self.mod_operations.get() {
            operations.forget_instance(id).await;
        }
        Ok(())
    }

    async fn deletion_target(&self, instance: &StoredInstance) -> Result<Option<PathBuf>, AppError> {
        let root = self
            .config
            .instances_root
            .canonicalize()
            .map_err(|_| AppError::Unavailable)?;
        let dir = &instance.metadata.instance_dir;
        if !dir.is_absolute()
            || dir == &root
            || !dir.starts_with(&root)
            || dir
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir))
        {
            return Err(AppError::Invalid(
                "拒绝删除实例根目录或受管目录外的路径".into(),
            ));
        }
        let target = match std::fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
                // Reject symlinks in every component, not merely the final one.
                crate::instance::manager::open_directory_nofollow(dir)
                    .map_err(|_| AppError::Invalid("实例目录路径含链接或不可访问".into()))?;
                let target = dir.canonicalize().map_err(|_| AppError::Unavailable)?;
                if target == root || !target.starts_with(&root) {
                    return Err(AppError::Invalid("拒绝越界删除".into()));
                }
                Some(target)
            }
            Ok(_) => {
                return Err(AppError::Invalid(
                    "实例路径不是普通目录，拒绝跟随链接删除".into(),
                ))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return Err(AppError::Unavailable),
        };
        let path = target.as_ref().unwrap_or(dir);
        for other in self.store.list_instances().await? {
            if other.metadata.id == instance.metadata.id {
                continue;
            }
            let other_path = other
                .metadata
                .instance_dir
                .canonicalize()
                .unwrap_or(other.metadata.instance_dir);
            if other_path.starts_with(path) || path.starts_with(&other_path) {
                return Err(AppError::Conflict(
                    "实例目录与另一个实例目录重叠，拒绝删除".into(),
                ));
            }
        }
        Ok(target)
    }
}
