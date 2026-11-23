pub mod cache;
pub mod client;
pub mod curseforge;
mod defaults;
pub(crate) mod sources;
pub mod mock;
pub mod modrinth;
pub mod paper;
pub mod schema;
pub mod traits;
pub mod types;
pub mod vanilla;

pub use cache::*;
pub use client::*;
pub use curseforge::*;
pub use mock::*;
pub use modrinth::*;
pub use paper::*;
pub use schema::*;
pub use traits::*;
pub use types::*;
pub use vanilla::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigStore, ConfigValue, ConfigurableComponent, InMemoryConfigStore};
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_fetcher_schema_registration_and_defaults() {
        let store = InMemoryConfigStore::new();
        let schema_def = ModpackFetcherConfigDef;

        store
            .register_schema(schema_def.namespace(), schema_def.config_schema())
            .await
            .unwrap();

        // 验证默认并发数是 10
        let concurrency = store.get("fetcher", "download_concurrency").await.unwrap();
        assert_eq!(concurrency, ConfigValue::Integer(10));

        // 验证默认缓存开启
        let cache_enabled = store.get("fetcher", "cache_enabled").await.unwrap();
        assert_eq!(cache_enabled, ConfigValue::Boolean(true));

        // 尝试写入越界并发数 (max 50)
        let err = store
            .set("fetcher", "download_concurrency", ConfigValue::Integer(100))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("exceeds maximum"));
    }

    #[tokio::test]
    async fn test_disk_cas_cache_put_get_deliver() {
        let temp_dir = tempdir().unwrap();
        let cache = DiskCasArtifactCache::new(temp_dir.path().to_path_buf());

        // 1. 模拟一个下载完成的临时文件
        let temp_file = temp_dir.path().join("download_1.tmp");
        tokio::fs::write(&temp_file, b"test jar content 12345678").await.unwrap();

        let key = "sha1:7849fc32ce8499aabbccddeeff00112233445566";

        // 2. 存入 CAS 缓存
        let cached_path = cache.put(key, &temp_file, "create.jar").await.unwrap();
        assert!(cached_path.exists());
        assert!(!temp_file.exists()); // 确认已被原子移动

        // 3. 检查哈希分桶路径 (78/49)
        let path_str = cached_path.to_string_lossy();
        assert!(path_str.contains("sha1/78/49"));

        // 4. 查询缓存命中
        let hit = cache.get(key).await.unwrap();
        assert_eq!(hit, Some(cached_path.clone()));

        // 5. 交付文件到目标实例目录 (Hardlink 模式)
        let dest = temp_dir.path().join("instances/s1/mods/create.jar");
        DiskCasArtifactCache::deliver_file(
            &cached_path,
            &dest,
            DeliveryStrategy::HardlinkWithCopyFallback,
        )
        .await
        .unwrap();

        assert!(dest.exists());
        let content = tokio::fs::read(&dest).await.unwrap();
        assert_eq!(content, b"test jar content 12345678");

        // 6. 验证缓存池容量大小统计
        let size = cache.current_size().await.unwrap();
        assert_eq!(size, 25); // 25 bytes
    }
}
