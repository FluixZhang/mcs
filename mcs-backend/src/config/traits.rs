use crate::config::types::*;
use async_trait::async_trait;
use std::collections::HashMap;

/// 可被统一配置中心治理的组件特征
pub trait ConfigurableComponent: Send + Sync {
    /// 命名空间唯一标识 (如 "fetcher", "jvm", "installer")
    fn namespace(&self) -> &'static str;

    /// 组件展示名称
    fn display_name(&self) -> &'static str;

    /// 声明该组件拥有的全部配置项 Schema
    fn config_schema(&self) -> Vec<ConfigFieldDef>;
}

/// 组件配置持久化与读写存储抽象
#[async_trait]
pub trait ConfigStore: Send + Sync {
    /// 注册组件 Schema
    async fn register_schema(
        &self,
        namespace: &str,
        fields: Vec<ConfigFieldDef>,
    ) -> Result<(), ConfigError>;

    /// 获取特定命名空间声明的所有字段定义
    async fn get_schema(&self, namespace: &str) -> Result<Vec<ConfigFieldDef>, ConfigError>;

    /// 获取特定配置值 (优先使用已保存值，未设置则回退到 Schema 默认值)
    async fn get(&self, namespace: &str, key: &str) -> Result<ConfigValue, ConfigError>;

    /// 写入配置值 (依据 Schema 严格执行类型与边界校验)
    async fn set(
        &self,
        namespace: &str,
        key: &str,
        value: ConfigValue,
    ) -> Result<(), ConfigError>;

    /// 批量获取某个组件的所有生效配置键值对
    async fn get_all(&self, namespace: &str) -> Result<HashMap<String, ConfigValue>, ConfigError>;

    /// 重置某项配置为默认值
    async fn reset(&self, namespace: &str, key: &str) -> Result<ConfigValue, ConfigError>;

    /// 导出所有组件的配置集 (可选对敏感字段如 Secret 执行脱敏掩码 "******")
    async fn export_all(
        &self,
        mask_secrets: bool,
    ) -> Result<HashMap<String, HashMap<String, ConfigValue>>, ConfigError>;
}
