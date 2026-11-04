use std::collections::HashMap;
use std::env;
use std::fmt;
use std::sync::{Arc, RwLock};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SecretError {
    #[error("Secret key '{0}' not found: corresponding environment variable is missing or empty")]
    MissingSecret(String),
}

/// 安全存储的机密值 (Display 与 Debug 均自动脱敏显示 [REDACTED])
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(String);

impl SecretValue {
    pub fn new<S: Into<String>>(value: S) -> Self {
        Self(value.into())
    }

    /// 显式获取未脱敏的机密文本
    pub fn expose_secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[REDACTED]")
    }
}

impl fmt::Display for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[REDACTED]")
    }
}

/// 机密获取契约
pub trait SecretStore: Send + Sync {
    /// 获取指定机密，若不存在或为空必须返回错误
    fn get_secret(&self, key: &str) -> Result<SecretValue, SecretError>;
}

/// 基于环境变量加载的机密存储器
pub struct EnvSecretStore {
    // 缓存或测试时手动覆写表
    overrides: RwLock<HashMap<String, String>>,
}

impl EnvSecretStore {
    pub fn new() -> Self {
        Self {
            overrides: RwLock::new(HashMap::new()),
        }
    }

    /// 用于测试或临时动态注入覆写机密
    pub fn with_override(self, key: &str, val: &str) -> Self {
        self.overrides.write().unwrap().insert(key.to_string(), val.to_string());
        self
    }

    pub fn set_override(&self, key: &str, val: &str) {
        self.overrides.write().unwrap().insert(key.to_string(), val.to_string());
    }

    /// 将逻辑键名映射为标准环境变量名称
    /// 例如: "curseforge_api_key" -> ["CURSE_FORGE_API_KEY", "CURSEFORGE_API_KEY"]
    fn candidate_env_vars(key: &str) -> Vec<String> {
        let mut candidates = Vec::new();
        // 1. 原始大写下划线形式
        let upper = key.to_uppercase();
        candidates.push(upper.clone());

        // 2. 常见特定映射
        if key == "curseforge_api_key" || key == "curse_forge_api_key" {
            candidates.push("CURSE_FORGE_API_KEY".to_string());
            candidates.push("CURSEFORGE_API_KEY".to_string());
        }

        candidates.dedup();
        candidates
    }
}

impl Default for EnvSecretStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SecretStore for EnvSecretStore {
    fn get_secret(&self, key: &str) -> Result<SecretValue, SecretError> {
        // 1. 优先检查动态覆写
        if let Ok(map) = self.overrides.read() {
            if let Some(val) = map.get(key) {
                if !val.trim().is_empty() {
                    return Ok(SecretValue::new(val));
                }
            }
        }

        // 2. 尝试从环境变量读取候选名称
        let candidates = Self::candidate_env_vars(key);
        for env_name in &candidates {
            if let Ok(val) = env::var(env_name) {
                if !val.trim().is_empty() {
                    return Ok(SecretValue::new(val));
                }
            }
        }

        // 3. 未找到或值为空，严格返回错误
        Err(SecretError::MissingSecret(format!(
            "{} (searched env vars: {:?})",
            key, candidates
        )))
    }
}

pub type DynSecretStore = Arc<dyn SecretStore>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_secret_redaction() {
        let sec = SecretValue::new("super_secret_token_123");
        assert_eq!(format!("{}", sec), "[REDACTED]");
        assert_eq!(format!("{:?}", sec), "[REDACTED]");
        assert_eq!(sec.expose_secret(), "super_secret_token_123");
    }

    #[test]
    fn test_missing_env_secret_returns_error() {
        let store = EnvSecretStore::new();
        let res = store.get_secret("non_existent_key_xyz_999");
        assert!(matches!(res, Err(SecretError::MissingSecret(_))));
    }

    #[test]
    fn test_env_secret_loading() {
        env::set_var("TEST_SAMPLE_SECRET_KEY", "my_val_456");
        let store = EnvSecretStore::new();
        let res = store.get_secret("test_sample_secret_key").unwrap();
        assert_eq!(res.expose_secret(), "my_val_456");
        env::remove_var("TEST_SAMPLE_SECRET_KEY");
    }

    #[test]
    fn test_override_secret() {
        let store = EnvSecretStore::new().with_override("curseforge_api_key", "override_key_abc");
        let res = store.get_secret("curseforge_api_key").unwrap();
        assert_eq!(res.expose_secret(), "override_key_abc");
    }
}
