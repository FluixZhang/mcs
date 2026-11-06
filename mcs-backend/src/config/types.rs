use serde::{Deserialize, Serialize};

/// 配置字段的数据类型及取值边界约束
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConfigFieldType {
    /// 布尔开关
    Boolean,
    /// 有界整数
    Integer {
        min: Option<i64>,
        max: Option<i64>,
    },
    /// 有界浮点数
    Float {
        min: Option<f64>,
        max: Option<f64>,
    },
    /// 字符串（支持长度校验）
    String {
        min_len: Option<usize>,
        max_len: Option<usize>,
    },
    /// 有限枚举选项
    Enum {
        options: Vec<String>,
    },
    /// 敏感保密字符串 (如 API Key，查询与日志时自动掩码)
    Secret,
    /// 路径 (文件夹或文件)
    Path,
}

/// 强类型配置值
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConfigValue {
    Boolean(bool),
    Integer(i64),
    Float(f64),
    String(String),
}

impl ConfigValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Integer(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Integer(i) if *i >= 0 => Some(*i as u64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(f) => Some(*f),
            Self::Integer(i) => Some(*i as f64),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Boolean(b) => Some(*b),
            _ => None,
        }
    }

    /// Mask a value for display. A non-empty string becomes the fixed
    /// placeholder `******`; every other value is returned unchanged. This is
    /// the single definition of secret redaction shared by every store.
    pub fn masked(&self) -> ConfigValue {
        match self {
            Self::String(text) if !text.is_empty() => Self::String("******".into()),
            other => other.clone(),
        }
    }
}

/// 由组件主动声明的配置项定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigFieldDef {
    /// 字段键名 (命名空间内唯一，推荐 snake_case)
    pub key: String,
    /// UI 友好展示标签
    pub label: String,
    /// 详细说明文档，解释作用与副作用
    pub description: String,
    /// 字段类型与范围限制
    pub field_type: ConfigFieldType,
    /// 默认初始值
    pub default_value: ConfigValue,
    /// 修改后是否需要重启整个服务才能生效
    pub requires_restart: bool,
    /// 逻辑分组分类 (如 "网络参数", "存储缓存", "安全认证")
    pub group: String,
}

/// 配置操作统一错误定义
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("Namespace not registered: {0}")]
    NamespaceNotFound(String),

    #[error("Unknown config key '{key}' in namespace '{namespace}'")]
    KeyNotFound {
        namespace: String,
        key: String,
    },

    #[error("Invalid value for '{key}': {reason}")]
    ValidationError {
        key: String,
        reason: String,
    },

    #[error("Store error: {0}")]
    StoreError(String),
}
