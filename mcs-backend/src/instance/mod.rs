pub mod manager;
pub mod types;

pub use manager::*;
pub use types::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::types::{InstallReceipt, InstallResult, LaunchSpec};
    use std::collections::HashMap;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_instance_manager_lifecycle() {
        let temp_dir = tempdir().unwrap();
        let target_dir = temp_dir.path().join("instances/v_test");
        tokio::fs::create_dir_all(&target_dir).await.unwrap();

        let mgr = ModpackInstanceManager::new();
        assert!(mgr.list_instances().await.is_empty());

        let fake_java = temp_dir.path().join("bin/java");
        tokio::fs::create_dir_all(fake_java.parent().unwrap()).await.unwrap();
        tokio::fs::write(&fake_java, b"mock java").await.unwrap();

        let fake_jar = target_dir.join("server.jar");
        tokio::fs::write(&fake_jar, b"mock server jar").await.unwrap();

        let install_res = InstallResult {
            instance_id: "v_test".into(),
            launch_spec: LaunchSpec {
                working_dir: target_dir.clone(),
                java_path: fake_java.clone(),
                jvm_args: vec!["-Xmx1G".into(), "-jar".into(), "server.jar".into()],
                env: HashMap::new(),
            },
            receipt: InstallReceipt {
                instance_id: "v_test".into(),
                mc_version: "1.20.4".into(),
                loader: None,
                loader_version: None,
                server_jar_path: fake_jar,
                installed_at: "2026-11-04".into(),
            },
            warnings: vec![],
        };

        // 1. 注册实例 (交付给 InstanceManager)
        let meta = mgr
            .register_installed(&install_res, "Vanilla Test Server", target_dir.clone())
            .await
            .unwrap();

        assert_eq!(meta.id, "v_test");
        assert_eq!(meta.state, InstanceState::Stopped);
        assert_eq!(meta.mc_version, "1.20.4");

        // 2. 浏览实例列表
        let list = mgr.list_instances().await;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "v_test");

        // 3. 获取单个实例详情
        let fetched = mgr.get_instance("v_test").await;
        assert!(fetched.is_some());
        assert_eq!(fetched.unwrap().name, "Vanilla Test Server");

        // 4. 验证不存在实例的错误
        let not_found = mgr.start_vanilla("non_existent").await.unwrap_err();
        assert!(matches!(not_found, InstanceError::NotFound(_)));
    }
}
