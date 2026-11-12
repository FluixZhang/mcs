use super::*;
use crate::config::{ConfigFieldDef, ConfigFieldType, ConfigValue};

const SETTINGS: &[(&str, i64, i64, i64)] = &[
    ("catalog_search_cache_ttl_secs", 30, 0, 300),
    ("catalog_dictionary_cache_ttl_secs", 3600, 0, 86400),
    ("catalog_request_timeout_secs", 20, 3, 60),
    ("catalog_http_concurrency", 4, 1, 16),
    ("catalog_retry_count", 1, 0, 2),
];

pub fn schema() -> Vec<ConfigFieldDef> {
    SETTINGS.iter().map(|(key, default, minimum, maximum)| {
        let (label, description) = match *key {
            "catalog_search_cache_ttl_secs" => (
                "目录搜索与详情缓存时间（秒）",
                "新请求写入缓存的有效时间；0 禁止新缓存。已有条目按写入时的 TTL 到期，修改不立即清空。仅缓存成功结果。",
            ),
            "catalog_dictionary_cache_ttl_secs" => (
                "目录筛选字典缓存时间（秒）",
                "分类、MC 版本和许可证字典成功结果的缓存时间。0 禁止新缓存，已有条目仍按原 TTL 到期；字典失败不会伪装为空成功。",
            ),
            "catalog_request_timeout_secs" => (
                "目录上游请求总超时（秒）",
                "一次元数据请求的总时间预算，包含网络连接、读取响应、所有重试和退避；图标读取使用同一总预算。不含最多 5 秒的并发排队。",
            ),
            "catalog_http_concurrency" => (
                "目录上游最大并发数",
                "全目录共享的元数据和图标上游并发上限，下一次请求生效；降低不会取消在途请求。另有最多 32 个等待者、最长 5 秒的固定排队保护。",
            ),
            _ => (
                "目录临时失败重试次数",
                "网络连接失败和上游 5xx 的额外重试次数，受总请求超时约束。429 不立即重试，尊重 Retry-After（最多 24 小时）并对同平台共享冷却期；4xx 不重试。",
            ),
        };
        ConfigFieldDef {
            key: (*key).into(),
            label: label.into(),
            description: description.into(),
            field_type: ConfigFieldType::Integer { min: Some(*minimum), max: Some(*maximum) },
            default_value: ConfigValue::Integer(*default),
            requires_restart: false,
            group: "模组目录".into(),
        }
    }).collect()
}

impl Catalog {
    pub(super) async fn setting(&self, key: &str) -> u64 {
        let (_, default, minimum, maximum) = SETTINGS.iter()
            .find(|(candidate, _, _, _)| *candidate == key)
            .expect("catalog setting must be declared");
        self.store.get("fetcher", key).await.ok()
            .and_then(|value| value.as_i64())
            .filter(|value| value >= minimum && value <= maximum)
            .unwrap_or(*default) as u64
    }
}
