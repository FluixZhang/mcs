use super::defaults;
use crate::config::traits::ConfigurableComponent;
use crate::config::types::*;

pub struct ArtifactFetcherConfigDef;

impl ConfigurableComponent for ArtifactFetcherConfigDef {
    fn namespace(&self) -> &'static str {
        "fetcher"
    }

    fn display_name(&self) -> &'static str {
        "外部资产与元数据拉取器 (ArtifactFetcher)"
    }

    fn config_schema(&self) -> Vec<ConfigFieldDef> {
        let mut fields = vec![
            ConfigFieldDef {
                key: "mojang_manifest_url".into(),
                label: "Mojang Version Manifest 网址".into(),
                description: "官方全版本 Minecraft 基础元数据 Manifest 地址，支持配置镜像代理".into(),
                field_type: ConfigFieldType::String {
                    min_len: Some(10),
                    max_len: Some(255),
                },
                default_value: ConfigValue::String(
                    defaults::MOJANG_MANIFEST_URL.into(),
                ),
                requires_restart: false,
                group: "官方数据源".into(),
            },
            ConfigFieldDef {
                key: "papermc_api_base_url".into(),
                label: "PaperMC API 基础端点".into(),
                description: "PaperMC 官方 API v3 基础端点，支持配置加速反代".into(),
                field_type: ConfigFieldType::String {
                    min_len: Some(10),
                    max_len: Some(255),
                },
                default_value: ConfigValue::String(defaults::PAPERMC_API_BASE_URL.into()),
                requires_restart: false,
                group: "官方数据源".into(),
            },
            ConfigFieldDef {
                key: "curseforge_api_key".into(),
                label: "CurseForge API 密钥".into(),
                description: "用于访问 CurseForge Eternal API 的密钥凭据，可在 CF 后台免费申请".into(),
                field_type: ConfigFieldType::Secret,
                default_value: ConfigValue::String(defaults::CURSEFORGE_API_KEY.into()),
                requires_restart: false,
                group: "平台认证".into(),
            },
            ConfigFieldDef {
                key: "modrinth_base_url".into(),
                label: "Modrinth API 基础地址".into(),
                description: "Modrinth 官方 API 端点，支持配置加速反代".into(),
                field_type: ConfigFieldType::String {
                    min_len: Some(10),
                    max_len: Some(255),
                },
                default_value: ConfigValue::String(defaults::MODRINTH_BASE_URL.into()),
                requires_restart: false,
                group: "平台接入".into(),
            },
            ConfigFieldDef {
                key: "curseforge_base_url".into(),
                label: "CurseForge API 基础地址".into(),
                description: "CurseForge API 基础地址；服务端密钥仅发送到官方 HTTPS 域名，自建反代需自行认证".into(),
                field_type: ConfigFieldType::String {
                    min_len: Some(10),
                    max_len: Some(255),
                },
                default_value: ConfigValue::String(defaults::CURSEFORGE_BASE_URL.into()),
                requires_restart: false,
                group: "平台接入".into(),
            },
            ConfigFieldDef {
                key: "user_agent".into(),
                label: "User-Agent 客户端标识".into(),
                description: "发起 HTTP 请求时的客户端标识说明".into(),
                field_type: ConfigFieldType::String {
                    min_len: Some(5),
                    max_len: Some(120),
                },
                default_value: ConfigValue::String(defaults::USER_AGENT.into()),
                requires_restart: false,
                group: "网络传输".into(),
            },
            ConfigFieldDef {
                key: "request_timeout_secs".into(),
                label: "请求超时时间 (秒)".into(),
                description: "单个 HTTP API 请求超时秒数".into(),
                field_type: ConfigFieldType::Integer {
                    min: Some(3),
                    max: Some(300),
                },
                default_value: ConfigValue::Integer(defaults::REQUEST_TIMEOUT_SECS),
                requires_restart: false,
                group: "网络传输".into(),
            },
            ConfigFieldDef {
                key: "download_idle_timeout_secs".into(), label: "下载无数据等待上限 (秒)".into(),
                description: "仅限制连续收不到数据的时长，不限制文件下载总时长；大整合包持续传输不会因总耗时超时。".into(),
                field_type: ConfigFieldType::Integer { min: Some(5), max: Some(1800) },
                default_value: ConfigValue::Integer(120), requires_restart: false, group: "网络传输".into(),
            },
            ConfigFieldDef {
                key: "download_retry_count".into(), label: "下载中断自动重试次数".into(),
                description: "网络中断、无数据超时及临时HTTP错误自动重试；支持Range时续传，最终仍校验完整哈希。".into(),
                field_type: ConfigFieldType::Integer { min: Some(0), max: Some(8) },
                default_value: ConfigValue::Integer(3), requires_restart: false, group: "网络传输".into(),
            },
            ConfigFieldDef {
                key: "download_concurrency".into(),
                label: "最大下载并发数".into(),
                description: "批量补全依赖模组时的最大并发协程数量 (推荐 5 ~ 20)".into(),
                field_type: ConfigFieldType::Integer {
                    min: Some(1),
                    max: Some(50),
                },
                default_value: ConfigValue::Integer(defaults::DOWNLOAD_CONCURRENCY),
                requires_restart: false,
                group: "性能并发".into(),
            },
            ConfigFieldDef {
                key: "cache_enabled".into(),
                label: "启用 CAS 内容寻址缓存".into(),
                description: "开启后自动对下载的 JAR 及整合包进行基于 SHA 哈希的内容寻址复用".into(),
                field_type: ConfigFieldType::Boolean,
                default_value: ConfigValue::Boolean(defaults::CACHE_ENABLED),
                requires_restart: false,
                group: "缓存优化".into(),
            },
            ConfigFieldDef {
                key: "cache_max_size_gb".into(),
                label: "缓存配额上限".into(),
                description: "磁盘 CAS 缓存的写入配额（最小调节单位 1 GB）。剩余空间不足时跳过缓存并直接交付文件；调低配额不会删除现有缓存。".into(),
                field_type: ConfigFieldType::Integer {
                    min: Some(1),
                    max: Some(2000),
                },
                default_value: ConfigValue::Integer(defaults::CACHE_MAX_SIZE_GB),
                requires_restart: false,
                group: "缓存优化".into(),
            },
            ConfigFieldDef {
                key: "delivery_strategy".into(),
                label: "缓存交付策略".into(),
                description: "从缓存交付到实例目录的方式 (hardlink_with_copy: 优先硬链接零拷贝; copy_only: 强制复制)".into(),
                field_type: ConfigFieldType::Enum {
                    options: vec!["hardlink_with_copy".into(), "copy_only".into()],
                },
                default_value: ConfigValue::String(defaults::DELIVERY_STRATEGY.into()),
                requires_restart: false,
                group: "缓存优化".into(),
            },
        ];
        fields.extend(crate::mod_enrichment::settings::schema());
        fields.extend(crate::catalog::schema());
        fields.extend(super::sources::schema());
        fields
    }
}

/// 兼容别名
pub use ArtifactFetcherConfigDef as ModpackFetcherConfigDef;
