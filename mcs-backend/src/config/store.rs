use crate::config::traits::ConfigStore;
use crate::config::types::*;
use crate::config::validator::validate_field_value;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 纯内存组件配置存储实现 (用于单元测试与快速开发)
#[derive(Debug, Default, Clone)]
pub struct InMemoryConfigStore {
    schemas: Arc<RwLock<HashMap<String, HashMap<String, ConfigFieldDef>>>>,
    values: Arc<RwLock<HashMap<String, HashMap<String, ConfigValue>>>>,
}

impl InMemoryConfigStore {
    pub fn new() -> Self {
        Self {
            schemas: Arc::new(RwLock::new(HashMap::new())),
            values: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

#[async_trait]
impl ConfigStore for InMemoryConfigStore {
    async fn register_schema(
        &self,
        namespace: &str,
        fields: Vec<ConfigFieldDef>,
    ) -> Result<(), ConfigError> {
        let mut map = HashMap::new();
        for field in fields {
            map.insert(field.key.clone(), field);
        }
        self.schemas.write().await.insert(namespace.to_string(), map);
        Ok(())
    }

    async fn get_schema(&self, namespace: &str) -> Result<Vec<ConfigFieldDef>, ConfigError> {
        let lock = self.schemas.read().await;
        let map = lock.get(namespace).ok_or_else(|| {
            ConfigError::NamespaceNotFound(namespace.to_string())
        })?;
        Ok(map.values().cloned().collect())
    }

    async fn get(&self, namespace: &str, key: &str) -> Result<ConfigValue, ConfigError> {
        let schemas_lock = self.schemas.read().await;
        let schema_map = schemas_lock.get(namespace).ok_or_else(|| {
            ConfigError::NamespaceNotFound(namespace.to_string())
        })?;

        let field_def = schema_map.get(key).ok_or_else(|| ConfigError::KeyNotFound {
            namespace: namespace.to_string(),
            key: key.to_string(),
        })?;

        let values_lock = self.values.read().await;
        if let Some(ns_values) = values_lock.get(namespace) {
            if let Some(val) = ns_values.get(key) {
                return Ok(val.clone());
            }
        }

        // 未配置则回退到默认值
        Ok(field_def.default_value.clone())
    }

    async fn set(
        &self,
        namespace: &str,
        key: &str,
        value: ConfigValue,
    ) -> Result<(), ConfigError> {
        let schemas_lock = self.schemas.read().await;
        let schema_map = schemas_lock.get(namespace).ok_or_else(|| {
            ConfigError::NamespaceNotFound(namespace.to_string())
        })?;

        let field_def = schema_map.get(key).ok_or_else(|| ConfigError::KeyNotFound {
            namespace: namespace.to_string(),
            key: key.to_string(),
        })?;

        // 依据声明的 Schema 边界执行严格校验
        validate_field_value(field_def, &value)?;

        let mut values_lock = self.values.write().await;
        values_lock
            .entry(namespace.to_string())
            .or_default()
            .insert(key.to_string(), value);

        Ok(())
    }

    async fn get_all(&self, namespace: &str) -> Result<HashMap<String, ConfigValue>, ConfigError> {
        let schemas_lock = self.schemas.read().await;
        let schema_map = schemas_lock.get(namespace).ok_or_else(|| {
            ConfigError::NamespaceNotFound(namespace.to_string())
        })?;

        let values_lock = self.values.read().await;
        let custom_values = values_lock.get(namespace);

        let mut result = HashMap::new();
        for (k, field_def) in schema_map {
            if let Some(val) = custom_values.and_then(|m| m.get(k)) {
                result.insert(k.clone(), val.clone());
            } else {
                result.insert(k.clone(), field_def.default_value.clone());
            }
        }

        Ok(result)
    }

    async fn reset(&self, namespace: &str, key: &str) -> Result<ConfigValue, ConfigError> {
        let schemas_lock = self.schemas.read().await;
        let schema_map = schemas_lock.get(namespace).ok_or_else(|| {
            ConfigError::NamespaceNotFound(namespace.to_string())
        })?;

        let field_def = schema_map.get(key).ok_or_else(|| ConfigError::KeyNotFound {
            namespace: namespace.to_string(),
            key: key.to_string(),
        })?;

        let mut values_lock = self.values.write().await;
        if let Some(ns_values) = values_lock.get_mut(namespace) {
            ns_values.remove(key);
        }

        Ok(field_def.default_value.clone())
    }

    async fn export_all(
        &self,
        mask_secrets: bool,
    ) -> Result<HashMap<String, HashMap<String, ConfigValue>>, ConfigError> {
        let schemas_lock = self.schemas.read().await;
        let values_lock = self.values.read().await;

        let mut root = HashMap::new();

        for (ns, schema_map) in schemas_lock.iter() {
            let mut ns_map = HashMap::new();
            let custom_values = values_lock.get(ns);

            for (k, field_def) in schema_map {
                let val = if let Some(cv) = custom_values.and_then(|m| m.get(k)) {
                    cv.clone()
                } else {
                    field_def.default_value.clone()
                };

                // 秘密脱敏
                let final_val = if mask_secrets && field_def.field_type == ConfigFieldType::Secret {
                    if let ConfigValue::String(ref s) = val {
                        if s.is_empty() {
                            ConfigValue::String("".to_string())
                        } else {
                            ConfigValue::String("******".to_string())
                        }
                    } else {
                        val
                    }
                } else {
                    val
                };

                ns_map.insert(k.clone(), final_val);
            }
            root.insert(ns.clone(), ns_map);
        }

        Ok(root)
    }
}
