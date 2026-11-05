# 组件配置中心设计 (Component ConfigStore & Fetcher Schema)

状态：技术方案与部分实现并存。现有 `src/config/{store,validator,types}.rs` 提供 `InMemoryConfigStore`、Schema 注册、类型/范围/长度/枚举校验及显式 `export_all(true)` 脱敏。当前读取优先级是“内存写入值 > Schema 默认值”，不是本文目标中的全局环境覆盖；正则校验、SQLite 持久化、热更新通知和管理 HTTP/UI 尚未完整落地。SecretStore 的环境机密加载是独立机制，普通 `get/get_all` 不自动脱敏；Fetcher 仍兼容 ConfigStore 中的 CurseForge key。Fetcher 默认值已集中在 `src/fetcher/defaults.rs`，但 Schema 的 `request_timeout_secs` 默认 30 秒与实际统一 HTTP client 的 120 秒仍是两个不同现状，不能声称 Schema 超时已动态作用于 client；Bridge Schema 默认值从 `BridgeConfig::default()` 派生。下文保留统一治理所有核心组件的目标设计，不代表全部实现。

---

## 1. 目标与设计原则

随着系统功能扩展，多个核心组件都会引入大量可调参数（网络超时、并发度、存储配额、API 密钥等）。
为了避免各组件自行读取环境变量或散落配置导致难以管理、校验和测试，设计 **统一组件配置中心 (`ConfigStore`)**。

### 核心架构原则：
1. **组件自描述 (Schema by Component)**：
   配置项的类型、范围、默认值、描述与分组**由组件自身（如 Fetcher）声明定义**，ConfigStore 本身不硬编码任何具体业务字段。
2. **强类型与严格自检校验 (Strict Validation)**：
   任何配置的写入都必须依据组件声明的 Schema 执行类型核验、范围（Min/Max）校验、正则校验与枚举选项检查；不合法值在入口处被拒绝。
3. **安全脱敏与凭据保护 (Secret Masking)**：
   区分普通配置与敏感密钥（`is_secret`，如 API Key），前端查询或导出日志时自动脱敏（`******`），严防密钥泄露。
4. **支持纯内存存储 (In-Memory First for Testability)**：
   抽象 `ConfigStore` 接口，单测使用 `InMemoryConfigStore`，秒级完成测试，零外部文件与数据库依赖。
5. **分层覆盖与默认值回退 (Fallback Hierarchy)**：
   取值优先级：**动态写入值 > 环境变量覆盖 > Schema 声明的默认值**。未显式配置时自动无缝回退到合理默认值。

---

## 2. 核心架构与交互时序

```text
 ┌───────────────────────────┐      1. 注册自描述 Schema (声明类型、范围、默认值)
 │   ModpackFetcherComponent │ ────────────────────────────────────────────────────────┐
 └───────────────────────────┘                                                         │
                                                                                       ▼
 ┌───────────────────────────┐      2. 读取/写入配置 (校验值是否在范围内)    ┌───────────────────────────┐
 │   管理员 / Web API / CLI  │ ───────────────────────────────────────> │        ConfigStore        │
 └───────────────────────────┘                                          │  (管理校验、版本、持久化) │
                                                                        └─────────────┬─────────────┘
                                                                                      │
                                                                        ┌─────────────┴─────────────┐
                                                                        ▼                           ▼
                                                                ┌──────────────┐            ┌───────────────┐
                                                                │InMemoryStore │(单测与缓存) │ File/Sqlite   │(生产持久化)
                                                                └──────────────┘            └───────────────┘
```

---

## 3. Schema 元数据模型设计 (Domain Contracts)

### 3.1 字段类型与约束枚举 (`ConfigFieldType`)

```rust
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
    /// 字符串（支持长度与正则表达式校验）
    String {
        min_len: Option<usize>,
        max_len: Option<usize>,
        regex_pattern: Option<String>,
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
```

### 3.2 配置值载体 (`ConfigValue`)

```rust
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
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Integer(i) if *i >= 0 => Some(*i as u64),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Boolean(b) => Some(*b),
            _ => None,
        }
    }
}
```

### 3.3 字段规约描述模型 (`ConfigFieldDef`)

```rust
/// 由组件主动声明的配置项定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigFieldDef {
    /// 字段键名 (命名空间内唯一，推荐 snake_case，如 "request_timeout_secs")
    pub key: String,
    /// UI 友好展示标签 (如 "请求超时时间 (秒)")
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
```

### 3.4 组件自描述接口 (`ConfigurableComponent`)

任何组件只需实现该接口，即可被 ConfigStore 统一自动发现和托管：

```rust
pub trait ConfigurableComponent: Send + Sync {
    /// 命名空间唯一标识 (如 "fetcher", "jvm", "installer", "supervisor")
    fn namespace(&self) -> &'static str;

    /// 组件展示名称
    fn display_name(&self) -> &'static str;

    /// 声明该组件拥有的全部配置字段定义
    fn config_schema(&self) -> Vec<ConfigFieldDef>;
}
```

---

## 4. ConfigStore 存储特征抽象与实现

```rust
use async_trait::async_trait;
use std::collections::HashMap;

/// 配置操作统一错误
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

#[async_trait]
pub trait ConfigStore: Send + Sync {
    /// 1. 注册组件 Schema
    async fn register_schema(
        &self,
        namespace: &str,
        fields: Vec<ConfigFieldDef>,
    ) -> Result<(), ConfigError>;

    /// 2. 获取组件已注册的 Schema
    async fn get_schema(&self, namespace: &str) -> Result<Vec<ConfigFieldDef>, ConfigError>;

    /// 3. 获取特定配置值 (优先读取保存值，未设置则自动返回 Schema 默认值)
    async fn get(
        &self,
        namespace: &str,
        key: &str,
    ) -> Result<ConfigValue, ConfigError>;

    /// 4. 写入配置值 (强制依照对应的 Schema 执行校验)
    async fn set(
        &self,
        namespace: &str,
        key: &str,
        value: ConfigValue,
    ) -> Result<(), ConfigError>;

    /// 5. 批量获取某个组件的生效配置映射表
    async fn get_all(
        &self,
        namespace: &str,
    ) -> Result<HashMap<String, ConfigValue>, ConfigError>;

    /// 6. 重置某项为默认值
    async fn reset(
        &self,
        namespace: &str,
        key: &str,
    ) -> Result<ConfigValue, ConfigError>;

    /// 7. 导出所有组件配置 (支持选择是否对 Secret 字段掩码为 "******")
    async fn export_all(
        &self,
        mask_secrets: bool,
    ) -> Result<HashMap<String, HashMap<String, ConfigValue>>, ConfigError>;
}
```

### 存储实现策略：
- **`InMemoryConfigStore` (测试实现)**：
  内部维护 `schemas: RwLock<HashMap<String, HashMap<String, ConfigFieldDef>>>` 与 `values: RwLock<HashMap<String, HashMap<String, ConfigValue>>>`，单测纯内存运行，毫秒级断言。
- **`JsonFileConfigStore` / `SqliteConfigStore` (生产持久化)**：
  将非默认值的自定义覆盖保存到 `/data/srv/mcs/conf/components.json`，原子写回防止写入半截损坏。

---

## 5. Fetcher 组件的配置规约定义 (Fetcher Schema Specification)

`ModpackFetcher` 实现 `ConfigurableComponent`，为自身声明完整、严谨的配置规约：

| 字段键名 (`key`) | 类型与范围限制 | 默认值 | 敏感? | 描述与用途 | 分组 |
|---|---|---|:---:|---|---|
| `curseforge_api_key` | `Secret` | `""` | **是** | CurseForge 官方 Core API 密钥。若未配置，CurseForge 整合包检索与直链功能将受限。 | 平台认证 |
| `modrinth_base_url` | `String (URL 格式)` | `"https://api.modrinth.com/v2"` | 否 | Modrinth 官方 API 端点基址，支持配置反代加速镜像。 | 平台接入 |
| `curseforge_base_url` | `String (URL 格式)` | `"https://api.curseforge.com/v1"` | 否 | CurseForge 官方 API 端点基址，支持配置反代加速镜像。 | 平台接入 |
| `user_agent` | `String (min: 5, max: 120)` | `"mcs-platform/0.1.0"` | 否 | 发起 HTTP 请求时的客户端标识，Modrinth 要求包含合规说明。 | 网络传输 |
| `request_timeout_secs` | `Integer (min: 3, max: 300)` | `30` | 否 | 单个 HTTP API 请求超时秒数。遇弱网环境可适当调大。 | 网络传输 |
| `download_timeout_secs`| `Integer (min: 10, max: 3600)`| `600` | 否 | 单个大型压缩包（如大模组包）流式下载的最长生命周期。 | 网络传输 |
| `max_retries` | `Integer (min: 0, max: 10)` | `3` | 否 | 遇网络抖动（502/503/504/连接重置）时的最大自动重试次数。 | 网络传输 |
| `retry_initial_backoff_ms`| `Integer (min: 100, max: 10000)`| `500` | 否 | 失败重试的指数退避初始延迟（毫秒）。 | 网络传输 |
| `download_concurrency` | `Integer (min: 1, max: 50)` | `10` | 否 | 批量下载整合包模组依赖时的最大并发网络任务数。 | 性能并发 |
| `cache_enabled` | `Boolean` | `true` | 否 | 是否启用本地 CAS 内容寻址制品缓存与元数据缓存。 | 缓存优化 |
| `cache_dir` | `Path` | `"/data/srv/mcs/data/cache"` | 否 | CAS 二进制制品池（`artifacts/`）与元数据的持久化存储根目录。 | 缓存优化 |
| `cache_max_size_gb` | `Integer (min: 1, max: 2000)`| `20` | 否 | 本地 CAS 缓存池最大磁盘配额（GB），达到高水位线时自动触发 LRU 修剪。 | 缓存优化 |
| `delivery_strategy` | `Enum ["hardlink_with_copy", "copy_only"]` | `"hardlink_with_copy"` | 否 | 从缓存交付到实例目录的方式：优先硬链接零拷贝，失败自动回退快速复制。 | 缓存优化 |

### 5.1 代码示例：Fetcher 组件声明其 Schema

```rust
impl ConfigurableComponent for ModpackFetcher {
    fn namespace(&self) -> &'static str {
        "fetcher"
    }

    fn display_name(&self) -> &'static str {
        "整合包网络与下载组件 (ModpackFetcher)"
    }

    fn config_schema(&self) -> Vec<ConfigFieldDef> {
        vec![
            ConfigFieldDef {
                key: "curseforge_api_key".into(),
                label: "CurseForge API 密钥".into(),
                description: "用于访问 CurseForge Eternal API 的密钥凭据，可在 CF 后台免费申请".into(),
                field_type: ConfigFieldType::Secret,
                default_value: ConfigValue::String("".into()),
                requires_restart: false,
                group: "平台认证".into(),
            },
            ConfigFieldDef {
                key: "download_concurrency".into(),
                label: "最大下载并发数".into(),
                description: "批量补全依赖模组时的最大并发协程数量 (推荐 5 ~ 20)".into(),
                field_type: ConfigFieldType::Integer { min: Some(1), max: Some(50) },
                default_value: ConfigValue::Integer(10),
                requires_restart: false,
                group: "性能并发".into(),
            },
            ConfigFieldDef {
                key: "cache_max_size_gb".into(),
                label: "缓存配额上限 (GB)".into(),
                description: "磁盘 CAS 缓存的最大允许大小，超过 90% 将自动触发 LRU 淘汰清理".into(),
                field_type: ConfigFieldType::Integer { min: Some(1), max: Some(2000) },
                default_value: ConfigValue::Integer(20),
                requires_restart: false,
                group: "缓存优化".into(),
            },
            // ... 其余字段
        ]
    }
}
```

---

## 6. 校验机制与错误防御

当调用 `config_store.set("fetcher", "download_concurrency", ConfigValue::Integer(100))` 时：
1. 校验器发现当前字段的 `max = Some(50)`；
2. 校验失败，直接抛出强类型错误：
   `ConfigError::ValidationError { key: "download_concurrency", reason: "Value 100 exceeds maximum allowed limit 50" }`；
3. 数据库与内存中保留原有合法配置，确保系统运行参数绝对安全可靠。

---

## 7. 纯内存独立测试设计

通过 `InMemoryConfigStore`，单元测试无需创建临时文件，直接测试全流程：
- 注册组件 Schema；
- 未设值时正确取回组件默认值；
- 尝试传入越界值（如并发数设为 -5，字符串设为非法枚举），断言校验器拒绝；
- 写入合法值后断言实时生效；
- 导出时验证 `curseforge_api_key` 自动被掩码为 `"******"`。
