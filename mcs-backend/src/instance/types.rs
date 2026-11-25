use crate::installer::types::LaunchSpec;
use crate::modpack::{ModLoaderType, ModpackProvider};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// 实例运行状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceState {
    Stopped,
    Starting,
    Running,
    Stopping,
    Crashed,
}

/// 整合包来源与溯源元数据 (用于实例展示图标、包名、当前版本与后续检查更新)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModpackOriginInfo {
    /// 来源分发平台 (CurseForge / Modrinth / Local 等)
    pub provider: ModpackProvider,
    /// 平台上的项目标识 (如 CurseForge modId "715432" 或 Modrinth project_id)
    pub project_id: String,
    /// 真实整合包名称 (如 "SCP Site88", "All the Mods 9")
    pub project_name: String,
    /// 项目 Slug 别名 (如 "scp-site88", "all-the-mods-9")
    pub project_slug: Option<String>,
    /// 当前安装的文件/版本标识 (如 CurseForge fileId "4423112" 或 Modrinth version_id)
    pub version_id: String,
    /// 当前版本展示名称 (如 "1.0.1", "All the Mods 9-1.1.1.zip")
    pub version_name: String,
    /// 整合包图标/Logo URL (供前端渲染)
    pub icon_url: Option<String>,
    /// 简要介绍说明
    pub summary: Option<String>,
    /// 官方主页/网页链接
    pub website_url: Option<String>,
    /// 安装时记录的文件哈希 (算法 -> 值)
    pub file_hashes: HashMap<String, String>,
    /// 合成的“基础服务端”(原版/裸加载器)来源占位，并非真实整合包。
    /// 前端据此隐藏“整合包版本”等字段；旧记录缺失该字段时默认 `false`。
    #[serde(default)]
    pub disabled: bool,
}

impl ModpackOriginInfo {
    pub fn has_project_identity(&self) -> bool {
        !self.disabled && !self.project_id.trim().is_empty()
            && matches!(self.provider, ModpackProvider::CurseForge | ModpackProvider::Modrinth)
    }

    pub fn same_project(&self, other: &Self) -> bool {
        self.has_project_identity() && !other.disabled && self.provider == other.provider && self.project_id == other.project_id
    }
}

/// 整合包新版本更新提醒
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModpackUpdateNotice {
    pub current_version_id: String,
    pub current_version_name: String,
    pub latest_version_id: String,
    pub latest_version_name: String,
    pub has_update: bool,
    pub release_channel: String,
}

/// 实例完整元数据 (供用户和上层浏览)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceMetadata {
    pub id: String,
    pub name: String,
    pub mc_version: String,
    pub loader: Option<ModLoaderType>,
    /// Exact loader build the instance was installed with (from the installer
    /// receipt). `None` for vanilla or legacy records; persisted so the bridge
    /// target stays derivable for loaders without an `@unix_args.txt`.
    #[serde(default)]
    pub loader_version: Option<String>,
    pub instance_dir: PathBuf,
    pub launch_spec: LaunchSpec,
    /// 结构化的 JVM 启动配置与参数
    pub jvm_options: Option<crate::instance::launch_args::InstanceJvmOptions>,
    pub state: InstanceState,
    pub pid: Option<u32>,
    /// 关联的整合包来源元数据 (包含图标、真实名称、版本号及用于更新检测的来源ID)
    pub modpack_info: Option<ModpackOriginInfo>,
    pub created_at: String,
    pub updated_at: String,
}

/// 实例管理统一错误
#[derive(Debug, thiserror::Error)]
pub enum InstanceError {
    #[error("Instance lifecycle action or conflicting work in progress")]
    LifecycleBusy,
    #[error("Instance not found: {0}")]
    NotFound(String),

    #[error("Instance {0} is already running (PID: {1})")]
    AlreadyRunning(String, u32),

    #[error("Java executable not found at {0:?}")]
    JavaNotFound(PathBuf),

    #[error("Server jar not found at {0:?}")]
    ServerJarNotFound(PathBuf),

    #[error("Launch failed: {0}")]
    LaunchFailed(String),

    #[error("No compatible bridge artifact for this installation")]
    BridgeIncompatible,

    #[error("Game messaging requires a connected bridge with server chat capture")]
    ServerChatUnavailable,

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Instance '{0}' is not stopped (current state: {1:?}). Operation rejected by State Guard.")]
    NotStopped(String, InstanceState),

    #[error("JVM options error: {0}")]
    JvmOptions(#[from] crate::instance::launch_args::JvmOptionsError),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(disabled: bool) -> ModpackOriginInfo {
        ModpackOriginInfo {
            provider: ModpackProvider::Local,
            project_id: "vanilla".into(),
            project_name: "Minecraft Vanilla".into(),
            project_slug: Some("minecraft-vanilla".into()),
            version_id: "1.20.1".into(),
            version_name: "1.20.1".into(),
            icon_url: None,
            summary: None,
            website_url: None,
            file_hashes: HashMap::new(),
            disabled,
        }
    }

    #[test]
    fn modpack_disabled_flag_round_trips_and_defaults_false() {
        let json = serde_json::to_string(&origin(true)).unwrap();
        assert!(json.contains("\"disabled\":true"));
        let decoded: ModpackOriginInfo = serde_json::from_str(&json).unwrap();
        assert!(decoded.disabled);

        // Legacy records predate the field: an absent `disabled` must default to
        // `false` (a real modpack) rather than fail deserialization.
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        value.as_object_mut().unwrap().remove("disabled");
        let decoded: ModpackOriginInfo = serde_json::from_value(value).unwrap();
        assert!(!decoded.disabled);
    }
}
