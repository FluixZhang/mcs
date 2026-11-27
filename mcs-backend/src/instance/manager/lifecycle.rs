use super::bridge::close_bridge;
use super::process_log::{
    capture_process_log, open_process_log, process_exit_description, prune_run_logs,
    RUN_LOG_RETENTION,
};
use super::{ModpackInstanceManager, ProcessRun, ProcessStop, RuntimeExit, RuntimeSnapshot};
use crate::bridge::artifact::BridgeWritePolicy;
use crate::instance::types::*;
use tokio::sync::{mpsc, watch};
use tracing::info;

impl ModpackInstanceManager {
    /// Permanently reject new starts, then stop every owned child (not stored PIDs).
    /// Call and await this before shutting down the Tokio runtime.
    pub async fn shutdown_all(&self) -> Result<(), InstanceError> {
        self.inhibit_starts();
        let ids = {
            let mut guard = self.instances.write().await;
            let processes = self.processes.read().await;
            for (id, run) in processes.iter() {
                if let Some(inst) = guard.get_mut(id) {
                    inst.state = InstanceState::Stopping;
                }
                let _ = run.stop.try_send(ProcessStop::Requested);
            }
            processes.keys().cloned().collect::<Vec<_>>()
        };
        let mut errors = Vec::new();
        for id in ids {
            // A child can finish naturally between the snapshot and this call.
            if let Err(error) = self.stop_instance_owned(&id).await {
                if self.processes.read().await.contains_key(&id) {
                    errors.push(error.to_string());
                }
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(InstanceError::LaunchFailed(errors.join("; ")))
        }
    }

    /// 统一启动实例 (适用于 Vanilla / Paper / NeoForge / Fabric 各类服务端)
    pub async fn start_instance(&self, id: &str) -> Result<u32, InstanceError> {
        let _lease = self.lifecycle_lease(id)?;
        self.start_instance_owned(id, BridgeWritePolicy::Allow)
            .await
    }

    pub(crate) async fn start_instance_owned(
        &self,
        id: &str,
        bridge_policy: BridgeWritePolicy,
    ) -> Result<u32, InstanceError> {
        let mut lock = self.instances.write().await;
        if *self.shutting_down.lock().unwrap() {
            return Err(InstanceError::LaunchFailed(
                "Instance manager is shutting down".into(),
            ));
        }
        let inst = lock
            .get_mut(id)
            .ok_or_else(|| InstanceError::NotFound(id.to_string()))?;
        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        // Re-check immediately in the common launch path, including direct/vanilla callers.
        crate::instance::preflight::validate_properties(inst)
            .await
            .map_err(InstanceError::LaunchFailed)?;
        self.snapshots
            .write()
            .await
            .insert(id.into(), RuntimeSnapshot::default());
        if !inst.launch_spec.java_path.exists() {
            return Err(InstanceError::JavaNotFound(
                inst.launch_spec.java_path.clone(),
            ));
        }

        // 如果用户配置了结构化 jvm_options，则实时刷新一次合成参数
        if let Some(ref opts) = inst.jvm_options {
            let target = crate::installer::loader::resolve_launch_target(&inst.instance_dir);
            inst.launch_spec.jvm_args = opts.synthesize_args(
                &inst.instance_dir,
                target.unix_args.as_deref(),
                target.jar.as_deref(),
            );
        }

        // Legacy Forge 1.7.10 launchers crash under Java 8u20+ before Minecraft starts
        // (MinecraftForge/FML PR #501). Apply the shared installer patch here too so
        // already-registered instances are repaired at launch time. Idempotent.
        if inst.loader == Some(crate::modpack::ModLoaderType::Forge) {
            let target = crate::installer::loader::resolve_launch_target(&inst.instance_dir);
            if let Some(jar) = target.jar.as_deref() {
                if jar.starts_with("forge-") && jar.ends_with(".jar") {
                    if let Err(error) = crate::installer::loader::patch_legacy_forge_launcher(
                        &inst.instance_dir.join(jar),
                    ) {
                        tracing::warn!(%error, instance = %inst.id, "Legacy Forge launcher compatibility patch skipped");
                    }
                }
            }
        }

        let process_log = open_process_log(&inst.instance_dir)?;
        let run_log_id = process_log.log_id().to_string();
        let runtime = self.prepare_bridge(inst, bridge_policy).await?;
        let mut cmd = tokio::process::Command::new(&inst.launch_spec.java_path);
        cmd.current_dir(&inst.launch_spec.working_dir);
        cmd.args(&inst.launch_spec.jvm_args);
        cmd.envs(&inst.launch_spec.env);
        // Socket and run identity belong only to this launch, not persisted previews.
        for key in ["MCS_BRIDGE_SOCKET", "MCS_BRIDGE_RUN_ID"] {
            cmd.env_remove(key);
        }
        // Legacy cleanup only: no IPC secret is issued or required.
        cmd.env_remove("MCS_BRIDGE_SECRET");
        if let Some(runtime) = &runtime {
            cmd.envs(runtime.session().env_vars());
        }
        cmd.stdin(std::process::Stdio::piped());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        cmd.kill_on_drop(true);
        let spawn = {
            // Linearize shutdown with the actual OS spawn, not preflight.
            let inhibited = self.shutting_down.lock().unwrap();
            if *inhibited {
                Err(std::io::Error::other("Instance manager is shutting down"))
            } else {
                cmd.spawn()
            }
        };
        let mut child = match spawn {
            Ok(child) => child,
            Err(error) => {
                // A run that never spawned must not leave an empty log behind.
                process_log.discard();
                if let Some(runtime) = runtime {
                    close_bridge(&runtime).await;
                }
                return Err(error.into());
            }
        };
        let pid = child.id().expect("spawned child has a PID");
        let message_capture =
            match crate::messages::MessageWriter::create(&inst.instance_dir, &run_log_id) {
                Ok(writer) => crate::messages::MessageCapture::new(writer),
                Err(_) => crate::messages::MessageCapture::unavailable(run_log_id.clone()),
            };
        if let Some(runtime) = &runtime {
            runtime.attach_messages(message_capture.clone());
        }
        self.message_captures
            .write()
            .await
            .insert(id.to_owned(), message_capture.clone());
        // Remember and retain this run's log before the child can write to it.
        self.current_run_logs
            .write()
            .await
            .insert(id.to_owned(), run_log_id.clone());
        prune_run_logs(&inst.instance_dir, RUN_LOG_RETENTION);
        self.snapshots.write().await.insert(
            id.into(),
            RuntimeSnapshot {
                pid: Some(pid),
                last_exit: None,
            },
        );
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let mut log_task = tokio::spawn(capture_process_log(stdout, stderr, process_log));
        if let Some(stdin) = child.stdin.take() {
            self.stdin_handles.write().await.insert(id.to_owned(), stdin);
        }
        if let Some(runtime) = &runtime {
            self.bridge_runtimes
                .write()
                .await
                .insert(id.to_owned(), runtime.clone());
        }
        // Running means the owned process spawned, not game/Bridge readiness.
        // Large packs can take arbitrarily long before their first server tick.
        inst.state = InstanceState::Running;
        inst.pid = Some(pid);
        let (stop, mut stop_rx) = mpsc::channel(1);
        let (done_tx, done) = watch::channel(false);
        self.processes.write().await.insert(
            id.to_owned(),
            ProcessRun {
                stop: stop.clone(),
                done,
            },
        );
        let instances = self.instances.clone();
        let snapshots = self.snapshots.clone();
        let stdins = self.stdin_handles.clone();
        let processes = self.processes.clone();
        let runtimes = self.bridge_runtimes.clone();
        let message_captures = self.message_captures.clone();
        let current_run_logs = self.current_run_logs.clone();
        let instance_id = id.to_owned();
        // The configured request deadline also bounds graceful process termination.
        let stop_grace = self.bridge_config.request_timeout;
        tokio::spawn(async move {
            let mut stop_requested = false;
            let mut graceful_stop = false;
            let status = tokio::select! {
                result = child.wait() => result,
                _ = stop_rx.recv() => {
                    stop_requested = true;
                    // Ask Minecraft to save and stop via stdin before OS escalation.
                    use tokio::io::AsyncWriteExt;
                    let graceful = async {
                        let mut handles = stdins.write().await;
                        if let Some(stdin) = handles.get_mut(&instance_id) {
                            stdin.write_all(b"stop\n").await?;
                            stdin.flush().await?;
                        } else {
                            return Err(std::io::Error::other("No stdin for graceful stop"));
                        }
                        drop(handles);
                        child.wait().await
                    };
                    if let Ok(Ok(status)) = tokio::time::timeout(stop_grace, graceful).await {
                        graceful_stop = status.success();
                        Ok(status)
                    } else {
                        // Graceful termination, then bounded escalation, always wait/reap.
                        #[cfg(unix)]
                        {
                            let mut signal = tokio::process::Command::new("kill");
                            signal.arg("-TERM").arg(pid.to_string()).kill_on_drop(true);
                            let _ = tokio::time::timeout(stop_grace, signal.status()).await;
                        }
                        match tokio::time::timeout(stop_grace, child.wait()).await {
                            Ok(result) => result,
                            Err(_) => { let _ = child.start_kill(); child.wait().await }
                        }
                    }
                }
            };
            // Reaped but still finalizing: reject commands/restarts and retain the
            // current run until its data is readable from disk. A later stop waiter
            // must not turn a previously observed crash into a clean exit.
            let stopped = {
                let mut lock = instances.write().await;
                let mut requested = stop_requested;
                if let Some(inst) = lock
                    .get_mut(&instance_id)
                    .filter(|inst| inst.pid == Some(pid))
                {
                    requested |= inst.state == InstanceState::Stopping;
                    inst.state = InstanceState::Stopping;
                }
                requested || status.as_ref().is_ok_and(|s| s.success())
            };
            let exit_reason = process_exit_description(&status, stop_requested);
            let unexpected = !stop_requested && !status.as_ref().is_ok_and(|s| s.success());
            let footer = format!(
                "\n[MCS/{}] {exit_reason}\n",
                if unexpected { "ERROR" } else { "INFO" }
            );
            // Descendants may retain inherited pipes; never wait unboundedly for EOF.
            let log_error = match tokio::time::timeout(
                std::time::Duration::from_secs(1),
                &mut log_task,
            )
            .await
            {
                Ok(Ok(Ok(mut log))) => log
                    .append(footer.as_bytes())
                    .err()
                    .map(|e| format!("进程退出摘要写入失败：{e}")),
                Ok(Ok(Err(error))) => Some(format!("Process log failed: {error}")),
                Ok(Err(error)) => Some(format!("Process log task failed: {error}")),
                Err(_) => {
                    log_task.abort();
                    Some("Process log drain timed out".into())
                }
            };
            // The child owner retains its PID/run binding until the IPC producer and
            // disk worker have finished. Do not hide the live capture or hold the
            // global instance lock across socket drain / potentially slow fsync.
            if let Some(runtime) = runtime {
                close_bridge(&runtime).await;
            }
            message_capture.finish().await;
            if message_capture
                .storage_failed
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                tracing::warn!(instance = %instance_id, run = %message_capture.run_id, "Message archive incomplete at run end");
            }
            let mut lock = instances.write().await;
            if let Some(inst) = lock.get_mut(&instance_id) {
                if inst.pid == Some(pid) {
                    message_captures.write().await.remove(&instance_id);
                    runtimes.write().await.remove(&instance_id);
                    stdins.write().await.remove(&instance_id);
                    processes.write().await.remove(&instance_id);
                    current_run_logs.write().await.remove(&instance_id);
                    let error = match &status {
                        Err(_) => Some(exit_reason.clone()),
                        Ok(status) if !status.success() && !stop_requested => {
                            Some(exit_reason.clone())
                        }
                        _ => log_error,
                    };
                    snapshots.write().await.insert(
                        instance_id.clone(),
                        RuntimeSnapshot {
                            pid: None,
                            last_exit: Some(RuntimeExit {
                                pid,
                                graceful_stop,
                                exit_code: status.as_ref().ok().and_then(|s| s.code()),
                                error,
                            }),
                        },
                    );
                    inst.pid = None;
                    inst.state = if stopped {
                        InstanceState::Stopped
                    } else {
                        InstanceState::Crashed
                    };
                }
            }
            done_tx.send_replace(true);
        });
        info!("Instance '{}' started with PID {}.", id, pid);
        Ok(pid)
    }

    /// 执行实例启动前的预飞健康巡检
    pub async fn run_preflight(
        &self,
        id: &str,
    ) -> Result<crate::instance::preflight::PreflightReport, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        let others: Vec<InstanceMetadata> = lock
            .values()
            .filter(|other| other.id != id)
            .cloned()
            .collect();

        let inst = inst.clone();
        drop(lock); // Filesystem/probe work must never hold the global lifecycle gate.
        Ok(crate::instance::preflight::PreflightChecker::check(&inst, &others).await)
    }

    /// 启动已就绪的 Vanilla 实例 (基于标准 LaunchSpec 启动 Java 子进程)
    pub async fn start_vanilla(&self, id: &str) -> Result<u32, InstanceError> {
        self.start_instance(id).await
    }

    /// Operator acknowledgement after a crash. Recovery never substitutes for reaping:
    /// all process/runtime handles must already have been removed by the child owner.
    pub async fn acknowledge_crash(&self, id: &str) -> Result<InstanceMetadata, InstanceError> {
        let mut lock = self.instances.write().await;
        let inst = lock
            .get_mut(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.state != InstanceState::Crashed
            || inst.pid.is_some()
            || self.processes.read().await.contains_key(id)
            || self.stdin_handles.read().await.contains_key(id)
            || self.bridge_runtimes.read().await.contains_key(id)
        {
            return Err(InstanceError::LaunchFailed(
                "Crash acknowledgement requires a fully reaped crashed instance".into(),
            ));
        }
        inst.state = InstanceState::Stopped;
        inst.updated_at = format!(
            "timestamp:{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        );
        info!("Instance '{}' crash acknowledged after child cleanup.", id);
        Ok(inst.clone())
    }

    /// Remove an instance the application no longer wants to supervise.
    ///
    /// The caller must have established that the instance is terminal. This
    /// reuses the live-child ownership checks of [`Self::acknowledge_crash`], so
    /// a live or unreaped child can never be silently dropped. The run-log
    /// binding, runtime snapshot, managed bridge binding and any bridge runtime
    /// are cleared with the metadata (a lingering bridge runtime is closed, not
    /// treated as a live child).
    pub(crate) async fn check_removable(&self, id: &str) -> Result<(), InstanceError> {
        let instances = self.instances.read().await;
        let inst = instances
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.pid.is_some()
            || !matches!(inst.state, InstanceState::Stopped | InstanceState::Crashed)
            || self.processes.read().await.contains_key(id)
            || self.stdin_handles.read().await.contains_key(id)
        {
            return Err(InstanceError::LaunchFailed(
                "删除实例前必须停止且完全回收子进程".into(),
            ));
        }
        Ok(())
    }

    pub async fn remove_instance(&self, id: &str) -> Result<(), InstanceError> {
        let mut instances = self.instances.write().await;
        let inst = instances
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.pid.is_some()
            || self.processes.read().await.contains_key(id)
            || self.stdin_handles.read().await.contains_key(id)
        {
            return Err(InstanceError::LaunchFailed(
                "Instance still owns a live process; deletion requires a reaped child".into(),
            ));
        }
        instances.remove(id);
        // Close any bridge runtime before the metadata is dropped. A fully reaped
        // instance normally has none; closing is defensive so no stale IPC
        // endpoint outlives the instance it belonged to.
        if let Some(runtime) = self.bridge_runtimes.write().await.remove(id) {
            close_bridge(&runtime).await;
        }
        if let Some(capture) = self.message_captures.write().await.remove(id) {
            capture.finish().await;
        }
        self.current_run_logs.write().await.remove(id);
        self.snapshots.write().await.remove(id);
        self.bridge_installations.write().await.remove(id);
        Ok(())
    }

    /// Mark Stopping under the state guard; only the child owner may mark Stopped.
    pub async fn stop_instance(&self, id: &str) -> Result<(), InstanceError> {
        let _lease = self.lifecycle_lease(id)?;
        self.stop_instance_owned(id).await
    }

    pub(crate) async fn stop_instance_owned(&self, id: &str) -> Result<(), InstanceError> {
        let (stop, mut done) = {
            let mut lock = self.instances.write().await;
            let inst = lock
                .get_mut(id)
                .ok_or_else(|| InstanceError::NotFound(id.to_owned()))?;
            if inst.state == InstanceState::Stopped {
                return Ok(());
            }
            let processes = self.processes.read().await;
            let run = processes
                .get(id)
                .ok_or_else(|| InstanceError::LaunchFailed("No owned child process to stop".into()))?;
            inst.state = InstanceState::Stopping;
            (run.stop.clone(), run.done.clone())
        };
        let _ = stop.try_send(ProcessStop::Requested);
        // A timeout is an error, never permission to advertise Stopped before reaping.
        let deadline = self
            .bridge_config
            .request_timeout
            .saturating_mul(3)
            .saturating_add(self.bridge_config.write_timeout)
            .saturating_add(std::time::Duration::from_secs(2));
        tokio::time::timeout(deadline, async {
            loop {
                if *done.borrow_and_update() {
                    return Ok(());
                }
                done.changed().await.map_err(|_| {
                    InstanceError::LaunchFailed("Child watcher stopped unexpectedly".into())
                })?;
            }
        })
        .await
        .map_err(|_| InstanceError::LaunchFailed("Timed out waiting for owned child to exit".into()))?
    }
}
