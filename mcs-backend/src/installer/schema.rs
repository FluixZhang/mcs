use crate::config::traits::ConfigurableComponent;
use crate::config::types::*;

pub struct InstallerConfigDef;

impl ConfigurableComponent for InstallerConfigDef {
    fn namespace(&self) -> &'static str {
        "installer"
    }

    fn display_name(&self) -> &'static str {
        "服务端安装引擎 (Installer)"
    }

    fn config_schema(&self) -> Vec<ConfigFieldDef> {
        vec![
            ConfigFieldDef {
                key: "mojang_manifest_url".into(),
                label: "Mojang Version Manifest 网址".into(),
                description: "官方全版本 Minecraft 基础元数据 Manifest 地址，支持配置镜像代理".into(),
                field_type: ConfigFieldType::String {
                    min_len: Some(10),
                    max_len: Some(255),
                },
                default_value: ConfigValue::String(
                    "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json".into(),
                ),
                requires_restart: false,
                group: "官方数据源".into(),
            },
            ConfigFieldDef {
                key: "papermc_api_base_url".into(),
                label: "PaperMC API 基础端点".into(),
                description: "PaperMC 官方 API v3 基础端点，支持配置国内或自建加速反代".into(),
                field_type: ConfigFieldType::String {
                    min_len: Some(10),
                    max_len: Some(255),
                },
                default_value: ConfigValue::String("https://fill.papermc.io/v3".into()),
                requires_restart: false,
                group: "官方数据源".into(),
            },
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
                key: "api_timeout_secs".into(),
                label: "元数据 API 超时时间 (秒)".into(),
                description: "查询 Mojang 或 PaperMC 远程版本元数据时的网络超时上限".into(),
                field_type: ConfigFieldType::Integer {
                    min: Some(3),
                    max: Some(120),
                },
                default_value: ConfigValue::Integer(15),
                requires_restart: false,
                group: "网络传输".into(),
            },
        ]
    }
}
