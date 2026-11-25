//! Configuration schema and runtime readers for the server metadata subsystem.

use crate::config::{ConfigFieldDef, ConfigFieldType, ConfigStore, ConfigValue};
use crate::fetcher::sources;
use crate::secret::{EnvSecretStore, SecretStore};
use std::time::Duration;

pub const NAMESPACE: &str = "server_metadata";

pub const KEY_SYNC_ENABLED: &str = "sync_enabled";
pub const KEY_USE_LOCAL_CATALOG: &str = "use_local_catalog";
pub const KEY_USE_MANIFEST_INSTALLER: &str = "use_manifest_installer";
pub const KEY_SYNC_INTERVAL_SECS: &str = "sync_interval_secs";
pub const KEY_PRISM_COMMITS_URL: &str = "prism_commits_url";
pub const KEY_PRISM_TARBALL_BASE_URL: &str = "prism_tarball_base_url";
pub const KEY_GITHUB_API_TOKEN: &str = "github_api_token";

pub const DEFAULT_SYNC_INTERVAL_SECS: i64 = 6 * 3600;
pub const DEFAULT_PRISM_COMMITS_URL: &str =
    "https://api.github.com/repos/PrismLauncher/meta-launcher/commits/master";
pub const DEFAULT_PRISM_TARBALL_BASE_URL: &str =
    "https://codeload.github.com/PrismLauncher/meta-launcher/tar.gz";

pub fn schema() -> Vec<ConfigFieldDef> {
    vec![
        ConfigFieldDef {
            key: KEY_SYNC_ENABLED.into(),
            label: "启用元数据自动同步".into(),
            description: "控制服务启动巡检、周期性同步以及手动同步服务端版本元数据目录。关闭后保留已有本地目录。".into(),
            field_type: ConfigFieldType::Boolean,
            default_value: ConfigValue::Boolean(true),
            requires_restart: false,
            group: "灰度与同步开关".into(),
        },
        ConfigFieldDef {
            key: KEY_USE_LOCAL_CATALOG.into(),
            label: "版本与 Java 查询优先使用本地目录".into(),
            description: "开启后安装页、版本查询接口和 Bridge 验证目录读取本地同步的元数据目录；关闭则退回旧实时上游接口。".into(),
            field_type: ConfigFieldType::Boolean,
            default_value: ConfigValue::Boolean(true),
            requires_restart: false,
            group: "灰度与同步开关".into(),
        },
        ConfigFieldDef {
            key: KEY_USE_MANIFEST_INSTALLER.into(),
            label: "按本地清单执行服务端安装".into(),
            description: "开启后使用本地目录构件信息、Fabric installer 自动选新与基础缓存单飞下载；关闭则退回旧安装流程。".into(),
            field_type: ConfigFieldType::Boolean,
            default_value: ConfigValue::Boolean(true),
            requires_restart: false,
            group: "灰度与同步开关".into(),
        },
        ConfigFieldDef {
            key: KEY_SYNC_INTERVAL_SECS.into(),
            label: "自动同步检查周期（秒）".into(),
            description: "后台定期检查上游更新的基准间隔（会附加少量随机抖动，默认 21600 秒即 6 小时）。".into(),
            field_type: ConfigFieldType::Integer {
                min: Some(300),
                max: Some(86_400),
            },
            default_value: ConfigValue::Integer(DEFAULT_SYNC_INTERVAL_SECS),
            requires_restart: false,
            group: "同步策略".into(),
        },
        ConfigFieldDef {
            key: KEY_PRISM_COMMITS_URL.into(),
            label: "Prism 提交检查地址".into(),
            description: "用于查询 PrismLauncher/meta-launcher 最新提交 SHA 与 ETag 的 API 地址。".into(),
            field_type: ConfigFieldType::String {
                min_len: Some(1),
                max_len: Some(512),
            },
            default_value: ConfigValue::String(DEFAULT_PRISM_COMMITS_URL.into()),
            requires_restart: false,
            group: "上游数据源".into(),
        },
        ConfigFieldDef {
            key: KEY_PRISM_TARBALL_BASE_URL.into(),
            label: "Prism 归档下载基址".into(),
            description: "下载固定提交 .tar.gz 归档的基础地址（最终请求 <基址>/<sha>）。".into(),
            field_type: ConfigFieldType::String {
                min_len: Some(1),
                max_len: Some(512),
            },
            default_value: ConfigValue::String(DEFAULT_PRISM_TARBALL_BASE_URL.into()),
            requires_restart: false,
            group: "上游数据源".into(),
        },
        ConfigFieldDef {
            key: KEY_GITHUB_API_TOKEN.into(),
            label: "GitHub API 访问令牌".into(),
            description: "可选，用于提高 api.github.com 速率配额；仅发往 api.github.com 同源，绝不透传至 codeload 或其他域名。".into(),
            field_type: ConfigFieldType::Secret,
            default_value: ConfigValue::String(String::new()),
            requires_restart: false,
            group: "上游数据源".into(),
        },
    ]
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct FeatureFlags {
    pub sync_enabled: bool,
    pub use_local_catalog: bool,
    pub use_manifest_installer: bool,
    pub sync_interval_secs: u64,
}

impl Default for FeatureFlags {
    fn default() -> Self {
        Self {
            sync_enabled: true,
            use_local_catalog: true,
            use_manifest_installer: true,
            sync_interval_secs: DEFAULT_SYNC_INTERVAL_SECS as u64,
        }
    }
}

#[derive(Debug, Clone)]
pub struct UpstreamEndpoints {
    pub prism_commits_url: String,
    pub prism_tarball_base_url: String,
    pub mojang_manifest_url: String,
    pub fabric_meta_base_url: String,
    pub fabric_maven_base_url: String,
    pub forge_maven_base_url: String,
    pub neoforge_maven_base_url: String,
    pub user_agent: String,
    pub request_timeout: Duration,
    pub github_token: Option<String>,
}

impl UpstreamEndpoints {
    pub async fn resolve(
        store: Option<&dyn ConfigStore>,
        secrets: Option<&dyn SecretStore>,
    ) -> Self {
        let read_str = |key: &str, default: &str| {
            let key = key.to_string();
            let default = default.to_string();
            async move {
                if let Some(store) = store {
                    if let Ok(ConfigValue::String(val)) = store.get(NAMESPACE, &key).await {
                        let trimmed = val.trim();
                        if !trimmed.is_empty() {
                            return trimmed.to_string();
                        }
                    }
                }
                default
            }
        };

        let github_token = if let Some(secrets) = secrets {
            secrets
                .get_secret("mcs_github_token")
                .or_else(|_| secrets.get_secret("github_token"))
                .ok()
                .map(|s| s.expose_secret().trim().to_string())
                .filter(|s| !s.is_empty())
        } else {
            let env = EnvSecretStore::new();
            env.get_secret("mcs_github_token")
                .or_else(|_| env.get_secret("github_token"))
                .ok()
                .map(|s| s.expose_secret().trim().to_string())
                .filter(|s| !s.is_empty())
        };

        Self {
            prism_commits_url: read_str(KEY_PRISM_COMMITS_URL, DEFAULT_PRISM_COMMITS_URL).await,
            prism_tarball_base_url: read_str(
                KEY_PRISM_TARBALL_BASE_URL,
                DEFAULT_PRISM_TARBALL_BASE_URL,
            )
            .await
            .trim_end_matches('/')
            .to_string(),
            mojang_manifest_url: sources::MOJANG.read(store).await,
            fabric_meta_base_url: sources::FABRIC.base(store).await,
            fabric_maven_base_url: sources::FABRIC_MAVEN.base(store).await,
            forge_maven_base_url: sources::FORGE.base(store).await,
            neoforge_maven_base_url: sources::NEO.base(store).await,
            user_agent: sources::UA.read(store).await,
            request_timeout: sources::api_timeout(store).await,
            github_token,
        }
    }
}

pub async fn read_feature_flags(store: Option<&dyn ConfigStore>) -> FeatureFlags {
    let mut flags = FeatureFlags::default();
    let Some(store) = store else {
        return flags;
    };
    if let Ok(ConfigValue::Boolean(v)) = store.get(NAMESPACE, KEY_SYNC_ENABLED).await {
        flags.sync_enabled = v;
    }
    if let Ok(ConfigValue::Boolean(v)) = store.get(NAMESPACE, KEY_USE_LOCAL_CATALOG).await {
        flags.use_local_catalog = v;
    }
    if let Ok(ConfigValue::Boolean(v)) = store.get(NAMESPACE, KEY_USE_MANIFEST_INSTALLER).await {
        flags.use_manifest_installer = v;
    }
    if let Ok(ConfigValue::Integer(v)) = store.get(NAMESPACE, KEY_SYNC_INTERVAL_SECS).await {
        if (300..=86_400).contains(&v) {
            flags.sync_interval_secs = v as u64;
        }
    }
    flags
}

/// Validates URLs specifically belonging to `server_metadata`.
pub fn valid_metadata_url(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.contains('@')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return false;
    }
    reqwest::Url::parse(trimmed).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
    })
}
