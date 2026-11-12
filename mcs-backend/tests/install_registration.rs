#![cfg(unix)]
use mcs_backend::{
    application::{AppError, Application, ApplicationConfig, ApplicationStore, ProcessInspector, SqliteStore},
    installer::{
        types::{InstallReceipt, LaunchSpec},
        InstallResult,
    },
    instance::{InstanceState, ModpackOriginInfo},
    modpack::{ModLoaderType, ModpackProvider},
};
use std::{collections::HashMap, fs, os::unix::fs::PermissionsExt, path::Path, sync::Arc};

struct Inspector;
impl ProcessInspector for Inspector {
    fn ensure_stopped(&self, _: &Path) -> Result<(), AppError> {
        Ok(())
    }
    fn identity(&self, _: u32) -> Option<String> {
        None
    }
}

#[tokio::test]
async fn installer_handoff_is_durable_exact_stopped_and_unique() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let config = ApplicationConfig {
        database_path: root.join("state/db.sqlite"),
        instances_root: root.join("instances"),
        java_roots: vec![root.join("java")],
    };
    fs::create_dir_all(&config.java_roots[0]).unwrap();
    let java = config.java_roots[0].join("java");
    fs::write(&java, "#!/bin/sh\nfor arg in \"$@\"; do if [ \"$arg\" = -version ]; then echo 'openjdk version \"17.0.12\"' >&2; exit 0; fi; done\necho launched > unexpected-launch\nexit 9\n").unwrap();
    fs::set_permissions(&java, fs::Permissions::from_mode(0o755)).unwrap();
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let app =
        Application::initialize_with_inspector(config.clone(), store.clone(), Arc::new(Inspector))
            .await
            .unwrap();
    assert_eq!(app.config().database_path, config.database_path);
    let a = app.suggest_instance_id("An Editable Name!").await.unwrap();
    let b = app.suggest_instance_id("An Editable Name!").await.unwrap();
    assert_ne!(a, b);
    assert!(a.starts_with("an-editable-name-"));
    assert!(app.suggest_instance_id(" ").await.is_err());
    let mut saved = Vec::new();
    for (n, provider) in [ModpackProvider::Local, ModpackProvider::Modrinth]
        .into_iter()
        .enumerate()
    {
        let id = format!("installed-{n}");
        let dir = config.instances_root.join(&id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("server.jar"), "fixture").unwrap();
        let result = InstallResult {
            instance_id: id.clone(),
            launch_spec: LaunchSpec {
                working_dir: dir.clone(),
                java_path: java.clone(),
                jvm_args: vec![
                    "-Xms768M".into(),
                    "-Xmx3G".into(),
                    "-Dpack=true".into(),
                    "-jar".into(),
                    "server.jar".into(),
                    "nogui".into(),
                    "--port".into(),
                    "25570".into(),
                ],
                env: HashMap::from([("PACK".into(), "preserved".into())]),
            },
            receipt: InstallReceipt {
                instance_id: id.clone(),
                mc_version: "1.20.1".into(),
                loader: Some(ModLoaderType::Forge),
                loader_version: Some("47.3.0".into()),
                server_jar_path: dir.join("server.jar"),
                installed_at: "2026-01-01T00:00:00Z".into(),
                modpack_origin: Some(ModpackOriginInfo {
                    provider,
                    project_id: "project".into(),
                    project_name: "A Pack".into(),
                    project_slug: Some("a-pack".into()),
                    version_id: "version-123".into(),
                    version_name: "Pack v2".into(),
                    icon_url: Some("https://example.test/icon".into()),
                    summary: Some("summary".into()),
                    website_url: None,
                    file_hashes: HashMap::from([("sha512".into(), "abc".into())]),
                    disabled: false,
                }),
            },
            warnings: vec![],
        };
        let mut invalid = result.clone();
        invalid.launch_spec.jvm_args = vec!["-jar".into(), "../escape.jar".into()];
        assert!(matches!(
            app.register_install_result("invalid artifact".into(), invalid)
                .await,
            Err(AppError::Invalid(_))
        ));
        let mut invalid = result.clone();
        invalid.instance_id = "../invalid".into();
        invalid.receipt.instance_id = invalid.instance_id.clone();
        assert!(matches!(
            app.register_install_result("invalid ID".into(), invalid)
                .await,
            Err(AppError::Invalid(_))
        ));
        let (first, second) = tokio::join!(
            app.register_install_result("Pack name".into(), result.clone()),
            app.register_install_result("Pack name".into(), result.clone()),
        );
        assert_eq!(usize::from(first.is_ok()) + usize::from(second.is_ok()), 1);
        let instance = match (first, second) {
            (Ok(instance), Err(AppError::Conflict(_)))
            | (Err(AppError::Conflict(_)), Ok(instance)) => instance,
            other => panic!("unexpected concurrent registration outcome: {other:?}"),
        };
        assert_eq!(instance.metadata.launch_spec, result.launch_spec);
        assert_eq!(store.get_instance(&id).await.unwrap().metadata.modpack_info, result.receipt.modpack_origin, "retain legacy source privately for local caching");
        let mut displayed_origin = result.receipt.modpack_origin.clone();
        displayed_origin.as_mut().unwrap().icon_url = Some(mcs_backend::instance::pack_icon::route(&id));
        assert_eq!(instance.metadata.modpack_info, displayed_origin);
        assert_eq!(instance.metadata.mc_version, "1.20.1");
        assert_eq!(instance.metadata.loader, Some(ModLoaderType::Forge));
        assert_eq!(instance.metadata.state, InstanceState::Stopped);
        assert_eq!(instance.metadata.pid, None);
        let opts = instance.metadata.jvm_options.as_ref().unwrap();
        assert_eq!(opts.xms, "768M");
        assert_eq!(opts.xmx, "3G");
        assert_eq!(opts.custom_flags, ["-Dpack=true"]);
        assert!(matches!(
            app.register_install_result("duplicate".into(), result.clone())
                .await,
            Err(AppError::Conflict(_))
        ));
        let mut overlapping = result;
        overlapping.instance_id = format!("other-{n}");
        overlapping.receipt.instance_id = overlapping.instance_id.clone();
        assert!(matches!(
            app.register_install_result("overlap".into(), overlapping)
                .await,
            Err(AppError::Conflict(_))
        ));
        assert!(!dir.join("unexpected-launch").exists());
        assert!(app.runs(&id).await.unwrap().is_empty());
        saved.push(instance);
    }
    app.shutdown().await.unwrap();
    drop(app);
    drop(store);
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let app = Application::initialize_with_inspector(config, store, Arc::new(Inspector))
        .await
        .unwrap();
    for expected in saved {
        assert_eq!(app.get(&expected.metadata.id).await.unwrap(), expected);
        assert!(!expected
            .metadata
            .instance_dir
            .join("unexpected-launch")
            .exists());
    }
}
