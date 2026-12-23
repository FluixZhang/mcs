use crate::config::traits::ConfigStore;
use crate::fetcher::traits::ArtifactFetcher;
use crate::installer::types::{InstallProgressEvent, InstallerError, LogLevel, ProgressSender};
use crate::modpack::ModLoaderType;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::info;

use crate::fetcher::sources;
const LOADER_INSTALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(900);
const MAX_INSTALLER_ERROR_CHARS: usize = 200;

/// Resolve the headless loader-install timeout from the `installer` config namespace.
/// Falls back to the historical constant when the store is unregistered/unset.
pub(crate) async fn loader_install_timeout(config_store: &dyn ConfigStore) -> std::time::Duration {
    config_store
        .get("installer", "loader_install_timeout_secs")
        .await
        .ok()
        .and_then(|v| v.as_u64())
        .filter(|secs| *secs > 0)
        .map(std::time::Duration::from_secs)
        .unwrap_or(LOADER_INSTALL_TIMEOUT)
}
pub struct LoaderLaunchConfig {
    pub jvm_args_suffix: Vec<String>,
    pub loader_type: Option<ModLoaderType>,
    pub loader_version: Option<String>,
}

/// NeoForge uses `<minor>.<patch>.<build>` for MC 1.x and
/// `<year>.<release>.<patch>.<build>` for calendar releases (26.1 means 26.1.0).
pub(crate) fn neoforge_release_prefix(mc_version: &str) -> Option<String> {
    let parts = mc_version.split('.').map(str::parse::<u32>).collect::<Result<Vec<_>, _>>().ok()?;
    let (major, minor, patch) = match *parts.as_slice() {
        [major, minor] => (major, minor, 0),
        [major, minor, patch] => (major, minor, patch),
        _ => return None,
    };
    let prefix = match major {
        1 if (minor, patch) == (20, 1) => "47.1.".into(),
        1 if minor >= 20 => format!("{minor}.{patch}."),
        26.. => format!("{major}.{minor}.{patch}."),
        _ => return None,
    };
    Some(prefix)
}

pub(crate) fn neoforge_release_matches(prefix: &str, build: &str) -> bool {
    // +snapshot-N/+pre-N target a preview game build, not the requested release.
    build.starts_with(prefix) && !build.contains('+')
}

pub(crate) fn validate_neoforge_release(mc: &str, build: &str) -> Result<(), String> {
    if neoforge_release_prefix(mc).is_some_and(|prefix| !neoforge_release_matches(&prefix, build)) {
        return Err(format!("NeoForge {build} does not target Minecraft {mc}"));
    }
    Ok(())
}

pub struct LoaderInstaller;

impl LoaderInstaller {
    /// 确保 Loader 所需的依赖库 (libraries/) 与启动参数就绪
    pub async fn ensure_loader_dependencies(
        staging_dir: &Path,
        mc_version: &str,
        primary_loader_raw: &str,
        java_path: &Path,
        fetcher: &dyn ArtifactFetcher,
        log: Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync>,
        progress_tx: Option<ProgressSender>,
    ) -> Result<LoaderLaunchConfig, InstallerError> {
        Self::ensure_loader_dependencies_with_config(
            staging_dir, mc_version, primary_loader_raw, java_path, fetcher, log, progress_tx, None,
        )
        .await
    }

    /// Same as [`ensure_loader_dependencies`], but honours the `installer` config
    /// namespace (currently `loader_install_timeout_secs`) when a store is provided.
    #[allow(clippy::too_many_arguments)]
    pub async fn ensure_loader_dependencies_with_config(
        staging_dir: &Path,
        mc_version: &str,
        primary_loader_raw: &str,
        java_path: &Path,
        fetcher: &dyn ArtifactFetcher,
        log: Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync>,
        progress_tx: Option<ProgressSender>,
        config_store: Option<&dyn ConfigStore>,
    ) -> Result<LoaderLaunchConfig, InstallerError> {
        Self::ensure_loader_dependencies_with_catalog(
            staging_dir,
            mc_version,
            primary_loader_raw,
            java_path,
            fetcher,
            log,
            progress_tx,
            config_store,
            None,
        )
        .await
    }

    /// Manifest/catalog-aware loader installation entrypoint.
    #[allow(clippy::too_many_arguments)]
    pub async fn ensure_loader_dependencies_with_catalog(
        staging_dir: &Path,
        mc_version: &str,
        primary_loader_raw: &str,
        java_path: &Path,
        fetcher: &dyn ArtifactFetcher,
        log: Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync>,
        progress_tx: Option<ProgressSender>,
        config_store: Option<&dyn ConfigStore>,
        catalog: Option<Arc<crate::server_versions::ServerVersionCatalogService>>,
    ) -> Result<LoaderLaunchConfig, InstallerError> {
        let use_manifest = match &catalog {
            Some(c) => {
                c.feature_flags().await.use_manifest_installer
                    && c.metadata().active_generation().is_ok()
            }
            None => false,
        };
        let active_catalog = use_manifest.then_some(catalog.as_deref()).flatten();
        let install_timeout = match config_store {
            Some(store) => loader_install_timeout(store).await,
            None => LOADER_INSTALL_TIMEOUT,
        };
        let (loader_type, loader_version) = parse_loader_identity(primary_loader_raw);
        if let (Some(ModLoaderType::NeoForge), Some(build)) = (loader_type, loader_version.as_deref()) {
            validate_neoforge_release(mc_version, build).map_err(InstallerError::ExecutionFailed)?;
        }
        // Set when a loader installer was actually attempted and did not complete, so a
        // half-installed loader can never be reported as a successful loader server.
        let mut installer_failure: Option<String> = None;

        // 1. 检查 libraries/ 是否已存在且非空 (如已在 Server Pack 中打包)
        let libraries_dir = staging_dir.join("libraries");
        let has_libraries = libraries_dir.exists() && has_files(&libraries_dir).await;

        let is_bundled = if loader_type == Some(ModLoaderType::Fabric) {
            // A pack may include unrelated libraries; that does not install a Fabric launcher.
            match tokio::fs::symlink_metadata(staging_dir.join("fabric-server-launch.jar")).await {
                Ok(m) if m.is_file() && m.len() != 0 => true,
                Ok(_) => return Err(InstallerError::ExecutionFailed("Invalid bundled Fabric launcher".into())),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(e) => return Err(e.into()),
            }
        } else { has_libraries };
        if is_bundled {
            log(
                "resolve_loader",
                LogLevel::INFO,
                &format!("Pre-bundled loader foundation detected in staging for {:?}.", loader_type),
            );
        } else if let (Some(l_type), Some(l_ver)) = (loader_type, &loader_version) {
            log(
                "resolve_loader",
                LogLevel::INFO,
                &format!("No pre-bundled libraries found. Resolving loader installer for {:?} {}...", l_type, l_ver),
            );

            // 尝试下载并无头执行 Loader Installer
            if l_type == ModLoaderType::Fabric {
                let base = sources::FABRIC.base(config_store).await;
                let maven = sources::FABRIC_MAVEN.base(config_store).await;
                let configured_installer = sources::FABRIC_INSTALLER.read(config_store).await;
                for coordinate in [mc_version, l_ver.as_str()] {
                    super::staging::validate_version(coordinate)?;
                    if coordinate.starts_with('-') {
                        return Err(InstallerError::ExecutionFailed("Invalid Fabric version argument".into()));
                    }
                }
                let _used_installer = super::fabric::install_with_catalog(
                    staging_dir,
                    mc_version,
                    l_ver,
                    &configured_installer,
                    active_catalog,
                    &base,
                    &maven,
                    java_path,
                    fetcher,
                    install_timeout,
                    log.clone(),
                    progress_tx.clone(),
                )
                .await?;
            } else {
                // Prefer exact official installer URL/checksum from local metadata catalog when enabled.
                let catalog_asset = active_catalog
                    .and_then(|c| c.resolve_loader_installer_asset(l_type, l_ver).ok());
                let (installer_url_opt, expected_digest) = if let Some(asset) = catalog_asset {
                    let digest = asset.hash_algo.zip(asset.hash_value);
                    (asset.url, digest)
                } else {
                    let source = if l_type == ModLoaderType::NeoForge { sources::NEO } else { sources::FORGE };
                    let base = source.base(config_store).await;
                    let url = match l_type {
                        ModLoaderType::NeoForge if mc_version == "1.20.1" => Some(format!(
                            "{base}/net/neoforged/forge/1.20.1-{l_ver}/forge-1.20.1-{l_ver}-installer.jar"
                        )),
                        ModLoaderType::NeoForge => Some(format!(
                            "{base}/net/neoforged/neoforge/{}/neoforge-{}-installer.jar",
                            l_ver, l_ver
                        )),
                        ModLoaderType::Forge => {
                            let forge_full_ver = if l_ver.starts_with(mc_version) {
                                l_ver.clone()
                            } else {
                                format!("{}-{}", mc_version, l_ver)
                            };
                            Some(format!(
                                "{base}/net/minecraftforge/forge/{}/forge-{}-installer.jar",
                                forge_full_ver, forge_full_ver
                            ))
                        }
                        _ => None,
                    };
                    (url, None)
                };

            if let Some(installer_url) = installer_url_opt {
                let installer_filename = format!("{}-installer.jar", primary_loader_raw);
                let installer_path = staging_dir.join(&installer_filename);

                log(
                    "resolve_loader",
                    LogLevel::INFO,
                    &format!("Fetching {} from official source...", installer_filename),
                );

                let checksum_ref = expected_digest
                    .as_ref()
                    .map(|(algo, val)| (algo.as_str(), val.as_str()));
                let is_cached = match checksum_ref {
                    Some((algo, val)) => fetcher.is_cached(algo, val).await,
                    None => false,
                };
                let start_t = std::time::Instant::now();
                let dl_res = fetcher
                    .fetch_artifact(&installer_url, checksum_ref, &installer_filename, &installer_path)
                    .await;
                let elapsed = start_t.elapsed().as_secs_f64();

                match dl_res {
                    Ok(_) => {
                        let size_bytes = tokio::fs::metadata(&installer_path).await.map(|m| m.len()).unwrap_or(0);
                        if let Some(ref tx) = progress_tx {
                            let _ = tx.send(InstallProgressEvent {
                                stage: "resolve_loader".into(),
                                resource_name: installer_filename.clone(),
                                current: 1,
                                total: 1,
                                size_bytes,
                                is_cache_hit: is_cached,
                                elapsed_secs: elapsed,
                                is_done: true,
                                message: None,
                            });
                        }
                        log(
                            "resolve_loader",
                            LogLevel::INFO,
                            &format!("Loader installer downloaded ({:.2} MB in {:.2}s). Running headless server installation (--installServer)...", size_bytes as f64 / 1024.0 / 1024.0, elapsed),
                        );

                        // 执行无头安装
                        let mut cmd = tokio::process::Command::new(java_path);
                        cmd.current_dir(staging_dir);
                        cmd.args(["-jar", &installer_filename, "--installServer"]);
                        // Dropping a timed-out output future must also terminate its child.
                        cmd.kill_on_drop(true);

                        // Bound headless execution; use the same duration in diagnostics.
                        let run_result = tokio::time::timeout(install_timeout, super::process_output::run_logged(&mut cmd, log.clone())).await;
                        match run_result {
                            Ok(Ok(output)) if output.status.success() => {
                                log("resolve_loader", LogLevel::INFO, "Headless loader installation completed successfully. Dependencies generated in libraries/.");
                                let _ = tokio::fs::remove_file(&installer_path).await;
                                let _ = tokio::fs::remove_file(staging_dir.join(format!("{}.log", installer_filename))).await;
                            }
                            Ok(Ok(output)) => {
                                let stderr = String::from_utf8_lossy(&output.stderr);
                                installer_failure = Some(format!("exit status {}: {}", output.status, format!("{}\n{}", String::from_utf8_lossy(&output.stdout), stderr).chars().take(MAX_INSTALLER_ERROR_CHARS).collect::<String>()));
                                log("resolve_loader", LogLevel::WARN, &format!("Headless loader install warning: exit status {}: {}", output.status, stderr.chars().take(MAX_INSTALLER_ERROR_CHARS).collect::<String>()));
                            }
                            Ok(Err(e)) => {
                                installer_failure = Some(format!("execute/read failed: {e}"));
                                log("resolve_loader", LogLevel::ERROR, &format!("Failed to execute/read headless loader installer: {e}"));
                            }
                            Err(_) => {
                                installer_failure = Some(format!("timed out after {}s", install_timeout.as_secs()));
                                log("resolve_loader", LogLevel::ERROR, &format!("Headless loader installer timed out after {}s; installation will fail.", install_timeout.as_secs()));
                                let _ = tokio::fs::remove_file(&installer_path).await;
                            }
                        }
                    }
                    Err(e) => {
                        installer_failure = Some(format!("installer download failed: {e}"));
                        log(
                            "resolve_loader",
                            LogLevel::WARN,
                            &format!("Could not fetch loader installer ({}), will attempt direct jar discovery: {}", installer_filename, e),
                        );
                    }
                }
            }
            }
        }

        // A failed installer must never be accepted just because it left partial
        // args files (or because discovery can fall back to the vanilla server.jar).
        if let Some(reason) = installer_failure {
            return Err(InstallerError::ExecutionFailed(format!(
                "Loader installer failed; refusing to commit an incomplete installation: {reason}"
            )));
        }
        let jvm_args_suffix = discover_launch_arguments(staging_dir).await;
        if loader_type.is_some_and(|loader| !super::curseforge::launch_matches_loader(&jvm_args_suffix, loader)) {
            return Err(InstallerError::ExecutionFailed(
                "Loader installation did not produce a matching loader launch entrypoint (vanilla fallback rejected)".into(),
            ));
        }
        // Verify exact coordinate match for NeoForge (always) and Forge (when installed by us).
        if let (Some(l_kind @ (ModLoaderType::NeoForge | ModLoaderType::Forge)), Some(entry)) =
            (loader_type, jvm_args_suffix.first())
        {
            if l_kind == ModLoaderType::NeoForge || !is_bundled {
                if let Some(path) = entry.strip_prefix('@') {
                    let actual = maven_args_version(path, l_kind, mc_version)
                        .ok_or_else(|| InstallerError::ExecutionFailed(format!("Unrecognized {l_kind:?} launch entrypoint")))?;
                    if l_kind == ModLoaderType::NeoForge {
                        validate_neoforge_release(mc_version, actual).map_err(InstallerError::ExecutionFailed)?;
                    }
                    if let Some(expected) = loader_version.as_deref() {
                        let norm_expected = if l_kind == ModLoaderType::Forge {
                            expected
                                .strip_prefix(mc_version)
                                .and_then(|s| s.strip_prefix('-'))
                                .unwrap_or(expected)
                        } else {
                            expected
                        };
                        if norm_expected != actual {
                            return Err(InstallerError::ExecutionFailed(format!(
                                "{l_kind:?} launch entrypoint is for {actual}, not the declared {expected}"
                            )));
                        }
                    }
                }
            }
        }
        // Legacy Forge 1.7.10 builds (FML < 7.99.x) crash under Java 8u20+ before the
        // server starts (MinecraftForge/FML PR #501). Patch the launcher in place so a
        // freshly installed legacy instance can actually boot.
        if let Some(jar) = resolve_launch_target(staging_dir).jar {
            if jar.starts_with("forge-") && jar.ends_with(".jar") {
                if let Err(error) = patch_legacy_forge_launcher(&staging_dir.join(&jar)) {
                    log(
                        "resolve_loader",
                        LogLevel::WARN,
                        &format!("Legacy Forge launcher compatibility patch skipped: {}", error),
                    );
                }
            }
        }

        Ok(LoaderLaunchConfig {
            jvm_args_suffix,
            loader_type,
            loader_version,
        })
    }
}

/// Version in an official Linux launch args coordinate. Original Forge (and
/// the 1.20.1 NeoForge fork) prepend the game version to the loader build.
/// Never infer a build from another loader's namespace or a different game.
/// Accept exactly one path segment for the version, not an arbitrary suffix.
pub(crate) fn maven_args_version<'a>(path: &'a str, loader: ModLoaderType, mc: &str) -> Option<&'a str> {
    let dir = path.strip_suffix("/unix_args.txt")?;
    let version = match loader {
        ModLoaderType::Forge => dir.strip_prefix("libraries/net/minecraftforge/forge/")?
            .strip_prefix(mc)?.strip_prefix('-')?,
        ModLoaderType::NeoForge if mc == "1.20.1" => dir.strip_prefix("libraries/net/neoforged/forge/1.20.1-")?,
        ModLoaderType::NeoForge => dir.strip_prefix("libraries/net/neoforged/neoforge/")?,
        _ => return None,
    };
    (!version.is_empty() && version != "." && version != ".." &&
        version.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+_".contains(&b))).then_some(version)
}

/// 解析 Loader 字符串 (如 "neoforge-20.4.80" -> (Some(NeoForge), Some("20.4.80")))
pub fn parse_loader_identity(raw: &str) -> (Option<ModLoaderType>, Option<String>) {
    let lower = raw.to_lowercase();
    if let Some(pos) = lower.find('-') {
        let prefix = &lower[..pos];
        let ver = raw[pos + 1..].trim().to_string();
        let l_type = match prefix {
            "neoforge" => Some(ModLoaderType::NeoForge),
            "forge" => Some(ModLoaderType::Forge),
            "fabric" => Some(ModLoaderType::Fabric),
            "quilt" => Some(ModLoaderType::Quilt),
            _ => None,
        };
        (l_type, if ver.is_empty() { None } else { Some(ver) })
    } else {
        let l_type = match lower.as_str() {
            "neoforge" => Some(ModLoaderType::NeoForge),
            "forge" => Some(ModLoaderType::Forge),
            "fabric" => Some(ModLoaderType::Fabric),
            "quilt" => Some(ModLoaderType::Quilt),
            _ => None,
        };
        (l_type, None)
    }
}

/// The single launch entrypoint resolved for an instance directory.
///
/// Both fields are relative to the instance directory. A modern Forge/NeoForge
/// `unix_args.txt` takes precedence over any jar.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchTarget {
    /// Relative `libraries/**/unix_args.txt` for modern Forge/NeoForge.
    pub unix_args: Option<PathBuf>,
    /// Relative file name of the best launchable jar, if any.
    pub jar: Option<String>,
}

/// Resolve the launch entrypoint for an instance directory.
///
/// This is the single source of truth shared by install-time discovery
/// ([`discover_launch_arguments`]) and start-time re-synthesis
/// (`instance::manager`), so the two can never disagree about what to launch.
/// Before this existed the runtime used a weaker, vanilla-first list and would
/// launch `server.jar` for a legacy Forge instance.
///
/// Precedence (first hit wins):
/// 1. `libraries/**/unix_args.txt` — modern Forge / NeoForge module launch
/// 2. `fabric-server-launch.jar`
/// 3. `paper.jar`
/// 4. legacy/modern Forge launcher `forge-*.jar`, excluding any name containing
///    `installer`
/// 5. `neoforge.jar`, then `forge.jar`
/// 6. `server.jar` — vanilla, the last resort
pub fn resolve_launch_target(instance_dir: &Path) -> LaunchTarget {
    LaunchTarget {
        unix_args: find_unix_args_file(instance_dir),
        jar: find_launch_jar(instance_dir),
    }
}

/// Best launchable jar by the precedence above, relative to `instance_dir`.
fn find_launch_jar(instance_dir: &Path) -> Option<String> {
    for name in ["fabric-server-launch.jar", "paper.jar"] {
        if instance_dir.join(name).is_file() {
            return Some(name.to_string());
        }
    }
    if let Some(forge) = find_forge_jar(instance_dir) {
        return Some(forge);
    }
    for name in ["neoforge.jar", "forge.jar"] {
        if instance_dir.join(name).is_file() {
            return Some(name.to_string());
        }
    }
    if instance_dir.join("server.jar").is_file() {
        return Some("server.jar".to_string());
    }
    None
}

/// 启发式发现最佳启动参数 (与运行时共享 [`resolve_launch_target`])
pub async fn discover_launch_arguments(staging_dir: &Path) -> Vec<String> {
    let target = resolve_launch_target(staging_dir);
    if let Some(rel) = target.unix_args {
        info!("Found Modern Forge/NeoForge args file: {:?}", rel);
        return vec![format!("@{}", rel.to_string_lossy()), "nogui".to_string()];
    }
    let jar = target.jar.unwrap_or_else(|| "server.jar".to_string());
    vec!["-jar".to_string(), jar, "nogui".to_string()]
}

/// 深度查找 libraries/ 下的 unix_args.txt，返回相对实例目录的路径
fn find_unix_args_file(staging_dir: &Path) -> Option<PathBuf> {
    let libraries_dir = staging_dir.join("libraries");
    if !libraries_dir.exists() {
        return None;
    }

    let mut stack = vec![libraries_dir];
    while let Some(current) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&current) else { continue; };
        for entry in read.flatten() {
            let path = entry.path();
            if path.is_file() {
                if entry.file_name() == "unix_args.txt" {
                    if let Ok(rel) = path.strip_prefix(staging_dir) {
                        return Some(rel.to_path_buf());
                    }
                }
            } else if path.is_dir() {
                stack.push(path);
            }
        }
    }
    None
}

/// 查找传统的 forge-*-universal.jar 或 forge-*.jar，返回文件名
fn find_forge_jar(staging_dir: &Path) -> Option<String> {
    let read = std::fs::read_dir(staging_dir).ok()?;
    let mut candidates = Vec::new();
    for entry in read.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("forge-") && name.ends_with(".jar") && !name.contains("installer") {
            if name.contains("universal") {
                return Some(name);
            }
            candidates.push(name);
        }
    }
    // Deterministic alphabetical choice when several non-universal launchers exist.
    candidates.into_iter().min()
}

/// One constant-pool entry of a class file; only the shapes we must inspect are
/// modelled, every other tag is kept opaque.
enum LegacyCpEntry {
    Utf8(Vec<u8>),
    Class(u16),
    NameAndType(u16, u16),
    Ref(u16, u16),
    Other,
}

/// Parse a class file's constant pool (indices 1..constant_pool_count).
/// Returns `None` on any malformed input rather than guessing.
fn parse_legacy_constant_pool(bytes: &[u8]) -> Option<Vec<Option<LegacyCpEntry>>> {
    if bytes.len() < 10 || bytes[..4] != [0xCA, 0xFE, 0xBA, 0xBE] {
        return None;
    }
    let count = u16::from_be_bytes([*bytes.get(8)?, *bytes.get(9)?]) as usize;
    if count == 0 {
        return None;
    }
    let mut cp: Vec<Option<LegacyCpEntry>> = Vec::with_capacity(count);
    cp.push(None);
    let mut i = 10usize;
    let mut index = 1usize;
    while index < count {
        let tag = *bytes.get(i)?;
        i += 1;
        match tag {
            1 => {
                let len = u16::from_be_bytes([*bytes.get(i)?, *bytes.get(i + 1)?]) as usize;
                i += 2;
                let value = bytes.get(i..i + len)?.to_vec();
                i += len;
                cp.push(Some(LegacyCpEntry::Utf8(value)));
            }
            7 | 8 | 16 | 19 | 20 => {
                let value = u16::from_be_bytes([*bytes.get(i)?, *bytes.get(i + 1)?]);
                i += 2;
                cp.push(Some(LegacyCpEntry::Class(value)));
            }
            15 => {
                i += 3;
                cp.push(Some(LegacyCpEntry::Other));
            }
            3 | 4 => {
                i += 4;
                cp.push(Some(LegacyCpEntry::Other));
            }
            5 | 6 => {
                i += 8;
                cp.push(Some(LegacyCpEntry::Other));
                cp.push(None);
                index += 1;
            }
            9 | 10 | 11 | 12 | 17 | 18 => {
                let a = u16::from_be_bytes([*bytes.get(i)?, *bytes.get(i + 1)?]);
                let b = u16::from_be_bytes([*bytes.get(i + 2)?, *bytes.get(i + 3)?]);
                i += 4;
                cp.push(Some(if tag == 12 {
                    LegacyCpEntry::NameAndType(a, b)
                } else {
                    LegacyCpEntry::Ref(a, b)
                }));
            }
            _ => return None,
        }
        index += 1;
    }
    Some(cp)
}

/// Constant-pool indices of `java/util/Collections.sort(List, Comparator)`.
fn legacy_collections_sort_refs(cp: &[Option<LegacyCpEntry>]) -> Vec<u16> {
    let utf8 = |index: u16| -> Option<&[u8]> {
        match cp.get(index as usize) {
            Some(Some(LegacyCpEntry::Utf8(value))) => Some(value.as_slice()),
            _ => None,
        }
    };
    let mut refs = Vec::new();
    for (index, entry) in cp.iter().enumerate() {
        let Some(LegacyCpEntry::Ref(class_index, nat_index)) = entry else {
            continue;
        };
        let is_collections = matches!(
            cp.get(*class_index as usize),
            Some(Some(LegacyCpEntry::Class(name_index))) if utf8(*name_index) == Some(b"java/util/Collections")
        );
        if !is_collections {
            continue;
        }
        if let Some(Some(LegacyCpEntry::NameAndType(name_index, desc_index))) = cp.get(*nat_index as usize)
        {
            if utf8(*name_index) == Some(b"sort")
                && utf8(*desc_index) == Some(b"(Ljava/util/List;Ljava/util/Comparator;)V")
            {
                refs.push(index as u16);
            }
        }
    }
    refs
}

/// Neutralise the `Collections.sort` call inside FML's `CoreModManager` so the
/// legacy 1.7.10 launcher survives Java 8u20+ (FML PR #501).
///
/// `sortTweakList` sorts the live launchwrapper tweak list with `Collections.sort`,
/// which on Java 8u20+ routes through `ArrayList.sort` and bumps the list's
/// `modCount` while launchwrapper is iterating it. The next `Iterator.remove()`
/// throws `ConcurrentModificationException` before Minecraft ever starts. Later
/// FML builds sort an array copy and write it back with `List.set`; replacing the
/// offending `invokestatic` with three `nop`s achieves the same for a bare server
/// (the default tweak order is already the desired one).
///
/// Returns `Ok(true)` when the class was rewritten, `Ok(false)` when there is
/// nothing to patch (already patched, no FML class, or a build without the bug).
pub fn patch_legacy_forge_launcher(forge_jar: &Path) -> Result<bool, String> {
    const FML_CLASS: &str = "cpw/mods/fml/relauncher/CoreModManager.class";
    if !forge_jar.is_file() {
        return Ok(false);
    }
    let file = std::fs::File::open(forge_jar).map_err(|error| error.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|error| error.to_string())?;
    let mut class_bytes = match archive.by_name(FML_CLASS) {
        Ok(mut entry) => {
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut bytes).map_err(|error| error.to_string())?;
            bytes
        }
        Err(_) => return Ok(false),
    };
    let Some(cp) = parse_legacy_constant_pool(&class_bytes) else {
        return Ok(false);
    };
    let refs = legacy_collections_sort_refs(&cp);
    if refs.is_empty() {
        return Ok(false);
    }
    let mut patched = 0usize;
    for reference in refs {
        let pattern = [0xB8u8, (reference >> 8) as u8, reference as u8];
        let mut position = 0usize;
        while position + 3 <= class_bytes.len() {
            if class_bytes[position..position + 3] == pattern {
                class_bytes[position] = 0x00;
                class_bytes[position + 1] = 0x00;
                class_bytes[position + 2] = 0x00;
                patched += 1;
                position += 3;
            } else {
                position += 1;
            }
        }
    }
    if patched == 0 {
        return Ok(false);
    }
    // Rewrite the jar with the patched class, preserving entry names, compression
    // and unix permissions. The original archive is replaced only on success.
    let temp = forge_jar.with_extension("jar.mcs-legacy-patch");
    {
        let output = std::fs::File::create(&temp).map_err(|error| error.to_string())?;
        let mut writer = zip::ZipWriter::new(output);
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).map_err(|error| error.to_string())?;
            let name = entry.name().to_string();
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(entry.compression())
                .unix_permissions(entry.unix_mode().unwrap_or(0o644));
            writer.start_file(name.clone(), options).map_err(|error| error.to_string())?;
            if name == FML_CLASS {
                std::io::Write::write_all(&mut writer, &class_bytes).map_err(|error| error.to_string())?;
            } else {
                std::io::copy(&mut entry, &mut writer).map_err(|error| error.to_string())?;
            }
        }
        writer.finish().map_err(|error| error.to_string())?;
    }
    std::fs::rename(&temp, forge_jar).map_err(|error| error.to_string())?;
    info!(
        "Patched legacy Forge launcher {:?}: neutralised {} buggy Collections.sort call(s)",
        forge_jar,
        patched
    );
    Ok(true)
}

async fn has_files(dir: &Path) -> bool {
    if let Ok(mut read) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(entry)) = read.next_entry().await {
            if entry.path().is_file() || entry.path().is_dir() {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::traits::{ConfigStore, ConfigurableComponent};
    use crate::config::types::ConfigValue;

    /// The headless install timeout must be store-driven: lowering
    /// `loader_install_timeout_secs` must change the enforced duration.
    #[tokio::test]
    async fn loader_install_timeout_is_store_driven() {
        // Unregistered store -> historical default.
        let empty = crate::config::InMemoryConfigStore::new();
        assert_eq!(loader_install_timeout(&empty).await, LOADER_INSTALL_TIMEOUT);

        // Registered schema with default value -> unchanged.
        let store = crate::config::InMemoryConfigStore::new();
        let def = crate::installer::schema::InstallerConfigDef;
        store.register_schema(def.namespace(), def.config_schema()).await.unwrap();
        assert_eq!(loader_install_timeout(&store).await, LOADER_INSTALL_TIMEOUT);

        // Lowered timeout -> enforced value.
        store
            .set("installer", "loader_install_timeout_secs", ConfigValue::Integer(1))
            .await
            .unwrap();
        assert_eq!(loader_install_timeout(&store).await, std::time::Duration::from_secs(1));
    }

    /// A directory holding both the vanilla `server.jar` and a legacy Forge
    /// launcher must resolve to the Forge jar, not vanilla. This is the exact
    /// regression that made the platform launch vanilla for a Forge instance.
    #[test]
    fn launch_target_prefers_forge_jar_over_vanilla_server_jar() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("server.jar"), b"vanilla").unwrap();
        std::fs::write(dir.path().join("forge-1.7.10-10.13.0.1150-universal.jar"), b"forge")
            .unwrap();
        let target = resolve_launch_target(dir.path());
        assert_eq!(target.unix_args, None);
        assert_eq!(
            target.jar.as_deref(),
            Some("forge-1.7.10-10.13.0.1150-universal.jar")
        );
    }

    /// A vanilla directory (only `server.jar`) still resolves to `server.jar`.
    #[test]
    fn launch_target_falls_back_to_vanilla_server_jar() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("server.jar"), b"vanilla").unwrap();
        let target = resolve_launch_target(dir.path());
        assert_eq!(target.unix_args, None);
        assert_eq!(target.jar.as_deref(), Some("server.jar"));
    }

    /// `unix_args.txt` keeps winning, an `*-installer.jar` is never launched,
    /// and a directory without a real entrypoint has no jar.
    #[test]
    fn launch_target_precedence_excludes_installer_and_keeps_unix_args_first() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("forge-1.7.10-10.13.0.1150-installer.jar"), b"installer")
            .unwrap();
        std::fs::write(dir.path().join("server.jar"), b"vanilla").unwrap();
        assert_eq!(resolve_launch_target(dir.path()).jar.as_deref(), Some("server.jar"));

        let args = dir
            .path()
            .join("libraries/net/neoforged/neoforge/20.4.237/unix_args.txt");
        std::fs::create_dir_all(args.parent().unwrap()).unwrap();
        std::fs::write(&args, b"").unwrap();
        let target = resolve_launch_target(dir.path());
        assert_eq!(
            target.unix_args.as_deref(),
            Some(Path::new(
                "libraries/net/neoforged/neoforge/20.4.237/unix_args.txt"
            ))
        );
    }

    /// Discovery shares the same precedence: a legacy Forge directory yields
    /// `-jar forge-*.jar nogui`, never vanilla.
    #[tokio::test]
    async fn discover_launch_arguments_matches_shared_precedence() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("server.jar"), b"vanilla").unwrap();
        std::fs::write(dir.path().join("forge-1.7.10-10.13.0.1150-universal.jar"), b"forge")
            .unwrap();
        assert_eq!(
            discover_launch_arguments(dir.path()).await,
            vec![
                "-jar",
                "forge-1.7.10-10.13.0.1150-universal.jar",
                "nogui"
            ]
        );
    }

    #[tokio::test]
    async fn bundled_neoforge_args_must_match_declared_build_and_channel() {
        let dir = tempfile::tempdir().unwrap();
        let relative = "libraries/net/neoforged/neoforge/26.1.0.19-beta/unix_args.txt";
        let args = dir.path().join(relative);
        std::fs::create_dir_all(args.parent().unwrap()).unwrap();
        std::fs::write(args, "fixture").unwrap();
        let fetcher = crate::fetcher::MockModpackFetcher::new();
        for version in ["26.1.0.19-beta", "26.1.0.19-alpha", "26.1.0.19"] {
            let result = LoaderInstaller::ensure_loader_dependencies(
                dir.path(), "26.1", &format!("neoforge-{version}"), Path::new("unused"),
                &fetcher, Arc::new(|_, _, _| {}), None,
            ).await;
            if version == "26.1.0.19-beta" {
                let launch = result.unwrap();
                assert_eq!(launch.loader_version.as_deref(), Some(version));
                assert_eq!(launch.jvm_args_suffix[0], format!("@{relative}"));
            } else {
                assert!(matches!(result, Err(InstallerError::ExecutionFailed(ref detail))
                    if detail.contains("not the declared")), "{version}");
            }
        }
    }

    #[tokio::test]
    async fn bundled_neoforge_patch_must_match_game_even_without_a_declared_loader_build() {
        let dir = tempfile::tempdir().unwrap();
        let args = dir.path().join("libraries/net/neoforged/neoforge/26.1.2.127/unix_args.txt");
        std::fs::create_dir_all(args.parent().unwrap()).unwrap();
        std::fs::write(args, "--fml.mcVersion 26.1.2").unwrap();
        let fetcher = crate::fetcher::MockModpackFetcher::new();
        for loader in ["neoforge", "neoforge-26.1.2.127"] {
            for game in ["26.1", "26.1.2"] {
                let result = LoaderInstaller::ensure_loader_dependencies(dir.path(), game, loader,
                    Path::new("unused"), &fetcher, Arc::new(|_, _, _| {}), None).await;
                if game == "26.1" {
                    assert!(matches!(result, Err(InstallerError::ExecutionFailed(ref detail))
                        if detail.contains("26.1.2.127 does not target Minecraft 26.1")));
                } else {
                    assert!(result.is_ok());
                }
            }
        }
    }

    #[tokio::test]
    async fn failed_installer_rejects_partial_args_and_vanilla_fallback() {
        use std::os::unix::fs::PermissionsExt;
        for partial_args in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("instance");
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("server.jar"), b"vanilla").unwrap();
            let java = tmp.path().join("fake-java");
            let script = if partial_args {
                "#!/bin/sh\nmkdir -p libraries/net/neoforged/neoforge/21.1.248\nprintf 'partial' > libraries/net/neoforged/neoforge/21.1.248/unix_args.txt\necho 'library download timed out'\nexit 1\n"
            } else {
                "#!/bin/sh\necho 'library download timed out'\nexit 1\n"
            };
            std::fs::write(&java, script).unwrap();
            std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();
            let fetcher = crate::fetcher::MockModpackFetcher::new();
            let err = LoaderInstaller::ensure_loader_dependencies_with_config(
                &root, "1.21.1", "neoforge-21.1.248", &java, &fetcher,
                std::sync::Arc::new(|_, _, _| {}), None, None,
            ).await.err().expect("failed installer must not succeed");
            assert!(err.to_string().contains("Loader installer failed"), "{err}");
            assert!(err.to_string().contains("library download timed out"), "{err}");
        }
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn forge_and_neoforge_forward_installer_output_to_the_job_logger() {
        use std::os::unix::fs::PermissionsExt;
        for (mc, loader, library, artifact) in [
            ("1.21.1", "neoforge-21.1.248", "net/neoforged/neoforge/21.1.248", "neoforge-21.1.248"),
            ("26.1", "neoforge-26.1.0.19-beta", "net/neoforged/neoforge/26.1.0.19-beta", "neoforge-26.1.0.19-beta"),
            ("1.20.1", "neoforge-47.1.106", "net/neoforged/forge/1.20.1-47.1.106", "forge-1.20.1-47.1.106"),
            ("1.20.1", "forge-1.20.1-47.2.0", "net/minecraftforge/forge/1.20.1-47.2.0", "forge-1.20.1-47.2.0"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("staging");
            std::fs::create_dir(&root).unwrap();
            let java = temp.path().join("fixture-java");
            std::fs::write(&java, format!("#!/bin/sh\ngrep -qx verified-coordinate \"$2\" || exit 1\necho 'fixture installer stdout'\necho 'fixture installer stderr' >&2\nmkdir -p libraries/{library}\nprintf 'fixture' > libraries/{library}/unix_args.txt\n")).unwrap();
            std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();
            let rows = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let captured = rows.clone();
            let log: Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync> = Arc::new(move |stage, _, message| {
                assert_eq!(stage, "resolve_loader");
                captured.lock().unwrap().push(message.to_string());
            });
            let fetcher = crate::fetcher::MockModpackFetcher::new();
            use crate::config::{ConfigurableComponent, ConfigValue, InMemoryConfigStore};
            let store = InMemoryConfigStore::new();
            store.register_schema("fetcher", crate::fetcher::ArtifactFetcherConfigDef.config_schema()).await.unwrap();
            let source = if loader.starts_with("neoforge-") { sources::NEO } else { sources::FORGE };
            let base = "https://mirror.example/loader";
            store.set("fetcher", source.0, ConfigValue::String(format!("{base}/"))).await.unwrap();
            fetcher.register_artifact(&format!("{base}/{library}/{artifact}-installer.jar"), b"verified-coordinate".to_vec()).await;
            LoaderInstaller::ensure_loader_dependencies_with_config(&root, mc, loader, &java, &fetcher, log, None, Some(&store)).await.unwrap();
            let messages = rows.lock().unwrap().join("\n");
            assert!(messages.contains("[installer stdout]\nfixture installer stdout"), "{messages}");
            assert!(messages.contains("[installer stderr]\nfixture installer stderr"), "{messages}");
        }
    }

    /// Minimal class file carrying `java/util/Collections.sort(List, Comparator)`
    /// and a trailing `invokestatic` on it, enough to exercise the patcher.
    fn legacy_class_with_buggy_sort() -> Vec<u8> {
        let mut bytes = vec![0xCA, 0xFE, 0xBA, 0xBE, 0x00, 0x00, 0x00, 0x34];
        let entries: Vec<(u8, Vec<u8>)> = vec![
            (1, b"java/util/Collections".to_vec()),
            (7, vec![0x00, 0x01]),
            (1, b"sort".to_vec()),
            (1, b"(Ljava/util/List;Ljava/util/Comparator;)V".to_vec()),
            (12, vec![0x00, 0x03, 0x00, 0x04]),
            (10, vec![0x00, 0x02, 0x00, 0x05]),
        ];
        bytes.extend_from_slice(&((entries.len() + 1) as u16).to_be_bytes());
        for (tag, body) in entries {
            bytes.push(tag);
            if tag == 1 {
                bytes.extend_from_slice(&(body.len() as u16).to_be_bytes());
            }
            bytes.extend_from_slice(&body);
        }
        // invokestatic #6 followed by two nops.
        bytes.extend_from_slice(&[0xB8, 0x00, 0x06, 0x00, 0x00]);
        bytes
    }

    fn write_legacy_jar(path: &Path, class: Option<&[u8]>) {
        let file = std::fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file(
            "cpw/mods/fml/relauncher/CoreModManager.class",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        if let Some(class) = class {
            std::io::Write::write_all(&mut zip, class).unwrap();
        }
        zip.start_file("other.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut zip, b"keep").unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn legacy_forge_patch_neutralises_buggy_sort_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let jar_path = dir.path().join("forge-1.7.10-test-universal.jar");
        write_legacy_jar(&jar_path, Some(&legacy_class_with_buggy_sort()));

        assert!(patch_legacy_forge_launcher(&jar_path).unwrap());
        // Already patched: nothing left to change.
        assert!(!patch_legacy_forge_launcher(&jar_path).unwrap());

        let mut archive =
            zip::ZipArchive::new(std::fs::File::open(&jar_path).unwrap()).unwrap();
        let mut class = Vec::new();
        std::io::Read::read_to_end(
            &mut archive
                .by_name("cpw/mods/fml/relauncher/CoreModManager.class")
                .unwrap(),
            &mut class,
        )
        .unwrap();
        assert!(!class.windows(3).any(|w| w == [0xB8, 0x00, 0x06]));
        assert!(class.ends_with(&[0x00, 0x00, 0x00, 0x00, 0x00]));
        let mut other = String::new();
        std::io::Read::read_to_string(&mut archive.by_name("other.txt").unwrap(), &mut other)
            .unwrap();
        assert_eq!(other, "keep");
    }

    #[test]
    fn legacy_forge_patch_ignores_jars_without_the_buggy_class() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("vanilla.jar");
        {
            let file = std::fs::File::create(&missing).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            zip.start_file("a.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(&mut zip, b"x").unwrap();
            zip.finish().unwrap();
        }
        assert!(!patch_legacy_forge_launcher(&missing).unwrap());

        // A present but already-fixed class (no buggy call) is left alone.
        let fixed = dir.path().join("fixed.jar");
        let mut class = legacy_class_with_buggy_sort();
        let len = class.len();
        class[len - 5..].copy_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x00]);
        write_legacy_jar(&fixed, Some(&class));
        assert!(!patch_legacy_forge_launcher(&fixed).unwrap());
    }
}
