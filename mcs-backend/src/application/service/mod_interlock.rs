//! Upgrade admission spans requests (including dependency review); neither the
//! lifecycle lock nor the server-wide application gate may be held for that wait.
use crate::instance::paths::{MOD_OPERATIONS, UPGRADE_LATEST};
use super::{AppError, Application};
use crate::{bridge::artifact::BridgeWritePolicy, mod_operations::storage::Directory};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

#[derive(Default)]
pub(super) struct Interlock(Mutex<HashMap<String, Weak<RwLock<()>>>>);

impl Interlock {
    fn gate(&self, id: &str) -> Arc<RwLock<()>> {
        let mut gates = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(gate) = gates.get(id).and_then(Weak::upgrade) {
            return gate;
        }
        // Never permanently retain a key supplied by an HTTP caller.
        gates.retain(|_, gate| gate.strong_count() != 0);
        let gate = Arc::new(RwLock::new(()));
        gates.insert(id.into(), Arc::downgrade(&gate));
        gate
    }
}

const UPGRADING: &str = "实例有未完成的模组升级";

fn launch_policy(root: &Path, id: &str) -> Result<BridgeWritePolicy, AppError> {
    #[derive(serde::Deserialize)]
    struct Marker {
        instance_id: String,
        phase: String,
    }
    let unreadable = || AppError::Conflict("无法确认模组升级状态，请先检查升级记录".into());
    let Some(dir) = Directory::instance(root, MOD_OPERATIONS, false).map_err(|_| unreadable())?
    else {
        return Ok(BridgeWritePolicy::Allow);
    };
    let Some(marker) = dir
        .read::<Marker>(UPGRADE_LATEST, 4 * 1024 * 1024)
        .map_err(|_| unreadable())?
    else {
        return Ok(BridgeWritePolicy::Allow);
    };
    if marker.instance_id != id {
        return Err(unreadable());
    }
    match marker.phase.as_str() {
        "completed" | "failed" | "cancelled" => Ok(BridgeWritePolicy::Allow),
        "review" => Ok(BridgeWritePolicy::VerifyOnly),
        _ => Err(AppError::Conflict(UPGRADING.into())),
    }
}

impl Application {
    /// Call before the first side effect. Keep until the edit drains or until a
    /// worker is atomically visible via `additions.busy` / `tasks.busy`.
    pub(crate) async fn mod_edit_lease(
        &self,
        id: &str,
    ) -> Result<OwnedRwLockReadGuard<()>, AppError> {
        let guard = self.shared_mod_guard(id)?;
        let instance = self.store.get_instance(id).await?;
        let policy = Self::launch_policy_for(&instance).await?;
        if policy != BridgeWritePolicy::Allow {
            return Err(AppError::Conflict(UPGRADING.into()));
        }
        Ok(guard)
    }

    /// Run under start's lifecycle gate. Keep the shared guard through Bridge
    /// preparation and spawn. A review permits only a read-only Bridge binding.
    pub(super) async fn mod_launch_lease(
        &self,
        instance: &super::StoredInstance,
    ) -> Result<(OwnedRwLockReadGuard<()>, BridgeWritePolicy), AppError> {
        let guard = self.shared_mod_guard(&instance.metadata.id)?;
        Ok((guard, Self::launch_policy_for(instance).await?))
    }

    fn shared_mod_guard(&self, id: &str) -> Result<OwnedRwLockReadGuard<()>, AppError> {
        self.mod_interlock
            .gate(id)
            .try_read_owned()
            .map_err(|_| AppError::Conflict(UPGRADING.into()))
    }

    async fn launch_policy_for(
        instance: &super::StoredInstance,
    ) -> Result<BridgeWritePolicy, AppError> {
        let dir = instance.metadata.instance_dir.clone();
        let id = instance.metadata.id.clone();
        tokio::task::spawn_blocking(move || launch_policy(&dir, &id))
            .await
            .map_err(|_| AppError::Unavailable)?
    }

    /// Observe the interlock without briefly acquiring the exclusive lock. A status
    /// reader must never cause an executor's try-lock admission to fail.
    pub(crate) fn mod_guard_active(&self, id: &str) -> bool {
        self.mod_interlock.0.lock().unwrap().get(id).is_some_and(|gate| gate.strong_count() != 0)
    }

    /// Reserve before reading/creating the upgrade workflow; guard its worker,
    /// not just the HTTP request. Upgrade handlers check the durable marker for
    /// ownership/revision themselves, since resuming a pending review is valid.
    pub(crate) fn try_mod_upgrade(&self, id: &str) -> Result<OwnedRwLockWriteGuard<()>, AppError> {
        let busy = || AppError::Conflict("实例有进行中的模组操作".into());
        let guard = self
            .mod_interlock
            .gate(id)
            .try_write_owned()
            .map_err(|_| busy())?;
        if self
            .mod_operations
            .get()
            .is_some_and(|ops| ops.additions.busy(id) || ops.tasks.busy(id))
        {
            return Err(busy());
        }
        Ok(guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn upgrade_launch_blocks_uncertain_publication_but_allows_stable_review() {
        let (app, temp) = super::super::tests::lifecycle_application().await;
        super::super::tests::seed_bridge_artifact(
            &app,
            &temp,
            "forge-bridge",
            "0.1.0",
            "forge",
            &["1.20.1"],
            &["47.3.0"],
            17,
        );
        let root = app.get("life").await.unwrap().metadata.instance_dir;
        let dir = Directory::instance(&root, "mod-operations", true)
            .unwrap()
            .unwrap();
        for phase in ["executing", "recovery_required", "preparing", "unknown"] {
            dir.write(
                "upgrade-latest.json",
                &serde_json::json!({"instance_id":"life", "phase":phase}),
                4096,
            )
            .unwrap();
            assert!(
                matches!(app.preflight("life").await, Err(AppError::Conflict(_))),
                "{phase}"
            );
            assert!(
                matches!(app.start("life", "owner").await, Err(AppError::Conflict(_))),
                "{phase}"
            );
        }
        let marker = dir.path().join("upgrade-latest.json");
        std::fs::write(&marker, b"{").unwrap();
        assert!(matches!(
            app.preflight("life").await,
            Err(AppError::Conflict(_))
        ));
        std::fs::remove_file(&marker).unwrap();
        std::os::unix::fs::symlink("missing", &marker).unwrap();
        assert!(matches!(
            app.start("life", "owner").await,
            Err(AppError::Conflict(_))
        ));
        assert!(app.runs("life").await.unwrap().is_empty());
        dir.write(
            "upgrade-latest.json",
            &serde_json::json!({"instance_id":"life", "phase":"review"}),
            4096,
        )
        .unwrap();
        assert!(matches!(
            app.install_bridge("life").await,
            Err(AppError::Conflict(_))
        ));
        assert!(matches!(
            app.install_bridge_artifact("life", "anything").await,
            Err(AppError::Conflict(_))
        ));
        assert!(matches!(
            app.uninstall_bridge("life").await,
            Err(AppError::Conflict(_))
        ));
        assert!(matches!(
            app.create_patch("life".into(), "owner".into(), "pack.zip".into(), 100)
                .await,
            Err(crate::api_patches::Error::App(AppError::Conflict(_)))
        ));
        assert!(app.preflight("life").await.unwrap().passed);
        app.start("life", "owner").await.unwrap();
        assert!(
            !root.join(".mcs/bridge-install.json").exists(),
            "review must not provision even an available compatible Bridge"
        );
        assert!(!root.join("mods/mcs-bridge-companion.jar").exists());
        app.stop("life").await.unwrap();
        app.shutdown().await.unwrap();
    }

    #[test]
    fn durable_review_and_corrupt_or_unrecognized_state_fail_closed() {
        let temp = tempfile::tempdir().unwrap();
        assert!(launch_policy(temp.path(), "a").is_ok());
        assert!(!temp.path().join(".mcs").exists());
        let dir = Directory::instance(temp.path(), "mod-operations", true)
            .unwrap()
            .unwrap();
        for phase in ["preparing", "executing", "recovery_required", "future"] {
            dir.write(
                "upgrade-latest.json",
                &serde_json::json!({"instance_id":"a","phase":phase}),
                4096,
            )
            .unwrap();
            assert!(launch_policy(temp.path(), "a").is_err());
        }
        dir.write(
            "upgrade-latest.json",
            &serde_json::json!({"instance_id":"a","phase":"review"}),
            4096,
        )
        .unwrap();
        assert_eq!(
            launch_policy(temp.path(), "a").unwrap(),
            BridgeWritePolicy::VerifyOnly
        );
        for phase in ["cancelled", "completed", "failed"] {
            dir.write(
                "upgrade-latest.json",
                &serde_json::json!({"instance_id":"a","phase":phase}),
                4096,
            )
            .unwrap();
            assert!(launch_policy(temp.path(), "a").is_ok());
            assert!(launch_policy(temp.path(), "b").is_err());
        }
        std::fs::write(dir.path().join("upgrade-latest.json"), b"{").unwrap();
        assert!(launch_policy(temp.path(), "a").is_err());
    }
}
