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
        ]
    }
}
