//! Only exact, canonical provider releases can supply an upgrade. Download and
//! inspect in a fresh private directory: neither CDN filenames nor the fetcher's
//! resumable partial files ever share a namespace with retained candidates.
use super::{Application, ModMetadata, StoredInstance, Target};
use crate::{
    api_mods::additions::{
        community, resolver,
        staging::QuotaReservation,
        types::{InternalArtifact, MAX_SINGLE_FILE_BYTES},
        validation::ArtifactValidation,
    },
    catalog::{Catalog, Provider},
    fetcher::{
        client::UnifiedArtifactFetcher,
        traits::ArtifactFetcher,
        types::{ArtifactDownloadOptions, OfficialArtifactOrigin},
    },
    instance::manager::open_directory_nofollow,
};
use serde_json::Value;
use std::{fs::File, os::unix::fs::PermissionsExt, path::Path, time::Duration};

const LEAF: &str = "payload.jar";

fn hash(value: Option<&Value>, len: usize) -> Result<Option<String>, String> {
    value
        .map(|v| {
            v.as_str()
                .filter(|s| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(str::to_ascii_lowercase)
                .ok_or_else(|| "平台哈希格式无效".to_owned())
        })
        .transpose()
}

fn exact_file(
    provider: Provider,
    project: &Value,
    version: &Value,
) -> Result<InternalArtifact, String> {
    let (file, url, size, name, sha1, sha512) = match provider {
        Provider::Mr => {
            if [
                project["server_side"].as_str(),
                version["environment"].as_str(),
            ]
            .iter()
            .any(|s| matches!(s, Some("unsupported" | "client_only")))
            {
                return Err("平台声明此候选不支持服务端".into());
            }
            let files = version["files"].as_array().ok_or("平台没有文件列表")?;
            let mut primaries = files.iter().filter(|v| v["primary"] == true);
            let file = match (primaries.next(), primaries.next(), files.as_slice()) {
                (Some(primary), None, _) => primary,
                (None, None, [only]) => only,
                _ => return Err("无法唯一确定 Modrinth 主文件".into()),
            };
            (
                file,
                "url",
                "size",
                "filename",
                hash(file.pointer("/hashes/sha1"), 40)?,
                hash(file.pointer("/hashes/sha512"), 128)?,
            )
        }
        Provider::Cf => {
            if project["allowModDistribution"] == false {
                return Err("CurseForge 限制自动分发".into());
            }
            let mut hashes = version["hashes"]
                .as_array()
                .ok_or("缺少平台哈希")?
                .iter()
                .filter(|h| h["algo"] == 1);
            let sha1 = hash(hashes.next().and_then(|h| h.get("value")), 40)?;
            if hashes.next().is_some() {
                return Err("平台提供了多个 SHA-1".into());
            }
            (version, "downloadUrl", "fileLength", "fileName", sha1, None)
        }
    };
    if sha1.is_none() && sha512.is_none() {
        return Err("平台缺少可信文件哈希".into());
    }
    let filename = file[name].as_str().ok_or("缺少平台文件名")?;
    resolver::validate_safe_mod_filename(filename).map_err(|_| "平台文件名不安全")?;
    let download_url = file[url]
        .as_str()
        .filter(|s| s.len() <= 4096 && resolver::is_trusted_cdn_url(provider, s))
        .ok_or("缺少可信官方 CDN 下载地址")?;
    let size_bytes = file[size]
        .as_u64()
        .filter(|size| (1..=MAX_SINGLE_FILE_BYTES).contains(size))
        .ok_or("平台文件大小无效")?;
    Ok(InternalArtifact {
        file_name: filename.into(),
        download_url: Some(download_url.into()),
        size_bytes,
        sha1,
        sha512,
        is_dependency: false,
        relation: None,
        staged_path: None,
    })
}

fn verified_metadata(
    pin: &InternalArtifact,
    result: ArtifactValidation,
) -> Result<ModMetadata, String> {
    if result.size_bytes != pin.size_bytes
        || pin
            .sha1
            .as_ref()
            .is_some_and(|h| !h.eq_ignore_ascii_case(&result.sha1))
        || pin
            .sha512
            .as_ref()
            .is_some_and(|h| !h.eq_ignore_ascii_case(&result.sha512))
    {
        return Err("文件内容与平台记录不符".into());
    }
    if !result.blockers.is_empty() {
        return Err(result.blockers.join("；"));
    }
    // The upgrade graph resolves ordinary mod dependencies against the entire
    // replacement set. Don't convert a single-file preview's missing providers
    // into failures, but don't silently accept other runtime/inspection risks.
    if let Some(risk) = result
        .risks
        .iter()
        .find(|r| !r.code.starts_with("missing_dependency_"))
    {
        return Err(risk.message.clone());
    }
    let mut meta = result.metadata;
    // Inspection also walks nested descriptors; preserve effective server-side
    // declarations (including loader aliases) for subsequent graph analysis.
    let deps = meta
        .server_dependencies
        .as_mut()
        .ok_or("缺少服务端依赖声明")?;
    for dep in result.declared_dependencies {
        if !deps.contains(&dep) {
            deps.push(dep);
        }
    }
    for item in result.breaks {
        if !meta.breaks.contains(&item) {
            meta.breaks.push(item);
        }
    }
    Ok(meta)
}

fn retain(download: &Path, destination: &Path) -> Result<(), String> {
    File::open(download)
        .and_then(|f| f.sync_all())
        .map_err(|_| "无法同步候选文件")?;
    // Same-filesystem atomic no-clobber. Private temporary directory cleanup
    // drops the source link; even a pre-existing dangling symlink is not followed.
    std::fs::hard_link(download, destination).map_err(|_| "无法独占保存候选文件".into())
}

pub(super) async fn acquire(
    app: &Application,
    instance: &StoredInstance,
    target: &Target,
    artifact: &Path,
) -> Result<
    (
        String,
        ModMetadata,
        Option<Vec<crate::mod_platform::PlatformDependency>>,
    ),
    String,
> {
    #[cfg(test)]
    if let Some(answer) = super::workflow_tests::fixture_acquire(target, artifact) {
        return answer;
    }
    let (provider, origin) = match target.provider.as_str() {
        "mr" => (Provider::Mr, OfficialArtifactOrigin::Modrinth),
        "cf" => (Provider::Cf, OfficialArtifactOrigin::CurseForge),
        _ => return Err("未知模组平台".into()),
    };
    let catalog = Catalog::new(app.config_store());
    let (pin, dependencies) = tokio::time::timeout(Duration::from_secs(30), async {
        let project = catalog
            .raw_project(provider, &target.project_id)
            .await
            .map_err(|_| "无法验证规范平台项目")?;
        let version = catalog
            .raw_install_version(provider, &target.project_id, &target.version_id)
            .await
            .map_err(|_| "无法验证所选平台版本及项目归属")?;
        if !Catalog::install_version_compatible(
            provider,
            &version,
            &instance.metadata.mc_version,
            instance.metadata.loader,
        ) {
            return Err("平台版本未声明兼容当前 Minecraft 和加载器".into());
        }
        let pin = exact_file(provider, &project, &version)?;
        let dependencies = crate::mod_platform::dependency_rows(
            version.get("dependencies"),
            matches!(provider, Provider::Cf),
        );
        Ok::<_, String>((pin, dependencies))
    })
    .await
    .map_err(|_| "平台解析超时")??;
    let _quota = QuotaReservation::try_reserve(pin.size_bytes)?;
    let directory = tempfile::Builder::new()
        .prefix("download-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(artifact.parent().ok_or("缺少候选目录")?)
        .map_err(|_| "无法创建隔离下载目录")?;
    let downloaded = directory.path().join(LEAF);
    let fetcher = UnifiedArtifactFetcher::new(app.config_store(), None);
    let deadline = std::time::Instant::now() + Duration::from_secs(600);
    fetcher
        .fetch_artifact_with_options(
            pin.download_url.as_deref().ok_or("缺少下载地址")?,
            pin.sha1.as_deref().map(|h| ("sha1", h)),
            LEAF,
            &downloaded,
            None,
            ArtifactDownloadOptions {
                max_bytes: pin.size_bytes,
                reject_redirects: true,
                official_origin: Some(origin),
                cancelled: Some(std::sync::Arc::new(move || {
                    std::time::Instant::now() >= deadline
                })),
                log: None,
            },
        )
        .await
        .map_err(|_| "从官方来源下载或校验候选文件失败")?;
    let root =
        open_directory_nofollow(&instance.metadata.instance_dir).map_err(|_| "无法打开实例目录")?;
    let env = community::environment_fingerprint(instance, &root)?;
    let staging = File::open(directory.path()).map_err(|_| "无法打开隔离目录")?;
    let result = community::validate_staged(
        root,
        staging,
        vec![InternalArtifact {
            file_name: LEAF.into(),
            ..pin.clone()
        }],
        instance.clone(),
        vec![],
        env,
        (),
    )
    .await?
    .pop()
    .ok_or("缺少 JAR 校验结果")?;
    let metadata = verified_metadata(&pin, result)?;
    retain(&downloaded, artifact)?;
    Ok((pin.file_name, metadata, dependencies))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn modrinth_requires_unique_primary_and_all_advertised_hashes() {
        let f = json!({"size":8,"filename":"m.jar","url":"https://cdn.modrinth.com/m.jar","hashes":{"sha1":"a".repeat(40),"sha512":"b".repeat(128)}});
        assert!(exact_file(
            Provider::Mr,
            &json!({"server_side":"unsupported"}),
            &json!({"files":[f]})
        )
        .is_err());
        assert!(exact_file(Provider::Mr, &Value::Null, &json!({"files":[f,f]})).is_err());
        let mut primary = f.clone();
        primary["primary"] = json!(true);
        primary["filename"] = json!("Primary-2.0.jar");
        let pin = exact_file(Provider::Mr, &Value::Null, &json!({"files":[f, primary]})).unwrap();
        assert_eq!(pin.file_name, "Primary-2.0.jar");
        let result = ArtifactValidation {
            size_bytes: 8,
            sha1: "a".repeat(40),
            sha512: "c".repeat(128),
            ..Default::default()
        };
        assert!(verified_metadata(&pin, result).is_err());
        for (key, val) in [
            ("size", json!(0)),
            ("filename", json!("../m.jar")),
            ("url", json!("https://edge.forgecdn.net/m.jar")),
            ("hashes", json!({"sha1":27})),
        ] {
            let mut bad = f.clone();
            bad[key] = val;
            assert!(exact_file(Provider::Mr, &Value::Null, &json!({"files":[bad]})).is_err());
        }
    }
    #[test]
    fn curseforge_respects_distribution_and_size() {
        let mut v = json!({"fileName":"m.jar","fileLength":9,"downloadUrl":"https://edge.forgecdn.net/m.jar","hashes":[{"algo":1,"value":"f".repeat(40)}]});
        assert_eq!(
            exact_file(Provider::Cf, &json!({}), &v).unwrap().file_name,
            "m.jar"
        );
        assert!(exact_file(Provider::Cf, &json!({"allowModDistribution":false}), &v).is_err());
        v["fileLength"] = json!(MAX_SINGLE_FILE_BYTES + 1);
        assert!(exact_file(Provider::Cf, &json!({}), &v).is_err());
    }
    #[test]
    fn retaining_candidate_never_replaces_an_entry() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("new");
        let dst = dir.path().join("artifact");
        std::fs::write(&src, b"candidate").unwrap();
        std::fs::write(&dst, b"old").unwrap();
        assert!(retain(&src, &dst).is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"old");
        std::fs::remove_file(&dst).unwrap();
        std::os::unix::fs::symlink("missing", &dst).unwrap();
        assert!(retain(&src, &dst).is_err());
        assert!(!dir.path().join("missing").exists());
    }
    #[test]
    fn inspected_fabric_metadata_keeps_dependencies_and_rejects_wrong_mc() {
        use crate::api_mods::additions::validation::{
            validate_jar_batch, JarArtifact, ValidationEnvironment,
        };
        use crate::modpack::ModLoaderType;
        use sha2::Digest;
        use std::io::Write;
        let dir = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let file = dir.path().join(LEAF);
        let mut zip = zip::ZipWriter::new(File::create(&file).unwrap());
        zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(br#"{"schemaVersion":1,"id":"upgrade","version":"2.0.0","depends":{"minecraft":"1.20.1","support":"*"}}"#).unwrap();
        zip.finish().unwrap();
        let bytes = std::fs::read(&file).unwrap();
        let pin = exact_file(Provider::Mr,&Value::Null,&json!({"files":[{"filename":"a.jar","url":"https://cdn.modrinth.com/a.jar","size":bytes.len(),"hashes":{"sha512":format!("{:x}",sha2::Sha512::digest(&bytes))}}]})).unwrap();
        let inspect = |mc| {
            let env = ValidationEnvironment {
                mc_version: mc,
                loader: Some(ModLoaderType::Fabric),
                loader_version: Some("0.15.11"),
                java_version: Some("17"),
                language_versions: &[],
                language_providers_ambiguous: false,
            };
            verified_metadata(
                &pin,
                validate_jar_batch(
                    &[JarArtifact {
                        file_name: LEAF,
                        path: &file,
                    }],
                    env,
                    &[],
                )
                .unwrap()
                .pop()
                .unwrap(),
            )
        };
        let meta = inspect("1.20.1").unwrap();
        assert!(meta.server_facts_complete);
        assert!(meta
            .server_dependencies
            .unwrap()
            .iter()
            .any(|d| d.mod_id == "support"));
        assert!(inspect("1.21.1").is_err());
    }
}
