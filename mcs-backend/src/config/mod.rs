pub mod file_store;
pub mod store;
pub mod traits;
pub mod types;
pub mod validator;

pub use file_store::*;
pub use store::*;
pub use traits::*;
pub use types::*;
pub use validator::*;

#[cfg(test)]
mod tests {
    use super::*;

    struct MockComponent;

    impl ConfigurableComponent for MockComponent {
        fn namespace(&self) -> &'static str {
            "demo"
        }

        fn display_name(&self) -> &'static str {
            "Demo Component"
        }

        fn config_schema(&self) -> Vec<ConfigFieldDef> {
            vec![
                ConfigFieldDef {
                    key: "timeout_secs".into(),
                    label: "Timeout".into(),
                    description: "Request timeout".into(),
                    field_type: ConfigFieldType::Integer {
                        min: Some(1),
                        max: Some(60),
                    },
                    default_value: ConfigValue::Integer(30),
                    requires_restart: false,
                    group: "Network".into(),
                },
                ConfigFieldDef {
                    key: "api_token".into(),
                    label: "API Token".into(),
                    description: "Secret token".into(),
                    field_type: ConfigFieldType::Secret,
                    default_value: ConfigValue::String("my_secret_token_123".into()),
                    requires_restart: false,
                    group: "Auth".into(),
                },
                ConfigFieldDef {
                    key: "mode".into(),
                    label: "Mode".into(),
                    description: "Running mode".into(),
                    field_type: ConfigFieldType::Enum {
                        options: vec!["fast".into(), "safe".into()],
                    },
                    default_value: ConfigValue::String("safe".into()),
                    requires_restart: true,
                    group: "General".into(),
                },
            ]
        }
    }

    #[tokio::test]
    async fn test_config_store_lifecycle_and_validation() {
        let store = InMemoryConfigStore::new();
        let comp = MockComponent;

        // 1. 注册 Schema
        store
            .register_schema(comp.namespace(), comp.config_schema())
            .await
            .unwrap();

        // 2. 初始读取默认值
        let timeout = store.get("demo", "timeout_secs").await.unwrap();
        assert_eq!(timeout, ConfigValue::Integer(30));

        let mode = store.get("demo", "mode").await.unwrap();
        assert_eq!(mode.as_str().unwrap(), "safe");

        // 3. 测试合法更新
        store
            .set("demo", "timeout_secs", ConfigValue::Integer(45))
            .await
            .unwrap();
        assert_eq!(
            store.get("demo", "timeout_secs").await.unwrap(),
            ConfigValue::Integer(45)
        );

        // 4. 测试边界超限校验 (max is 60)
        let err_too_high = store
            .set("demo", "timeout_secs", ConfigValue::Integer(100))
            .await
            .unwrap_err();
        match err_too_high {
            ConfigError::ValidationError { key, reason } => {
                assert_eq!(key, "timeout_secs");
                assert!(reason.contains("exceeds maximum"));
            }
            _ => panic!("Expected ValidationError"),
        }

        // 5. 测试非法枚举校验
        let err_bad_enum = store
            .set("demo", "mode", ConfigValue::String("ultra_fast".into()))
            .await
            .unwrap_err();
        match err_bad_enum {
            ConfigError::ValidationError { key, reason } => {
                assert_eq!(key, "mode");
                assert!(reason.contains("not a valid option"));
            }
            _ => panic!("Expected ValidationError"),
        }

        // 6. 测试 Reset 重置
        let reset_val = store.reset("demo", "timeout_secs").await.unwrap();
        assert_eq!(reset_val, ConfigValue::Integer(30));
        assert_eq!(
            store.get("demo", "timeout_secs").await.unwrap(),
            ConfigValue::Integer(30)
        );

        // 7. 测试 Secret 导出脱敏
        let masked_all = store.export_all(true).await.unwrap();
        let token_masked = masked_all
            .get("demo")
            .unwrap()
            .get("api_token")
            .unwrap();
        assert_eq!(token_masked, &ConfigValue::String("******".into()));

        let raw_all = store.export_all(false).await.unwrap();
        let token_raw = raw_all
            .get("demo")
            .unwrap()
            .get("api_token")
            .unwrap();
        assert_eq!(
            token_raw,
            &ConfigValue::String("my_secret_token_123".into())
        );
    }
}
