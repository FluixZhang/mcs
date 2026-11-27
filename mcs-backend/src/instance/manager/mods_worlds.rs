use super::ModpackInstanceManager;
use crate::instance::types::*;

impl ModpackInstanceManager {
    /// 1. 获取指定实例所有已安装模组列表 (只读操作，任何状态均可调用)
    pub async fn list_instance_mods(
        &self,
        id: &str,
    ) -> Result<Vec<crate::instance::mod_manager::InstalledModInfo>, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.to_string()))?;
        crate::instance::mod_manager::ModManager::list_mods(&inst.instance_dir).await
    }

    /// 2. 切换模组启用/禁用 (受 State Guard 强互斥保护: 只有 Stopped 状态才允许操作)
    pub async fn toggle_instance_mod(
        &self,
        id: &str,
        file_name: &str,
        enable: bool,
    ) -> Result<String, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        reject_managed_bridge_filename(file_name)?;
        crate::instance::mod_manager::ModManager::toggle_mod(&inst.instance_dir, file_name, enable)
            .await
    }

    /// 3. 删除指定模组 (受 State Guard 强互斥保护: 只有 Stopped 状态才允许操作)
    pub async fn delete_instance_mod(&self, id: &str, file_name: &str) -> Result<(), InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        reject_managed_bridge_filename(file_name)?;
        crate::instance::mod_manager::ModManager::delete_mod(&inst.instance_dir, file_name).await
    }

    /// 4. 检查待安装模组的兼容性 (Loader/依赖/纯客户端)
    pub async fn check_mod_compatibility(
        &self,
        id: &str,
        file_name: &str,
        jar_bytes: &[u8],
    ) -> Result<crate::instance::mod_manager::ModCompatibilityReport, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        crate::instance::mod_manager::ModManager::check_compatibility(
            &inst.instance_dir,
            inst.loader,
            &inst.mc_version,
            jar_bytes,
            file_name,
        )
        .await
    }

    /// 5. 安装模组文件 (受 State Guard 强互斥保护: 只有 Stopped 状态才允许操作)
    pub async fn install_instance_mod(
        &self,
        id: &str,
        file_name: &str,
        jar_bytes: &[u8],
        force: bool,
    ) -> Result<crate::instance::mod_manager::InstalledModInfo, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        reject_managed_bridge_filename(file_name)?;
        crate::instance::mod_manager::ModManager::install_mod(
            &inst.instance_dir,
            inst.loader,
            &inst.mc_version,
            file_name,
            jar_bytes,
            force,
        )
        .await
    }

    /// 1. 获取世界与全维度概览信息 (只读操作，任何状态均可调用)
    pub async fn get_instance_world_overview(
        &self,
        id: &str,
    ) -> Result<crate::instance::world_manager::WorldOverview, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.to_string()))?;
        crate::instance::world_manager::WorldManager::get_world_overview(&inst.instance_dir).await
    }

    /// 2. 独立重置某个指定维度 (受 State Guard 强互斥保护: 只有 Stopped 状态才允许重置)
    pub async fn reset_instance_dimension(
        &self,
        id: &str,
        dimension_rel_path: &str,
    ) -> Result<usize, InstanceError> {
        let _lease = self.lifecycle_lease(id)?;
        let lock = self.instances.read().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        crate::instance::world_manager::WorldManager::reset_dimension(
            &inst.instance_dir,
            dimension_rel_path,
        )
        .await
    }

    /// 3. 创建世界备份 (支持运行时在线热备与停服冷备)
    pub async fn create_instance_backup(
        &self,
        id: &str,
        note: Option<&str>,
    ) -> Result<crate::instance::world_manager::BackupRecord, InstanceError> {
        let _lease = self.lifecycle_lease(id)?;
        let lock = self.instances.read().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.to_string()))?;
        let is_live = inst.state == InstanceState::Running;

        crate::instance::world_manager::WorldManager::create_backup(
            &inst.instance_dir,
            is_live,
            note,
        )
        .await
    }

    /// 4. 列出实例的所有备份
    pub async fn list_instance_backups(
        &self,
        id: &str,
    ) -> Result<Vec<crate::instance::world_manager::BackupRecord>, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.to_string()))?;
        crate::instance::world_manager::WorldManager::list_backups(&inst.instance_dir).await
    }

    /// 5. 安全回滚世界备份 (受 State Guard 强互斥保护: 只有 Stopped 状态才允许回滚)
    pub async fn restore_instance_backup(
        &self,
        id: &str,
        backup_id: &str,
    ) -> Result<(), InstanceError> {
        let _lease = self.lifecycle_lease(id)?;
        let lock = self.instances.read().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        crate::instance::world_manager::WorldManager::restore_backup(&inst.instance_dir, backup_id)
            .await
    }
}

fn reject_managed_bridge_filename(file_name: &str) -> Result<(), InstanceError> {
    let basename = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    let name = basename.to_ascii_lowercase();
    if name == crate::bridge::artifact::MANAGED_JAR
        || name.starts_with("mcs-bridge-companion.jar.")
        || name.starts_with("mcs-bridge-neoforge.jar.")
        || name == "mcs-bridge-neoforge.jar"
    {
        return Err(InstanceError::LaunchFailed(
            "Use managed bridge lifecycle APIs for this artifact".into(),
        ));
    }
    Ok(())
}
