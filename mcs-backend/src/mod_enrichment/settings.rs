//! Provider policy and operational settings in the existing shared fetcher ConfigStore namespace.
//! Snapshot at metadata-service creation; changes require service restart.
use super::{EnrichmentConfig, DEFAULT_CONCURRENCY, DEFAULT_MAX_RETRIES, DEFAULT_REQUEST_TIMEOUT_SECS};
use crate::config::{ConfigFieldDef, ConfigFieldType, ConfigStore, ConfigValue};
use std::time::Duration;

// Resource ceilings, not protocol/archive security budgets. Keep runtime clamps
// even for programmatic callers that bypass ConfigStore validation.
pub(super) const MAX_FILE_CONCURRENCY: usize = 8;
pub(super) const MAX_HTTP_CONCURRENCY: usize = 16;
const SETTINGS: [(&str, i64, i64, i64); 4] = [
    ("mods_sync_file_concurrency", DEFAULT_CONCURRENCY as i64, 2, MAX_FILE_CONCURRENCY as i64),
    ("mods_http_concurrency", 8, 1, MAX_HTTP_CONCURRENCY as i64),
    ("mods_request_timeout_secs", DEFAULT_REQUEST_TIMEOUT_SECS as i64, 3, 300),
    ("mods_request_retry_count", DEFAULT_MAX_RETRIES as i64, 0, 8),
];
const PROVIDERS: [(&str, &str); 2] = [
    ("mods_modrinth_enabled", "启用 Modrinth 模组信息查询"),
    ("mods_curseforge_enabled", "启用 CurseForge 模组信息查询"),
];

pub(crate) fn schema() -> Vec<ConfigFieldDef> {
    SETTINGS.iter().map(|&(key, default, min, max)| {
        let (label, description) = match key {
            "mods_sync_file_concurrency" => ("同时同步的模组数", "同时处理的模组文件数量。重启服务生效；已有 MCS_MODS_ENRICH_CONCURRENCY 环境设置优先。"),
            "mods_http_concurrency" => ("模组信息请求并发数", "每个实例同时进行的平台查询、项目详情和图标请求总上限。重启服务生效。"),
            "mods_request_timeout_secs" => ("模组信息请求超时（秒）", "单次平台信息或图标请求的最长等待时间，不是整个同步任务的时限。重启服务生效。"),
            "mods_request_retry_count" => ("模组信息请求重试次数", "临时网络故障和平台限流时的额外重试次数；0 表示不重试。重启服务生效。"),
            _ => unreachable!("all declared settings have labels"),
        };
        ConfigFieldDef {
            key: key.into(), label: label.into(), description: description.into(),
            field_type: ConfigFieldType::Integer { min: Some(min), max: Some(max) },
            default_value: ConfigValue::Integer(default), requires_restart: true,
            group: "模组信息同步".into(),
        }
    }).chain(PROVIDERS.iter().map(|&(key, label)| ConfigFieldDef {
        key: key.into(), label: label.into(),
        description: "关闭后不查询该平台、不读取其凭据；仍扫描本地描述符和真实文件哈希。总开关 MCS_MODS_ENRICH 仍有效。重启服务生效。".into(),
        field_type: ConfigFieldType::Boolean,
        default_value: ConfigValue::Boolean(true), requires_restart: true,
        group: "模组信息同步".into(),
    })).collect()
}

async fn value(store: &dyn ConfigStore, index: usize) -> i64 {
    let (key, default, min, max) = SETTINGS[index];
    match store.get("fetcher", key).await {
        Ok(ConfigValue::Integer(value)) if (min..=max).contains(&value) => value,
        _ => default,
    }
}

async fn provider_value(store: &dyn ConfigStore, index: usize) -> bool {
    match store.get("fetcher", PROVIDERS[index].0).await {
        Ok(ConfigValue::Boolean(value)) => value,
        _ => true,
    }
}
impl EnrichmentConfig {
    /// Existing environment options remain supported. File concurrency priority:
    /// valid legacy environment override > shared store > compiled default.
    /// Other settings here use store > default; no parallel configuration store.
    pub async fn apply_store(&mut self, store: &dyn ConfigStore) {
        use crate::fetcher::sources;
        self.modrinth_base_url = sources::MR.base(Some(store)).await;
        self.curseforge_base_url = sources::CF.base(Some(store)).await;
        self.user_agent = sources::UA.read(Some(store)).await;
        self.modrinth_enabled = provider_value(store, 0).await;
        self.curseforge_enabled = provider_value(store, 1).await;
        self.concurrency = super::env_u64("MCS_MODS_ENRICH_CONCURRENCY")
            .map(|value| value.clamp(2, MAX_FILE_CONCURRENCY as u64) as usize)
            .unwrap_or(value(store, 0).await as usize);
        self.http_concurrency = Some(value(store, 1).await as usize);
        self.request_timeout = Duration::from_secs(value(store, 2).await as u64);
        self.max_retries = value(store, 3).await as u32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigurableComponent, InMemoryConfigStore};
    use crate::fetcher::ArtifactFetcherConfigDef;

    #[tokio::test]
    async fn operational_settings_share_fetcher_schema_and_validate_bounds() {
        let store = InMemoryConfigStore::new();
        store.register_schema("fetcher", ArtifactFetcherConfigDef.config_schema()).await.unwrap();
        for (key, default, min, max) in SETTINGS {
            assert_eq!(store.get("fetcher", key).await.unwrap(), ConfigValue::Integer(default));
            for invalid in [min - 1, max + 1] {
                assert!(store.set("fetcher", key, ConfigValue::Integer(invalid)).await.is_err());
            }
            assert!(store.set("fetcher", key, ConfigValue::String("4".into())).await.is_err());
            store.set("fetcher", key, ConfigValue::Integer(max)).await.unwrap();
        }
        let mut config = EnrichmentConfig::new("unused");
        config.apply_store(&store).await;
        assert_eq!(config.http_concurrency, Some(16));
        assert_eq!(config.request_timeout, Duration::from_secs(300));
        assert_eq!(config.max_retries, 8);
        // Environment is intentionally not mutated in parallel unit tests.
        let expected = super::super::env_u64("MCS_MODS_ENRICH_CONCURRENCY")
            .map(|v| v.clamp(2, 8) as usize).unwrap_or(8);
        assert_eq!(config.concurrency, expected);
        store.reset("fetcher", "mods_http_concurrency").await.unwrap();
        config.apply_store(&store).await;
        assert_eq!(config.http_concurrency, Some(8));
    }

    #[tokio::test]
    async fn provider_switches_are_registered_booleans_and_keep_master_switch() {
        let store = InMemoryConfigStore::new();
        store.register_schema("fetcher", ArtifactFetcherConfigDef.config_schema()).await.unwrap();
        let mut config = EnrichmentConfig::new("unused");
        assert!(config.enabled && config.modrinth_enabled && config.curseforge_enabled);
        for (key, _) in PROVIDERS {
            assert_eq!(store.get("fetcher", key).await.unwrap(), ConfigValue::Boolean(true));
            assert!(store.set("fetcher", key, ConfigValue::String("false".into())).await.is_err());
            store.set("fetcher", key, ConfigValue::Boolean(false)).await.unwrap();
        }
        config.apply_store(&store).await;
        assert!(config.enabled);
        assert!(!config.modrinth_enabled && !config.curseforge_enabled);
        store.reset("fetcher", "mods_modrinth_enabled").await.unwrap();
        config.apply_store(&store).await;
        assert!(config.modrinth_enabled && !config.curseforge_enabled);
        config.enabled = false;
        config.apply_store(&store).await;
        assert!(!config.enabled, "store must not override the master switch");
        assert!(!config.provider_enabled(super::super::Provider::Modrinth));
        config.apply_store(&InMemoryConfigStore::new()).await;
        assert!(config.modrinth_enabled && config.curseforge_enabled);
        assert!(!config.enabled);
    }
    #[tokio::test]
    async fn unregistered_store_uses_defaults() {
        let mut config = EnrichmentConfig::new("unused");
        config.apply_store(&InMemoryConfigStore::new()).await;
        assert_eq!(config.http_concurrency, Some(8));
        assert_eq!(config.request_timeout, Duration::from_secs(DEFAULT_REQUEST_TIMEOUT_SECS));
        assert_eq!(config.max_retries, DEFAULT_MAX_RETRIES);
    }
}
