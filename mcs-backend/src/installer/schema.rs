use crate::config::traits::ConfigurableComponent;
use crate::config::types::*;

/// Installer configuration schema.
///
/// The defaults below mirror the constants that used to be hardcoded in the
/// installer implementation (`loader.rs` / `staging.rs`). Declaring them here
/// keeps the runtime behaviour identical by default while making the values
/// visible and overridable through the shared `ConfigStore`.
pub struct InstallerConfigDef;

/// Headless loader installer timeout, in seconds (was `LOADER_INSTALL_TIMEOUT`).
const DEFAULT_LOADER_INSTALL_TIMEOUT_SECS: i64 = 900;
/// Maximum number of entries accepted from an archive (was `MAX_ENTRIES`).
const DEFAULT_MAX_ARCHIVE_ENTRIES: i64 = 20_000;
/// Maximum size of a single extracted archive file, in bytes (was `MAX_FILE`).
const DEFAULT_MAX_ARCHIVE_FILE_BYTES: i64 = 512 * 1024 * 1024;
/// Maximum aggregate extracted archive size, in bytes (was `MAX_TOTAL`).
const DEFAULT_MAX_ARCHIVE_TOTAL_BYTES: i64 = 2 * 1024 * 1024 * 1024;

impl ConfigurableComponent for InstallerConfigDef {
    fn namespace(&self) -> &'static str {
        "installer"
    }

    fn display_name(&self) -> &'static str {
        "服务端安装引擎 (Installer)"
    }

    fn config_schema(&self) -> Vec<ConfigFieldDef> {
        let mut fields = vec![
            ConfigFieldDef {
                key: "default_memory_mb".into(),
                label: "默认实例分配内存 (MB)".into(),
                description: "安装新服务端实例时未显式指定内存时的默认分配最大堆内存 (推荐 2048 ~ 8192)".into(),
                field_type: ConfigFieldType::Integer {
                    min: Some(512),
                    max: Some(65536),
                },
                default_value: ConfigValue::Integer(4096),
                requires_restart: false,
                group: "运行配置".into(),
            },
            ConfigFieldDef {
                key: "loader_install_timeout_secs".into(),
                label: "Loader 无头安装超时 (秒)".into(),
                description: "无头执行 Forge/NeoForge 安装器的最长等待秒数；超时中止安装，禁止回退原版入口。".into(),
                field_type: ConfigFieldType::Integer {
                    min: Some(1),
                    max: Some(3600),
                },
                default_value: ConfigValue::Integer(DEFAULT_LOADER_INSTALL_TIMEOUT_SECS),
                requires_restart: false,
                group: "安装超时".into(),
            },
            ConfigFieldDef {
                key: "max_archive_entries".into(),
                label: "归档最大条目数".into(),
                description: "解压整合包/服务端归档时允许的最大条目数量，防止 ZIP 炸弹式的海量小文件。".into(),
                field_type: ConfigFieldType::Integer {
                    min: Some(1),
                    max: Some(1_000_000),
                },
                default_value: ConfigValue::Integer(DEFAULT_MAX_ARCHIVE_ENTRIES),
                requires_restart: false,
                group: "归档安全".into(),
            },
            ConfigFieldDef {
                key: "max_archive_file_bytes".into(),
                label: "归档单文件上限 (字节)".into(),
                description: "归档中单个文件解压后的最大字节数，超过即拒绝整个归档。".into(),
                field_type: ConfigFieldType::Integer {
                    min: Some(1),
                    max: Some(8 * 1024 * 1024 * 1024),
                },
                default_value: ConfigValue::Integer(DEFAULT_MAX_ARCHIVE_FILE_BYTES),
                requires_restart: false,
                group: "归档安全".into(),
            },
            ConfigFieldDef {
                key: "max_archive_total_bytes".into(),
                label: "归档解压总量上限 (字节)".into(),
                description: "归档解压后所有文件累计的最大字节数，同时约束声明的与实际的解压总量。".into(),
                field_type: ConfigFieldType::Integer {
                    min: Some(1),
                    max: Some(32 * 1024 * 1024 * 1024),
                },
                default_value: ConfigValue::Integer(DEFAULT_MAX_ARCHIVE_TOTAL_BYTES),
                requires_restart: false,
                group: "归档安全".into(),
            },
        ];
        fields.extend(super::file_limits::schema());
        fields
    }
}
