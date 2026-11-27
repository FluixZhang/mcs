use super::Application;
use crate::application::AppError;
use crate::bridge::artifact::{
    BridgeArtifactError, BridgeArtifactManager, BridgeArtifactManifest, BridgeWritePolicy,
};
use crate::instance::InstanceError;
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;

/// Read-only bridge lifecycle view. `compatible`/`reason` are derived by
/// resolving the target and selecting an artifact; the instance and the artifact
/// store are never mutated to produce it.
#[derive(Debug, Clone, Serialize)]
pub struct BridgeStatusView {
    pub installed: bool,
    pub enabled: bool,
    pub artifact_id: Option<String>,
    pub bridge_version: Option<String>,
    pub compatible: bool,
    pub reason: Option<String>,
    pub mc_supported: bool,
    pub bridge_supported: bool,
    pub match_basis: Option<String>,
    pub policy_reason: Option<String>,
    pub policy_reason_code: Option<String>,
}

fn bridge_artifact_error(error: BridgeArtifactError) -> AppError {
    match &error {
        BridgeArtifactError::NotStopped => {
            AppError::Conflict("Instance must be stopped to manage the bridge".into())
        }
        BridgeArtifactError::Incompatible | BridgeArtifactError::Invalid(_) => {
            AppError::Invalid(error.to_string())
        }
        _ => AppError::Unavailable,
    }
}

fn bridge_instance_error(error: InstanceError) -> AppError {
    match &error {
        InstanceError::BridgeIncompatible => AppError::Invalid(error.to_string()),
        InstanceError::NotFound(_) => AppError::NotFound,
        InstanceError::NotStopped(_, _) => {
            AppError::Conflict("Instance must be stopped to manage the bridge".into())
        }
        _ => AppError::Unavailable,
    }
}

impl Application {
    /// Best-effort bridge presence check for a start. Call ONLY while the
    /// lifecycle gate is already held: it must never take the gate itself, and
    /// the public [`Self::install_bridge`] would deadlock from inside `start`.
    ///
    /// An instance without a derivable bridge target (vanilla, an unsupported
    /// loader, an unprobeable Java) or an artifact store with no compatible build
    /// simply has no bridge; that is a normal unsupported case, not a failure.
    /// Any install error is logged and swallowed so a bridge problem can never
    /// turn a successful start into an error. On success the manager records the
    /// in-memory `ManagedBridge` binding that `prepare_bridge` needs to bind the
    /// IPC runtime at launch (and that is otherwise lost on a supervisor restart).
    pub(super) async fn ensure_bridge_locked(
        &self,
        id: &str,
        policy: BridgeWritePolicy,
    ) -> Result<(), AppError> {
        if let Some(inst) = self.manager.get_instance(id).await {
            let disabled_marker = inst.instance_dir.join(".mcs/bridge-disabled");
            if disabled_marker.exists() {
                return Ok(());
            }
            match self.bridge_artifacts.inspect_installed(&inst) {
                Ok(Some(receipt)) => {
                    self.manager
                        .bind_bridge_selected(
                            id,
                            self.bridge_artifacts.clone(),
                            &receipt.artifact_id,
                            policy,
                        )
                        .await
                        .map_err(bridge_instance_error)?;
                    return Ok(());
                }
                Err(error) if policy == BridgeWritePolicy::VerifyOnly => {
                    return Err(bridge_artifact_error(error))
                }
                _ => (),
            }
        }
        if policy == BridgeWritePolicy::VerifyOnly {
            return Ok(());
        }
        if let Some(inst) = self.manager.get_instance(id).await {
            if !crate::server_versions::policy::evaluate_mc_version(&inst.mc_version)
                .bridge_supported
            {
                return Ok(());
            }
        }
        let target = match self.manager.resolve_bridge_target(id).await {
            Ok(target) => target,
            Err(_) => return Ok(()),
        };
        let manifest = match self.bridge_artifacts.select_preferred(&target) {
            Ok(manifest) => manifest,
            Err(BridgeArtifactError::Incompatible) => return Ok(()),
            Err(_) => return Ok(()),
        };
        if let Err(error) = self
            .manager
            .install_bridge(
                id,
                self.bridge_artifacts.clone(),
                &manifest.artifact_id,
                target,
            )
            .await
        {
            tracing::warn!(%error, instance = id, "Best-effort bridge installation before start failed; starting without the bridge");
        }
        Ok(())
    }

    /// Install (or update) the managed bridge on a stopped instance. Resolves the
    /// exact target, selects the newest compatible artifact deterministically and
    /// delegates the install to the manager under its lifecycle guard.
    pub async fn install_bridge(
        &self,
        id: &str,
    ) -> Result<crate::bridge::artifact::BridgeInstallReceipt, AppError> {
        self.install_bridge_with_operation(id, None).await
    }

    pub(crate) async fn install_bridge_with_operation(
        &self,
        id: &str,
        operation: Option<&mut crate::short_operation::ShortOperation>,
    ) -> Result<crate::bridge::artifact::BridgeInstallReceipt, AppError> {
        let _lease = self.mutation_lease(id)?;
        let _admission = self.mod_edit_lease(id).await?;
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        if let Some(inst) = self.manager.get_instance(id).await {
            let eval = crate::server_versions::policy::evaluate_mc_version(&inst.mc_version);
            if !eval.bridge_supported {
                return Err(AppError::Invalid(format!(
                    "Minecraft {} 低于 Bridge 支持的最低版本 {}（自动匹配已停用，仍可手动选择历史桥接包）",
                    inst.mc_version, eval.min_supported_version
                )));
            }
        }
        let target = self
            .manager
            .resolve_bridge_target(id)
            .await
            .map_err(bridge_instance_error)?;
        let manifest = self
            .bridge_artifacts
            .select_preferred(&target)
            .map_err(bridge_artifact_error)?;
        let receipt = self
            .manager
            .install_bridge(
                id,
                self.bridge_artifacts.clone(),
                &manifest.artifact_id,
                target,
            )
            .await
            .map_err(bridge_instance_error)?;
        if let Some(inst) = self.manager.get_instance(id).await {
            let _ = std::fs::remove_file(inst.instance_dir.join(".mcs/bridge-disabled"));
        }
        self.record_bridge_operation(
            id,
            "bridge_install",
            "已安装 Bridge",
            json!({"artifact_id": receipt.artifact_id.clone(), "bridge_version": receipt.bridge_version.clone()}),
            operation,
        )
        .await;
        Ok(receipt)
    }

    /// Manually install (or replace) the managed bridge using a caller-selected `artifact_id`.
    pub async fn install_bridge_artifact(
        &self,
        id: &str,
        artifact_id: &str,
    ) -> Result<crate::bridge::artifact::BridgeInstallReceipt, AppError> {
        self.install_bridge_artifact_with_operation(id, artifact_id, None)
            .await
    }

    pub(crate) async fn install_bridge_artifact_with_operation(
        &self,
        id: &str,
        artifact_id: &str,
        operation: Option<&mut crate::short_operation::ShortOperation>,
    ) -> Result<crate::bridge::artifact::BridgeInstallReceipt, AppError> {
        let _lease = self.mutation_lease(id)?;
        let _admission = self.mod_edit_lease(id).await?;
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        if !crate::bridge::artifact::safe_artifact_id(artifact_id) {
            return Err(AppError::Invalid("Invalid bridge artifact ID".into()));
        }
        let receipt = self
            .manager
            .install_bridge_selected(id, self.bridge_artifacts.clone(), artifact_id)
            .await
            .map_err(bridge_instance_error)?;
        if let Some(inst) = self.manager.get_instance(id).await {
            let _ = std::fs::remove_file(inst.instance_dir.join(".mcs/bridge-disabled"));
        }
        self.record_bridge_operation(
            id,
            "bridge_install",
            "已安装 Bridge",
            json!({"artifact_id": receipt.artifact_id.clone(), "bridge_version": receipt.bridge_version.clone(), "manual": true}),
            operation,
        )
        .await;
        Ok(receipt)
    }

    /// Remove the managed bridge. `false` when none was managed. Holds the
    /// lifecycle gate so it cannot race a launch.
    pub async fn uninstall_bridge(&self, id: &str) -> Result<bool, AppError> {
        self.uninstall_bridge_with_operation(id, None).await
    }

    pub(crate) async fn uninstall_bridge_with_operation(
        &self,
        id: &str,
        operation: Option<&mut crate::short_operation::ShortOperation>,
    ) -> Result<bool, AppError> {
        let _lease = self.mutation_lease(id)?;
        let _admission = self.mod_edit_lease(id).await?;
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        // Capture the binding before removal so the event can name what was removed.
        let mut installation = self
            .manager
            .bridge_installation(id)
            .await
            .map_err(bridge_instance_error)?;
        if installation.is_none() {
            if let Some(inst) = self.manager.get_instance(id).await {
                if let Ok(Some(receipt)) = self.bridge_artifacts.inspect_installed(&inst) {
                    installation = Some(crate::instance::BridgeInstallationStatus {
                        artifact_id: receipt.artifact_id,
                        bridge_version: receipt.bridge_version,
                        enabled: true,
                    });
                }
            }
        }
        let removed = self
            .manager
            .uninstall_bridge_with_store(id, &self.bridge_artifacts)
            .await
            .map_err(bridge_instance_error)?;
        if removed {
            if let Some(inst) = self.manager.get_instance(id).await {
                let mcs_dir = inst.instance_dir.join(".mcs");
                let _ = std::fs::create_dir_all(&mcs_dir);
                let _ = std::fs::write(mcs_dir.join("bridge-disabled"), b"1\n");
            }
            let details = match &installation {
                Some(status) => {
                    json!({"artifact_id": status.artifact_id, "bridge_version": status.bridge_version})
                }
                None => json!({}),
            };
            self.record_bridge_operation(
                id,
                "bridge_uninstall",
                "已卸载 Bridge",
                details,
                operation,
            )
            .await;
        } else if operation.is_some() {
            self.record_bridge_operation(
                id,
                "bridge_uninstall",
                "Bridge 未安装，无需卸载",
                json!({"removed": false}),
                operation,
            )
            .await;
        }
        Ok(removed)
    }

    /// Exact association supplied by the disconnect-owned handler, never inferred
    /// from event time or the latest scan. Legacy callers keep their existing audit.
    async fn record_bridge_operation(
        &self,
        id: &str,
        kind: &str,
        message: &str,
        mut details: serde_json::Value,
        operation: Option<&mut crate::short_operation::ShortOperation>,
    ) {
        let Some(operation) = operation else {
            self.record_event(id, kind, message, None, details).await;
            return;
        };
        details["unified_operation_id"] = json!(operation.id());
        let log = crate::operation_id("bridge");
        let log_id = match self.begin_scan_log(id, &log, "Bridge 操作记录\n").await {
            Ok(()) => {
                // Exclusive creation succeeded: only now may history own this log.
                if operation.claim_created_scan(self, &log).await.is_err() {
                    operation.warning("bridge_log_association_pending");
                }
                if self
                    .finish_scan_log(id, &log, &[message.into(), "操作完成".into()])
                    .await
                    .is_err()
                {
                    operation.warning("bridge_log_footer_failed");
                }
                details["log_kind"] = json!("scan");
                Some(log)
            }
            Err(_) => {
                operation.warning("bridge_log_create_failed");
                None
            }
        };
        // Avoid record_event's automatic fallback log generation on create error.
        // This event still has an exact operation association if no log was created.
        if self
            .record_mod_event(id, kind, message, log_id, details)
            .await
            .is_err()
        {
            operation.warning("bridge_event_write_failed");
        }
    }

    /// Read-only bridge lifecycle status. Never mutates the instance or store.
    /// `compatible`/`reason` come from resolving the target and selecting an
    /// artifact; an incompatible instance reports why instead of an error.
    pub async fn bridge_status(&self, id: &str) -> Result<BridgeStatusView, AppError> {
        let mut installation = self
            .manager
            .bridge_installation(id)
            .await
            .map_err(bridge_instance_error)?;
        let inst = self
            .manager
            .get_instance(id)
            .await
            .ok_or(AppError::NotFound)?;
        if installation.is_none() {
            if let Ok(Some(receipt)) = self.bridge_artifacts.inspect_installed(&inst) {
                installation = Some(crate::instance::BridgeInstallationStatus {
                    artifact_id: receipt.artifact_id,
                    bridge_version: receipt.bridge_version,
                    enabled: true,
                });
            }
        }
        let eval = crate::server_versions::policy::evaluate_mc_version(&inst.mc_version);
        let (compatible, match_basis, reason) = if !eval.bridge_supported {
            (
                false,
                None,
                Some(format!(
                    "Minecraft {} 低于 Bridge 支持的最低版本 {}（自动匹配已停用，仍可手动选择历史桥接包）",
                    inst.mc_version, eval.min_supported_version
                )),
            )
        } else {
            match self.manager.resolve_bridge_target(id).await {
                Ok(target) => match self.bridge_artifacts.select_preferred_ranked(&target) {
                    Ok(ranked) => (true, Some(ranked.basis.to_string()), None),
                    Err(BridgeArtifactError::Incompatible) => {
                        (false, None, Some("无匹配的桥构建".to_string()))
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Bridge artifact selection failed");
                        (false, None, Some(error.to_string()))
                    }
                },
                Err(InstanceError::NotFound(_)) => return Err(AppError::NotFound),
                Err(error) => (false, None, Some(error.to_string())),
            }
        };
        Ok(BridgeStatusView {
            installed: installation.is_some(),
            enabled: installation
                .as_ref()
                .map(|status| status.enabled)
                .unwrap_or(false),
            artifact_id: installation.as_ref().map(|status| status.artifact_id.clone()),
            bridge_version: installation
                .as_ref()
                .map(|status| status.bridge_version.clone()),
            compatible,
            reason,
            mc_supported: eval.supported,
            bridge_supported: eval.bridge_supported,
            match_basis,
            policy_reason: eval.reason,
            policy_reason_code: eval.reason_code.map(str::to_owned),
        })
    }

    pub(crate) fn bridge_store(&self) -> Arc<BridgeArtifactManager> {
        self.bridge_artifacts.clone()
    }

    pub(crate) async fn bridge_recommendations(
        &self,
        id: &str,
    ) -> Result<
        (
            Vec<crate::bridge::artifact::RankedArtifact>,
            crate::server_versions::McVersionPolicyEvaluation,
        ),
        AppError,
    > {
        let inst = self
            .manager
            .get_instance(id)
            .await
            .ok_or(AppError::NotFound)?;
        let mc_policy = crate::server_versions::policy::evaluate_mc_version(&inst.mc_version);
        if !mc_policy.bridge_supported {
            return Ok((Vec::new(), mc_policy));
        }
        let target = self
            .manager
            .resolve_bridge_target(id)
            .await
            .map_err(bridge_instance_error)?;
        let store = self.bridge_store();
        let artifacts = tokio::task::spawn_blocking(move || store.ranked_files(&target))
            .await
            .map_err(|_| AppError::Unavailable)?
            .map_err(bridge_artifact_error)?;
        Ok((artifacts, mc_policy))
    }

    /// List every valid bridge artifact in the private store, newest first.
    ///
    /// Read-only, so (like [`Self::bridge_status`]) it does not take the
    /// lifecycle gate. A store that cannot be scanned is `Unavailable`, never a
    /// fabricated empty list. Errors map like the other bridge methods.
    pub async fn list_bridge_artifacts(&self) -> Result<Vec<BridgeArtifactManifest>, AppError> {
        self.bridge_artifacts.list().map_err(bridge_artifact_error)
    }

    /// Remove one bridge artifact: its manifest, and its CAS object when no other
    /// manifest still references it. This mutates private store state, so it
    /// holds the lifecycle gate exactly like [`Self::uninstall_bridge`]. Errors
    /// map like the other bridge methods.
    pub async fn remove_bridge_artifact(&self, artifact_id: &str) -> Result<bool, AppError> {
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        self.bridge_artifacts
            .remove(artifact_id)
            .map_err(bridge_artifact_error)
    }
}
