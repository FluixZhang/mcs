pub mod downloader;
pub mod manager;
pub mod probe;
pub mod rule_engine;
pub mod store;
pub mod traits;
pub mod types;

pub use downloader::*;
pub use manager::*;
pub use probe::*;
pub use rule_engine::*;
pub use store::*;
pub use traits::*;
pub use types::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modpack::ModLoaderType;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tempfile::tempdir;
    use tokio::sync::mpsc;

    #[test]
    fn test_rule_engine_versions() {
        let engine = DefaultJvmRuleEngine::new();

        // 1. 旧版 1.12.2 Forge: 强要求 Java 8, max=8
        let req_1_12_forge = engine
            .resolve_requirement("1.12.2", Some(ModLoaderType::Forge))
            .expect("resolve 1.12.2 forge");
        assert_eq!(req_1_12_forge.recommended_major, 8);
        assert_eq!(req_1_12_forge.min_major, 8);
        assert_eq!(req_1_12_forge.max_major, Some(8));
        assert!(!req_1_12_forge.allow_higher_compatible);

        // 2. 1.16.5 原版: 推荐 8, max=11
        let req_1_16 = engine
            .resolve_requirement("1.16.5", None)
            .expect("resolve 1.16.5");
        assert_eq!(req_1_16.recommended_major, 8);
        assert_eq!(req_1_16.max_major, Some(11));

        // 3. 1.17: 引入 Java 16
        let req_1_17 = engine
            .resolve_requirement("1.17.1", None)
            .expect("resolve 1.17.1");
        assert_eq!(req_1_17.recommended_major, 16);
        assert!(req_1_17.allow_higher_compatible);

        // 4. 1.20.1 & 1.20.4: Java 17
        let req_1_20_1 = engine
            .resolve_requirement("1.20.1", Some(ModLoaderType::NeoForge))
            .expect("resolve 1.20.1");
        assert_eq!(req_1_20_1.recommended_major, 17);
        assert!(req_1_20_1.allow_higher_compatible);

        let req_1_20_4 = engine
            .resolve_requirement("1.20.4", Some(ModLoaderType::NeoForge))
            .expect("resolve 1.20.4");
        assert_eq!(req_1_20_4.recommended_major, 17);

        // 5. 1.20.5 & 1.21.1: 强制 Java 21+
        let req_1_20_5 = engine
            .resolve_requirement("1.20.5", None)
            .expect("resolve 1.20.5");
        assert_eq!(req_1_20_5.recommended_major, 21);

        let req_1_21 = engine
            .resolve_requirement("1.21.1", Some(ModLoaderType::NeoForge))
            .expect("resolve 1.21.1");
        assert_eq!(req_1_21.recommended_major, 21);

        for version in ["26.1", "26.1.1", "26.1.2"] {
            let req = engine.resolve_requirement(version, Some(ModLoaderType::NeoForge)).unwrap();
            assert_eq!((req.min_major, req.recommended_major), (25, 25));
        }
    }

    #[test]
    fn test_probe_version_parsing() {
        let fake_path = PathBuf::from("/usr/lib/jvm/fake/bin/java");

        // 1. Temurin 21 测试
        let temurin_output = r#"
openjdk version "21.0.3" 2024-04-16 LTS
OpenJDK Runtime Environment Temurin-21.0.3+9 (build 21.0.3+9-LTS)
OpenJDK 64-Bit Server VM Temurin-21.0.3+9 (build 21.0.3+9-LTS, mixed mode, sharing)
"#;
        let jvm_21 = parse_version_output(temurin_output, &fake_path).expect("parse temurin 21");
        assert_eq!(jvm_21.major_version, 21);
        assert_eq!(jvm_21.full_version, "21.0.3");
        assert_eq!(jvm_21.vendor, JvmVendor::EclipseAdoptium);
        assert_eq!(jvm_21.architecture, "x86_64");

        // 2. Ubuntu OpenJDK 17 测试
        let openjdk_17_output = r#"
openjdk version "17.0.10" 2024-01-16
OpenJDK Runtime Environment (build 17.0.10+7-Ubuntu-1ubuntu224.04)
OpenJDK 64-Bit Server VM (build 17.0.10+7-Ubuntu-1ubuntu224.04, mixed mode, sharing)
"#;
        let jvm_17 = parse_version_output(openjdk_17_output, &fake_path).expect("parse openjdk 17");
        assert_eq!(jvm_17.major_version, 17);
        assert_eq!(jvm_17.vendor, JvmVendor::OpenJdk);

        // 3. Oracle Java 8 测试
        let oracle_8_output = r#"
java version "1.8.0_391"
Java(TM) SE Runtime Environment (build 1.8.0_391-b13)
Java HotSpot(TM) 64-Bit Server VM (build 25.391-b13, mixed mode)
"#;
        let jvm_8 = parse_version_output(oracle_8_output, &fake_path).expect("parse oracle 8");
        assert_eq!(jvm_8.major_version, 8);
        assert_eq!(jvm_8.full_version, "1.8.0_391");
        assert_eq!(jvm_8.vendor, JvmVendor::Oracle);

        // 4. GraalVM 21 测试
        let graalvm_output = r#"
java version "21.0.2" 2024-01-16
Java(TM) SE Runtime Environment Oracle GraalVM 21.0.2+13.1 (build 21.0.2+13-jvmci-23.1-b30)
Java HotSpot(TM) 64-Bit Server VM Oracle GraalVM 21.0.2+13.1 (build 21.0.2+13-jvmci-23.1-b30, mixed mode, sharing)
"#;
        let jvm_graal = parse_version_output(graalvm_output, &fake_path).expect("parse graalvm");
        assert_eq!(jvm_graal.major_version, 21);
        assert_eq!(jvm_graal.vendor, JvmVendor::GraalVm);
    }

    #[tokio::test]
    async fn test_in_memory_jvm_store() {
        let store = InMemoryJvmStore::new();
        assert!(store.list_all().await.unwrap().is_empty());

        let fake_jvm = JvmRuntime {
            id: "system:java-17".into(),
            display_name: "Java 17".into(),
            source: JvmSource::System,
            java_path: PathBuf::from("/bin/java"),
            home_path: PathBuf::from("/"),
            major_version: 17,
            full_version: "17.0.1".into(),
            vendor: JvmVendor::OpenJdk,
            architecture: "x86_64".into(),
            is_jdk: true,
            detected_at: "2026-11-04".into(),
        };

        store.save(&fake_jvm).await.unwrap();
        assert_eq!(store.list_all().await.unwrap().len(), 1);

        let retrieved = store.get_by_id("system:java-17").await.unwrap();
        assert!(retrieved.is_some());
        assert_eq!(retrieved.unwrap().major_version, 17);

        assert!(store.remove("system:java-17").await.unwrap());
        assert!(store.list_all().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_jvm_manager_resolution_and_fallback() {
        let store = Arc::new(InMemoryJvmStore::new());
        let probe = Arc::new(MockProbe::new());
        let rule_engine = Arc::new(DefaultJvmRuleEngine::new());
        let release_provider = Arc::new(MockReleaseProvider::new());
        let downloader = Arc::new(MockJvmDownloader::new());
        let temp_dir = tempdir().unwrap();

        let manager = JvmManager::new(
            store.clone(),
            probe.clone(),
            rule_engine.clone(),
            release_provider.clone(),
            downloader.clone(),
            temp_dir.path().to_path_buf(),
        );

        // 注入 Java 8 与 Java 21
        let jvm_8 = JvmRuntime {
            id: "system:java-8".into(),
            display_name: "Java 8".into(),
            source: JvmSource::System,
            java_path: PathBuf::from("/opt/java8/bin/java"),
            home_path: PathBuf::from("/opt/java8"),
            major_version: 8,
            full_version: "1.8.0_391".into(),
            vendor: JvmVendor::Oracle,
            architecture: "x86_64".into(),
            is_jdk: true,
            detected_at: "now".into(),
        };
        let jvm_21 = JvmRuntime {
            id: "system:java-21".into(),
            display_name: "Java 21".into(),
            source: JvmSource::System,
            java_path: PathBuf::from("/opt/java21/bin/java"),
            home_path: PathBuf::from("/opt/java21"),
            major_version: 21,
            full_version: "21.0.3".into(),
            vendor: JvmVendor::EclipseAdoptium,
            architecture: "x86_64".into(),
            is_jdk: true,
            detected_at: "now".into(),
        };

        store.save(&jvm_8).await.unwrap();
        store.save(&jvm_21).await.unwrap();

        // 场景 A: 针对 1.12.2 Forge，严格匹配 Java 8
        let res_1_12 = manager
            .resolve_for_mc("1.12.2", Some(ModLoaderType::Forge))
            .await
            .expect("resolve 1.12.2");
        assert_eq!(res_1_12.matched_jvm.major_version, 8);

        // 场景 B: 针对 1.20.4，推荐 17，但本地只有 8 和 21 -> 自动回退到更高兼容的 21！
        let res_1_20_4 = manager
            .resolve_for_mc("1.20.4", Some(ModLoaderType::NeoForge))
            .await
            .expect("resolve 1.20.4 fallback");
        assert_eq!(res_1_20_4.recommended_major, 17);
        assert_eq!(res_1_20_4.matched_jvm.major_version, 21);
    }

    #[tokio::test]
    async fn test_jvm_manager_auto_download_flow() {
        let store = Arc::new(InMemoryJvmStore::new());
        let probe = Arc::new(MockProbe::new());
        let rule_engine = Arc::new(DefaultJvmRuleEngine::new());
        let release_provider = Arc::new(MockReleaseProvider::new());
        let downloader = Arc::new(MockJvmDownloader::new());
        let temp_dir = tempdir().unwrap();

        let arch = std::env::consts::ARCH;

        // 注册预设远程发布
        release_provider
            .register_asset(JvmRemoteAsset {
                vendor: JvmVendor::EclipseAdoptium,
                major_version: 17,
                full_version: "17.0.10+7".into(),
                os: "linux".into(),
                architecture: arch.to_string(),
                download_url: "https://mock.adoptium/17.tar.gz".into(),
                checksum_sha256: "mock_sha256".into(),
                file_size: 1024 * 1024 * 180,
            })
            .await;

        // 模拟解压后的 java 能够被 probe 探测为 17
        let expected_bin = temp_dir
            .path()
            .join(format!("temurin-17-{}", arch))
            .join("bin")
            .join(if cfg!(windows) { "java.bat" } else { "java" });

        probe
            .register_mock_output(
                expected_bin,
                r#"
openjdk version "17.0.10" 2024-01-16
OpenJDK Runtime Environment Temurin-17.0.10+7 (build 17.0.10+7)
OpenJDK 64-Bit Server VM Temurin-17.0.10+7 (build 17.0.10+7, mixed mode)
"#
                .to_string(),
            )
            .await;

        let manager = JvmManager::new(
            store.clone(),
            probe.clone(),
            rule_engine.clone(),
            release_provider.clone(),
            downloader.clone(),
            temp_dir.path().to_path_buf(),
        );

        let (tx, mut rx) = mpsc::channel(10);

        // 本地为空，请求 1.20.4 -> 自动触发下载 Java 17
        let result = manager
            .resolve_or_ensure("1.20.4", Some(ModLoaderType::NeoForge), Some(tx))
            .await
            .expect("resolve_or_ensure");

        assert_eq!(result.matched_jvm.major_version, 17);
        assert_eq!(result.matched_jvm.source, JvmSource::Managed);

        // 验证进度流
        let mut progresses = Vec::new();
        while let Ok(p) = rx.try_recv() {
            progresses.push(p.percent);
        }
        assert!(progresses.contains(&100.0));

        // 验证已经保存到 store
        let all = store.list_all().await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].major_version, 17);
    }

    #[tokio::test]
    async fn atm10_auto_resolution_never_substitutes_java25_for_java21() {
        for outcome in ["correct", "wrong_major", "missing_release"] {
            let store = Arc::new(InMemoryJvmStore::new());
            let existing = parse_version_output("openjdk version \"25.0.1\"\nOpenJDK 64-Bit Server VM", &PathBuf::from("/opt/java25/bin/java")).unwrap();
            store.save(&existing).await.unwrap();
            let probe = Arc::new(MockProbe::new());
            let release = Arc::new(MockReleaseProvider::new());
            let downloader = Arc::new(MockJvmDownloader::new());
            let temp = tempdir().unwrap();
            let arch = std::env::consts::ARCH;
            if outcome != "missing_release" {
                release.register_asset(JvmRemoteAsset { vendor: JvmVendor::EclipseAdoptium, major_version: 21, full_version: "21.0.5".into(), os: "linux".into(), architecture: arch.into(), download_url: "https://mock.adoptium/21.tar.gz".into(), checksum_sha256: "mock_sha256".into(), file_size: 1024 }).await;
            }
            let expected_bin = temp.path().join(format!("temurin-21-{arch}")).join("bin").join(if cfg!(windows) { "java.bat" } else { "java" });
            let version = if outcome == "wrong_major" { "25.0.1" } else { "21.0.5" };
            probe.register_mock_output(expected_bin, format!("openjdk version \"{version}\"\nOpenJDK 64-Bit Server VM")).await;
            let manager = JvmManager::new(store.clone(), probe, Arc::new(DefaultJvmRuleEngine::new()), release, downloader, temp.path().to_path_buf());
            let result = manager.resolve_or_ensure("1.21.1", Some(ModLoaderType::NeoForge), None).await;
            if outcome == "correct" {
                assert_eq!(result.unwrap().matched_jvm.major_version, 21);
                assert_eq!(manager.resolve_or_ensure("1.21.1", Some(ModLoaderType::NeoForge), None).await.unwrap().matched_jvm.major_version, 21);
            } else {
                assert!(result.is_err(), "{outcome} must fail rather than reuse Java 25");
                assert_eq!(store.list_all().await.unwrap().len(), 1, "invalid download must not be registered");
            }
        }
    }

    #[tokio::test]
    async fn test_jvm_manager_checksum_mismatch() {
        let store = Arc::new(InMemoryJvmStore::new());
        let probe = Arc::new(MockProbe::new());
        let rule_engine = Arc::new(DefaultJvmRuleEngine::new());
        let release_provider = Arc::new(MockReleaseProvider::new());
        let downloader = Arc::new(MockJvmDownloader::new());
        let temp_dir = tempdir().unwrap();

        downloader.set_simulate_checksum_mismatch(true).await;

        let arch = std::env::consts::ARCH;
        release_provider
            .register_asset(JvmRemoteAsset {
                vendor: JvmVendor::EclipseAdoptium,
                major_version: 17,
                full_version: "17.0.10+7".into(),
                os: "linux".into(),
                architecture: arch.to_string(),
                download_url: "https://mock.adoptium/17.tar.gz".into(),
                checksum_sha256: "good_checksum".into(),
                file_size: 100,
            })
            .await;

        let manager = JvmManager::new(
            store.clone(),
            probe.clone(),
            rule_engine.clone(),
            release_provider.clone(),
            downloader.clone(),
            temp_dir.path().to_path_buf(),
        );

        let err = manager.ensure_version(17, None).await.unwrap_err();
        match err {
            JvmError::ChecksumMismatch { .. } => { /* 预期结果 */ }
            other => panic!("Expected ChecksumMismatch, got {:?}", other),
        }

        // 确保没有注册入库
        assert!(store.list_all().await.unwrap().is_empty());
    }
}

/// Enumerate managed JVMs only; never probe a system Java or a symlink escape.
pub fn managed_java_candidates(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    if root.canonicalize().ok().as_deref() != Some(root) { return Vec::new(); }
    let binary = if cfg!(windows) { "bin/java.exe" } else { "bin/java" };
    let mut paths = vec![root.join(binary)];
    // Archives may retain their top-level JDK directory (vendor/jdk/bin/java).
    let mut directories = vec![root.to_owned()];
    for _ in 0..2 {
        let mut next = Vec::new();
        for directory in directories {
            if let Ok(entries) = std::fs::read_dir(directory) {
                for entry in entries.flatten().filter(|e| e.file_type().is_ok_and(|ty| ty.is_dir())) {
                    paths.push(entry.path().join(binary));
                    next.push(entry.path());
                }
            }
        }
        directories = next;
    }
    let mut paths: Vec<_> = paths.into_iter().filter_map(|p| p.canonicalize().ok())
        .filter(|p| p.starts_with(root) && p.is_file() && p.ends_with(binary))
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

#[cfg(all(test, unix))]
#[test]
fn managed_java_candidates_exclude_escaped_executables() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("runtimes/java");
    let bin = root.join("vendor/jdk/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("java"), "local").unwrap();
    let external = temp.path().join("external");
    std::fs::create_dir_all(external.join("bin")).unwrap();
    std::fs::write(external.join("bin/java"), "external").unwrap();
    std::fs::create_dir_all(root.join("other/bin")).unwrap();
    std::os::unix::fs::symlink(external.join("bin/java"), root.join("other/bin/java")).unwrap();
    std::os::unix::fs::symlink(external, root.join("linked")).unwrap();
    assert_eq!(managed_java_candidates(&root), vec![bin.join("java")]);
}
