//! Live resource limits for the read-only mod dependency view.
use crate::config::{ConfigFieldDef, ConfigFieldType, ConfigStore, ConfigValue};
use std::collections::HashMap;

pub(crate) const NAMESPACE: &str = "mod_relations";
pub(crate) const LABEL: &str = "模组依赖关系";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelationSettings {
    pub max_bytes: usize,
    pub max_work: usize,
    pub max_edges: usize,
    pub per_direction: usize,
    pub max_label_keys: usize,
    pub max_graph_nodes: usize,
}

#[derive(Clone, Copy)]
struct Limit {
    key: &'static str,
    default: usize,
    min: usize,
    max: usize,
    label: &'static str,
    description: &'static str,
}

const MAX_BYTES: Limit = Limit { key: "max_bytes", default: 8 << 20, min: 1 << 10, max: 64 << 20,
    label: "关系数据容量上限", description: "限制关系构建和展示阶段各自允许的关系数据量，不是整个 HTTP 响应或模组文件的大小。调大可展示更多关系，但会增加内存用量和响应大小。" };
const MAX_WORK: Limit = Limit {
    key: "max_work",
    default: 131_072,
    min: 1,
    max: 1_048_576,
    label: "关系构建步数上限",
    description: "每次构建关系视图允许的工作步数。调大可处理更复杂的依赖，但会延长请求耗时。",
};
const MAX_EDGES: Limit = Limit {
    key: "max_edges",
    default: 8192,
    min: 1,
    max: 65_536,
    label: "关系条数上限",
    description: "每次构建可保留的不同依赖关系总数。调大可收录更多关系，但会增加内存用量。",
};
const PER_DIRECTION: Limit = Limit {
    key: "per_direction",
    default: 100,
    min: 1,
    max: 2048,
    label: "单个模组每个方向的关系上限",
    description: "分别限制单个模组正向依赖和反向依赖的展示条数。调大可显示更长的列表。",
};
const MAX_LABEL_KEYS: Limit = Limit {
    key: "max_label_keys",
    default: 2048,
    min: 1,
    max: 16_384,
    label: "关系名称索引上限",
    description:
        "分别限制项目名称和版本归属索引的键数。调大有助于显示更多依赖名称，但会增加内存用量。",
};
const MAX_GRAPH_NODES: Limit = Limit {
    key: "max_graph_nodes",
    default: 64,
    min: 1,
    max: 1024,
    label: "单个缓存图节点上限",
    description:
        "提取展示名称时，跳过节点数超过此值的缓存依赖图。调大可读取更大的图，但会增加处理耗时。",
};
const LIMITS: [Limit; 6] = [
    MAX_BYTES,
    MAX_WORK,
    MAX_EDGES,
    PER_DIRECTION,
    MAX_LABEL_KEYS,
    MAX_GRAPH_NODES,
];

pub(crate) fn schema() -> Vec<ConfigFieldDef> {
    LIMITS
        .iter()
        .map(|limit| ConfigFieldDef {
            key: limit.key.into(),
            label: limit.label.into(),
            description: limit.description.into(),
            field_type: ConfigFieldType::Integer {
                min: Some(limit.min as i64),
                max: Some(limit.max as i64),
            },
            default_value: ConfigValue::Integer(limit.default as i64),
            requires_restart: false,
            group: LABEL.into(),
        })
        .collect()
}

impl RelationSettings {
    fn from_values(values: &HashMap<String, ConfigValue>) -> Self {
        let read = |limit: Limit| {
            values
                .get(limit.key)
                .and_then(ConfigValue::as_i64)
                .and_then(|v| usize::try_from(v).ok())
                .filter(|v| (limit.min..=limit.max).contains(v))
                .unwrap_or(limit.default)
        };
        Self {
            max_bytes: read(MAX_BYTES),
            max_work: read(MAX_WORK),
            max_edges: read(MAX_EDGES),
            per_direction: read(PER_DIRECTION),
            max_label_keys: read(MAX_LABEL_KEYS),
            max_graph_nodes: read(MAX_GRAPH_NODES),
        }
    }

    /// Take one consistent snapshot per request; invalid or absent values use the field default.
    pub async fn from_store(store: &dyn ConfigStore) -> Self {
        Self::from_values(&store.get_all(NAMESPACE).await.unwrap_or_default())
    }
}

impl Default for RelationSettings {
    fn default() -> Self {
        Self::from_values(&HashMap::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::InMemoryConfigStore;

    #[tokio::test]
    async fn validates_limits_and_reads_live_overrides() {
        let store = InMemoryConfigStore::new();
        let defaults = RelationSettings {
            max_bytes: 8 << 20,
            max_work: 131_072,
            max_edges: 8192,
            per_direction: 100,
            max_label_keys: 2048,
            max_graph_nodes: 64,
        };
        assert_eq!(RelationSettings::default(), defaults);
        assert_eq!(RelationSettings::from_store(&store).await, defaults);
        crate::api_ops::register_default_schemas(&store).await;
        assert_eq!(RelationSettings::from_store(&store).await, defaults);
        for limit in LIMITS {
            let set = |v| store.set(NAMESPACE, limit.key, v);
            for invalid in [
                ConfigValue::Integer(limit.min as i64 - 1),
                ConfigValue::Integer(limit.max as i64 + 1),
                ConfigValue::String("2".into()),
            ] {
                assert!(set(invalid).await.is_err());
            }
            set(ConfigValue::Integer(limit.min as i64)).await.unwrap();
            set(ConfigValue::Integer(limit.max as i64)).await.unwrap();
        }
        assert_eq!(
            RelationSettings::from_store(&store).await,
            RelationSettings {
                max_bytes: MAX_BYTES.max,
                max_work: MAX_WORK.max,
                max_edges: MAX_EDGES.max,
                per_direction: PER_DIRECTION.max,
                max_label_keys: MAX_LABEL_KEYS.max,
                max_graph_nodes: MAX_GRAPH_NODES.max,
            }
        );
        for limit in LIMITS {
            store.reset(NAMESPACE, limit.key).await.unwrap();
        }
        assert_eq!(RelationSettings::from_store(&store).await, defaults);
    }
}
