use crate::fetcher::traits::ArtifactFetcher;
use crate::installer::types::{InstallProgressEvent, InstallerError, LogLevel, ProgressSender};
use crate::modpack::ModLoaderType;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::info;

// Official distribution roots; keep URL construction separate from install orchestration.
const FABRIC_META_BASE_URL: &str = "https://meta.fabricmc.net/v2";
const FABRIC_INSTALLER_VERSION: &str = "1.0.1";
const NEOFORGE_MAVEN_BASE_URL: &str = "https://maven.neoforged.net/releases";
const FORGE_MAVEN_BASE_URL: &str = "https://maven.minecraftforge.net";
const LOADER_INSTALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const MAX_INSTALLER_ERROR_CHARS: usize = 200;
pub struct LoaderLaunchConfig {
    pub jvm_args_suffix: Vec<String>,
    pub loader_type: Option<ModLoaderType>,
    pub loader_version: Option<String>,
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
        let (loader_type, loader_version) = parse_loader_identity(primary_loader_raw);

        // 1. 检查 libraries/ 是否已存在且非空 (如已在 Server Pack 中打包)
        let libraries_dir = staging_dir.join("libraries");
        let has_libraries = libraries_dir.exists() && has_files(&libraries_dir).await;

        if has_libraries {
            log(
                "resolve_loader",
                LogLevel::INFO,
                &format!("Pre-bundled libraries/ directory detected in staging for {:?}.", loader_type),
            );
        } else if let (Some(l_type), Some(l_ver)) = (loader_type, &loader_version) {
            log(
                "resolve_loader",
                LogLevel::INFO,
                &format!("No pre-bundled libraries found. Resolving loader installer for {:?} {}...", l_type, l_ver),
            );

            // 尝试下载并无头执行 Loader Installer
            if l_type == ModLoaderType::Fabric {
                // Fabric 官方支持直接通过 Meta 获得自包含 server launcher jar (无需再跑卡住的外挂下载)
                let fabric_loader_ver = l_ver;
                let fabric_launcher_url = format!(
                    "{FABRIC_META_BASE_URL}/versions/loader/{}/{}/{FABRIC_INSTALLER_VERSION}/server/jar",
                    mc_version, fabric_loader_ver
                );
                let launcher_name = "fabric-server-launch.jar";
                let launcher_path = staging_dir.join(launcher_name);

                log(
                    "resolve_loader",
                    LogLevel::INFO,
                    &format!("Fetching pre-bundled Fabric server launcher from Meta API ({}/{})...", mc_version, fabric_loader_ver),
                );

                let start_t = std::time::Instant::now();
                match fetcher.fetch_artifact(&fabric_launcher_url, None, launcher_name, &launcher_path).await {
                    Ok(_) => {
                        let elapsed = start_t.elapsed().as_secs_f64();
                        let size_bytes = tokio::fs::metadata(&launcher_path).await.map(|m| m.len()).unwrap_or(0);
                        if let Some(ref tx) = progress_tx {
                            let _ = tx.send(InstallProgressEvent {
                                stage: "resolve_loader".into(),
                                resource_name: launcher_name.to_string(),
                                current: 1,
                                total: 1,
                                size_bytes,
                                is_cache_hit: false,
                                elapsed_secs: elapsed,
                                is_done: true,
                                message: None,
                            });
                        }
                        log(
                            "resolve_loader",
                            LogLevel::INFO,
                            &format!("Fabric server launcher ready ({:.2} MB in {:.2}s).", size_bytes as f64 / 1024.0 / 1024.0, elapsed),
                        );
                    }
                    Err(e) => {
                        log("resolve_loader", LogLevel::WARN, &format!("Failed to fetch Fabric server launcher: {}", e));
                    }
                }
            } else {
                let installer_url_opt = match l_type {
                    ModLoaderType::NeoForge => Some(format!(
                        "{NEOFORGE_MAVEN_BASE_URL}/net/neoforged/neoforge/{}/neoforge-{}-installer.jar",
                        l_ver, l_ver
                    )),
                    ModLoaderType::Forge => {
                        let forge_full_ver = if l_ver.starts_with(mc_version) {
                            l_ver.clone()
                        } else {
                            format!("{}-{}", mc_version, l_ver)
                        };
                        Some(format!(
                            "{FORGE_MAVEN_BASE_URL}/net/minecraftforge/forge/{}/forge-{}-installer.jar",
                            forge_full_ver, forge_full_ver
                        ))
                    }
                    _ => None,
                };

            if let Some(installer_url) = installer_url_opt {
                let installer_filename = format!("{}-installer.jar", primary_loader_raw);
                let installer_path = staging_dir.join(&installer_filename);

                log(
                    "resolve_loader",
                    LogLevel::INFO,
                    &format!("Fetching {} from Maven...", installer_filename),
                );

                // No expected digest is available, so this download cannot use the CAS cache.
                let start_t = std::time::Instant::now();
                let dl_res = fetcher
                    .fetch_artifact(&installer_url, None, &installer_filename, &installer_path)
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
                                is_cache_hit: false,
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
                        let run_result = tokio::time::timeout(LOADER_INSTALL_TIMEOUT, cmd.output()).await;
                        match run_result {
                            Ok(Ok(output)) if output.status.success() => {
                                log("resolve_loader", LogLevel::INFO, "Headless loader installation completed successfully. Dependencies generated in libraries/.");
                                let _ = tokio::fs::remove_file(&installer_path).await;
                                let _ = tokio::fs::remove_file(staging_dir.join(format!("{}.log", installer_filename))).await;
                            }
                            Ok(Ok(output)) => {
                                let stderr = String::from_utf8_lossy(&output.stderr);
                                log("resolve_loader", LogLevel::WARN, &format!("Headless loader install warning: exit status {}: {}", output.status, stderr.chars().take(MAX_INSTALLER_ERROR_CHARS).collect::<String>()));
                            }
                            Ok(Err(e)) => {
                                log("resolve_loader", LogLevel::WARN, &format!("Failed to spawn headless loader installer: {}. Falling back to default jar launch.", e));
                            }
                            Err(_) => {
                                log("resolve_loader", LogLevel::WARN, &format!("Headless loader installer timed out after {}s. Skipping headless run and falling back to direct launch.", LOADER_INSTALL_TIMEOUT.as_secs()));
                                let _ = tokio::fs::remove_file(&installer_path).await;
                            }
                        }
                    }
                    Err(e) => {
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

        // 2. 启发式探测生成的启动规约
        let jvm_args_suffix = discover_launch_arguments(staging_dir).await;

        Ok(LoaderLaunchConfig {
            jvm_args_suffix,
            loader_type,
            loader_version,
        })
    }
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

/// 启发式发现最佳启动参数
pub async fn discover_launch_arguments(staging_dir: &Path) -> Vec<String> {
    // 1. 优先检查现代 NeoForge / Forge 生成的 unix_args.txt
    if let Some(args_file) = find_unix_args_file(staging_dir).await {
        if let Ok(rel) = args_file.strip_prefix(staging_dir) {
            info!("Found Modern Forge/NeoForge args file: {:?}", rel);
            return vec![format!("@{}", rel.to_string_lossy()), "nogui".to_string()];
        }
    }

    // 2. 检查 Fabric 启动器
    if staging_dir.join("fabric-server-launch.jar").exists() {
        return vec!["-jar".to_string(), "fabric-server-launch.jar".to_string(), "nogui".to_string()];
    }

    // 3. 检查传统 Forge universal jar
    if let Some(forge_jar) = find_forge_jar(staging_dir).await {
        if let Ok(rel) = forge_jar.strip_prefix(staging_dir) {
            return vec!["-jar".to_string(), rel.to_string_lossy().to_string(), "nogui".to_string()];
        }
    }

    // 4. 检查是否有 neoforge.jar / forge.jar
    if staging_dir.join("neoforge.jar").exists() {
        return vec!["-jar".to_string(), "neoforge.jar".to_string(), "nogui".to_string()];
    }
    if staging_dir.join("forge.jar").exists() {
        return vec!["-jar".to_string(), "forge.jar".to_string(), "nogui".to_string()];
    }

    // 5. 默认 fallback 回原版 server.jar
    vec!["-jar".to_string(), "server.jar".to_string(), "nogui".to_string()]
}

/// 深度查找 libraries/ 下的 unix_args.txt
async fn find_unix_args_file(staging_dir: &Path) -> Option<PathBuf> {
    let libraries_dir = staging_dir.join("libraries");
    if !libraries_dir.exists() {
        return None;
    }

    let mut stack = vec![libraries_dir];
    while let Some(current) = stack.pop() {
        if let Ok(mut read) = tokio::fs::read_dir(&current).await {
            while let Ok(Some(entry)) = read.next_entry().await {
                let path = entry.path();
                if path.is_file() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name == "unix_args.txt" {
                        return Some(path);
                    }
                } else if path.is_dir() {
                    stack.push(path);
                }
            }
        }
    }
    None
}

/// 查找传统的 forge-*-universal.jar 或 forge-*.jar
async fn find_forge_jar(staging_dir: &Path) -> Option<PathBuf> {
    if let Ok(mut read) = tokio::fs::read_dir(staging_dir).await {
        let mut candidates = Vec::new();
        while let Ok(Some(entry)) = read.next_entry().await {
            let path = entry.path();
            if path.is_file() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with("forge-") && name.ends_with(".jar") && !name.contains("installer") {
                    if name.contains("universal") {
                        return Some(path);
                    }
                    candidates.push(path);
                }
            }
        }
        if let Some(first) = candidates.into_iter().next() {
            return Some(first);
        }
    }
    None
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
