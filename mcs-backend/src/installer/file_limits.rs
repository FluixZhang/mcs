//! File acquisition limits are configured in MB (1 MB = 1024 * 1024 bytes).
use crate::config::{traits::ConfigStore, types::*};

#[derive(Debug, Clone, Copy)]
pub struct FileLimits {
    pub manual_file: u64,
    pub manual_task: u64,
    pub archive: u64,
    pub retained: u64,
    pub metadata: u64,
}
const MB: u64 = 1024 * 1024;
const FIELDS: [(&str, &str, i64, i64); 5] = [
    ("manual_mod_file_limit_mb", "模组上传/跨平台同步单文件上限 (MB)", 128, 1024),
    ("manual_mod_task_limit_mb", "人工介入任务文件总量上限 (MB)", 2048, 16384),
    ("import_archive_limit_mb", "整合包上传/远程下载上限 (MB)", 2048, 8192),
    ("retained_import_limit_mb", "导入包与人工上传缓存总量上限 (MB)", 8192, 65536),
    ("modrinth_metadata_limit_mb", "Modrinth 文件查询响应上限 (MB)", 1, 16),
];
impl FileLimits {
    pub async fn from_store(store: &dyn ConfigStore) -> Self {
        let mut values = [0u64; 5];
        let config = store.get_all("installer").await.unwrap_or_default();
        for (index, (key, _, default, max)) in FIELDS.iter().enumerate() {
            let mb = config.get(*key).and_then(|v| v.as_u64())
                .filter(|v| (1..=*max as u64).contains(v)).unwrap_or(*default as u64);
            values[index] = mb * MB;
        }
        Self { manual_file: values[0], manual_task: values[1], archive: values[2], retained: values[3], metadata: values[4] }
    }
}
pub fn schema() -> Vec<ConfigFieldDef> {
    FIELDS.iter().map(|(key, label, default, max)| ConfigFieldDef {
        key: (*key).into(), label: (*label).into(),
        description: "以 MB 配置（1 MB = 1024 × 1024 字节）；新请求即时生效，进行中的请求沿用开始时的限制。".into(),
        field_type: ConfigFieldType::Integer { min: Some(1), max: Some(*max) },
        default_value: ConfigValue::Integer(*default), requires_restart: false, group: "文件大小限制 (MB)".into(),
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::traits::ConfigurableComponent;
    #[tokio::test]
    async fn limits_are_mb_and_live_config_overrides_defaults() {
        let store = crate::config::InMemoryConfigStore::new();
        store.register_schema("installer", crate::installer::schema::InstallerConfigDef.config_schema()).await.unwrap();
        assert_eq!(FileLimits::from_store(&store).await.manual_file, 128 * MB);
        assert_eq!(FileLimits::from_store(&store).await.archive, 2048 * MB);
        store.set("installer", "manual_mod_file_limit_mb", ConfigValue::Integer(100)).await.unwrap();
        assert_eq!(FileLimits::from_store(&store).await.manual_file, 100 * MB);
    }
}
