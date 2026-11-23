pub(crate) mod paths;
pub mod manager;
pub mod types;
pub mod vfs;
pub mod launch_args;
pub mod jvm_parameters;
pub mod pack_icon;
pub mod preflight;
pub mod mod_manager;
pub mod world_manager;

pub use world_manager::*;

pub use mod_manager::*;

pub use preflight::*;

pub use launch_args::*;

pub use vfs::*;

pub use manager::*;
pub use types::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::types::{InstallReceipt, InstallResult, LaunchSpec};
    use crate::modpack::ModLoaderType;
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
                modpack_origin: None,
            },
            warnings: vec![],
        };

        // 1. 注册实例 (交付给 InstanceManager)
        let meta = mgr
            .register_installed(&install_res, Some("Vanilla Test Server"), target_dir.clone())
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

    #[tokio::test]
    async fn test_modpack_origin_info_and_update_check() {
        let temp = tempfile::tempdir().unwrap();
        let mgr = ModpackInstanceManager::new();

        let origin = ModpackOriginInfo {
            provider: crate::modpack::ModpackProvider::CurseForge,
            project_id: "715572".into(),
            project_name: "All the Mods 9".into(),
            project_slug: Some("all-the-mods-9".into()),
            version_id: "6038943".into(),
            version_name: "1.0.2".into(),
            icon_url: Some("https://example.com/logo.png".into()),
            summary: Some("Big modpack".into()),
            website_url: Some("https://curseforge.com/atm9".into()),
            file_hashes: HashMap::new(),
            disabled: false,
        };

        let install_res = InstallResult {
            instance_id: "atm9_inst".into(),
            launch_spec: LaunchSpec {
                working_dir: temp.path().to_path_buf(),
                java_path: temp.path().join("bin/java"),
                jvm_args: vec![],
                env: HashMap::new(),
            },
            receipt: InstallReceipt {
                instance_id: "atm9_inst".into(),
                mc_version: "1.20.1".into(),
                loader: Some(ModLoaderType::NeoForge),
                loader_version: Some("neoforge-20.4.80".into()),
                server_jar_path: temp.path().join("server.jar"),
                installed_at: "2026-11-04".into(),
                modpack_origin: Some(origin),
            },
            warnings: vec![],
        };

        // 注册时传入 None，验证自动遵守平台信息 (平台名称 + 版本)
        let meta = mgr
            .register_installed(&install_res, None, temp.path().to_path_buf())
            .await
            .unwrap();

        assert_eq!(meta.name, "All the Mods 9 1.0.2");
        assert_eq!(meta.modpack_info.as_ref().unwrap().icon_url.as_deref(), Some("https://example.com/logo.png"));
        assert_eq!(meta.modpack_info.as_ref().unwrap().version_id, "6038943");

        // 模拟远程平台有最新版本 1.1.1 (version_id: 7097953)
        let fetcher = crate::fetcher::mock::MockModpackFetcher::new();
        let detail = crate::modpack::ModpackDetail {
            summary: crate::modpack::ModpackSummary {
                id: "curseforge:715572".into(),
                provider: crate::modpack::ModpackProvider::CurseForge,
                raw_id: "715572".into(),
                slug: "all-the-mods-9".into(),
                name: "All the Mods 9".into(),
                summary: "".into(),
                icon_url: None,
                banner_url: None,
                authors: vec![],
                download_count: 0,
                follows_count: None,
                categories: vec![],
                game_versions: vec![],
                loaders: vec![],
                updated_at: "".into(),
            },
            description_markdown: "".into(),
            website_url: None,
            wiki_url: None,
            issues_url: None,
            source_url: None,
            client_side: "optional".into(),
            server_side: "required".into(),
            versions: vec![
                crate::modpack::ModpackVersionSummary {
                    version_id: "7097953".into(),
                    version_name: "1.1.1".into(),
                    version_number: "1.1.1".into(),
                    channel: crate::modpack::ReleaseChannel::Release,
                    game_versions: vec!["1.20.1".into()],
                    loaders: vec![],
                    published_at: "".into(),
                    download_count: 0,
                    primary_file: crate::modpack::ModpackFile {
                        file_id: "7097953".into(),
                        filename: "All the Mods 9-1.1.1.zip".into(),
                        size_bytes: 50000000,
                        download_url: None,
                        is_download_restricted: false,
                        hashes: HashMap::new(),
                        server_pack_kind: crate::modpack::ServerPackKind::ClientManifestOnly {
                            mod_count: 0,
                            has_loader_installer: false,
                        },
                    },
                    resources: Vec::new(),
                }
            ],
        };
        fetcher.register_detail("715572", detail).await;

        // 执行更新检查
        let update_notice = mgr
            .check_for_updates("atm9_inst", &fetcher)
            .await
            .unwrap()
            .expect("Must find update notice");

        assert!(update_notice.has_update, "Must detect newer version on platform");
        assert_eq!(update_notice.current_version_name, "1.0.2");
        assert_eq!(update_notice.latest_version_name, "1.1.1");
    }

    #[tokio::test]
    async fn test_instance_jvm_options_update_and_state_guard() {
        let temp = tempfile::tempdir().unwrap();
        let target_dir = temp.path().join("guard_test");
        tokio::fs::create_dir_all(&target_dir).await.unwrap();

        let fake_java = temp.path().join("bin/java");
        tokio::fs::create_dir_all(fake_java.parent().unwrap()).await.unwrap();
        tokio::fs::write(&fake_java, b"mock java").await.unwrap();

        let fake_jar = target_dir.join("server.jar");
        tokio::fs::write(&fake_jar, b"mock jar").await.unwrap();

        let mgr = ModpackInstanceManager::new();
        let install_res = InstallResult {
            instance_id: "guard_inst".into(),
            launch_spec: LaunchSpec {
                working_dir: target_dir.clone(),
                java_path: fake_java.clone(),
                jvm_args: vec!["-Xmx1G".into(), "-jar".into(), "server.jar".into()],
                env: HashMap::new(),
            },
            receipt: InstallReceipt {
                instance_id: "guard_inst".into(),
                mc_version: "1.20.4".into(),
                loader: None,
                loader_version: None,
                server_jar_path: fake_jar,
                installed_at: "2026-11-04".into(),
                modpack_origin: None,
            },
            warnings: vec![],
        };

        mgr.register_installed(&install_res, Some("Guard Test Server"), target_dir.clone())
            .await
            .unwrap();

        // 1. Stopped 状态下允许更新 JVM 参数
        let new_opts = InstanceJvmOptions {
            java_path: fake_java.clone(),
            xms: "2048M".to_string(),
            xmx: "4096M".to_string(),
            custom_flags: vec!["-XX:+UseZGC".to_string(), "-Dfile.encoding=UTF-8".to_string()],
            game_args: vec!["nogui".to_string()],
            env: HashMap::new(),
        };

        let updated = mgr.update_jvm_options("guard_inst", new_opts.clone(), false).await.unwrap();
        assert_eq!(updated.jvm_options.unwrap().xmx, "4096M");

        // 验证合成后的命令行预览
        let preview = mgr.get_command_preview("guard_inst").await.unwrap();
        assert!(preview.contains("-Xms2048M -Xmx4096M -XX:+UseZGC -Dfile.encoding=UTF-8 -jar server.jar nogui"));

        // 2. 模拟运行中状态 (Running)
        mgr.set_instance_state_for_test("guard_inst", InstanceState::Running, Some(9999)).await;

        // 3. State Guard 必须拦截运行状态下的修改请求
        let guard_err = mgr.update_jvm_options("guard_inst", new_opts, false).await.unwrap_err();
        assert!(matches!(guard_err, InstanceError::NotStopped(_, InstanceState::Running)));

        // 4. 模拟非法参数 (如 xms > xmx) 拦截
        mgr.set_instance_state_for_test("guard_inst", InstanceState::Stopped, None).await;

        let bad_opts = InstanceJvmOptions {
            java_path: fake_java.clone(),
            xms: "8192M".to_string(),
            xmx: "2048M".to_string(),
            custom_flags: vec![],
            game_args: vec!["nogui".to_string()],
            env: HashMap::new(),
        };
        let bad_res = mgr.update_jvm_options("guard_inst", bad_opts, false).await.unwrap_err();
        assert!(matches!(bad_res, InstanceError::JvmOptions(_)));
    }
}
