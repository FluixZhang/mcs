use serde::{Deserialize, Serialize};
use std::net::TcpListener;
use std::path::Path;
use tracing::debug;

use crate::instance::launch_args::parse_memory_to_mb;
use crate::instance::types::{InstanceMetadata, InstanceState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreflightStatus {
    Pass,
    Warning,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightCheckItem {
    pub name: String,
    pub title: String,
    pub status: PreflightStatus,
    pub message: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightReport {
    pub passed: bool,
    pub instance_id: String,
    pub checks: Vec<PreflightCheckItem>,
}

pub struct PreflightChecker;

impl PreflightChecker {
    /// 对指定实例执行完整的预飞自检
    pub async fn check(
        instance: &InstanceMetadata,
        other_running_instances: &[InstanceMetadata],
    ) -> PreflightReport {
        match tokio::time::timeout(std::time::Duration::from_secs(10),
            Self::check_inner(instance, other_running_instances)).await {
            Ok(report) => report,
            Err(_) => PreflightReport {
                passed: false, instance_id: instance.id.clone(),
                checks: vec![PreflightCheckItem {
                    name: "preflight_timeout".into(), title: "预飞检查超时".into(),
                    status: PreflightStatus::Failed,
                    message: "预飞检查超过总时间限制".into(), detail: None,
                }],
            },
        }
    }

    async fn check_inner(
        instance: &InstanceMetadata, other_running_instances: &[InstanceMetadata],
    ) -> PreflightReport {
        let mut checks = Vec::new();

        let configuration = validate_properties(instance).await;
        checks.push(PreflightCheckItem {
            name: "properties_validation".into(), title: "服务配置校验".into(),
            status: if configuration.is_ok() { PreflightStatus::Pass } else { PreflightStatus::Failed },
            message: configuration.err().unwrap_or_else(|| "世界名称固定为 world，已知配置字段类型和范围校验通过".into()),
            detail: None,
        });
        // 1. 端口可用性与冲突检测 (server-port 与 rcon.port)
        checks.push(check_port_availability(&instance.instance_dir, other_running_instances).await);

        // 2. EULA 协议同意检测 (eula.txt)
        checks.push(check_eula_status(&instance.instance_dir).await);

        // 3. 核心启动入口可达性校验 (unix_args.txt 或 server.jar)
        checks.push(check_entrypoint_validity(instance).await);

        // 4. Java 运行环境有效性与主版本兼容性
        checks.push(check_java_environment(instance).await);

        // 5. 宿主机可用物理内存余量检测 (-Xmx vs Free Memory)
        checks.push(check_memory_headroom(instance).await);

        let passed = checks.iter().all(|c| c.status != PreflightStatus::Failed);

        debug!(
            "Preflight inspection for instance '{}' ({}): passed={}, checks={}",
            instance.name,
            instance.id,
            passed,
            checks.len()
        );

        PreflightReport {
            passed,
            instance_id: instance.id.clone(),
            checks,
        }
    }
}

/// 检查端口可用性
async fn check_port_availability(
    instance_dir: &Path,
    other_running_instances: &[InstanceMetadata],
) -> PreflightCheckItem {
    let port = match parse_server_port_from_properties(instance_dir).await {
        Ok(port) => port.unwrap_or(25565), Err(error) => return unsafe_properties(error),
    };

    // 1. 检查是否有其他运行中的实例声明了此端口
    for other in other_running_instances {
        if other.state == InstanceState::Running {
            let other_port = match parse_server_port_from_properties(&other.instance_dir).await {
                Ok(port) => port.unwrap_or(25565), Err(error) => return unsafe_properties(error),
            };
            if other_port == port {
                return PreflightCheckItem {
                    name: "port_availability".to_string(),
                    title: "端口占用冲突".to_string(),
                    status: PreflightStatus::Failed,
                    message: format!("端口 {} 已被正在运行的实例 '{}' ({}) 占用", port, other.name, other.id),
                    detail: Some(format!("请在配置管理中修改 server-port 或停止冲突实例 {}", other.id)),
                };
            }
        }
    }

    // 2. 尝试本地 TCP bind 测试端口是否被外部进程占用
    match TcpListener::bind(("0.0.0.0", port)) {
        Ok(listener) => {
            drop(listener);
            PreflightCheckItem {
                name: "port_availability".to_string(),
                title: "服务器端口探测".to_string(),
                status: PreflightStatus::Pass,
                message: format!("服务器主端口 {} 探测正常且未被占用", port),
                detail: None,
            }
        }
        Err(e) => PreflightCheckItem {
            name: "port_availability".to_string(),
            title: "服务器端口探测".to_string(),
            status: PreflightStatus::Failed,
            message: format!("端口 {} 绑定失败，已被系统其他外部进程占用 ({})", port, e),
            detail: Some("请排查宿主机监听进程或在 server.properties 中更换端口".to_string()),
        },
    }
}

/// Also enforced by the actual spawn path; a preflight report alone is not authorization to launch.
pub(crate) async fn validate_properties(instance: &InstanceMetadata) -> Result<(), String> {
    match read_config(&instance.instance_dir, "server.properties").await {
        Ok(content) => crate::properties_validation::validate(&content, &instance.mc_version),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("无法安全读取 server.properties：{error}")),
    }
}

const CONFIG_LIMIT: u64 = 64 * 1024;

async fn read_config(instance_dir: &Path, name: &'static str) -> std::io::Result<String> {
    let directory = instance_dir.to_owned();
    let work = tokio::task::spawn_blocking(move || {
        let limit = if name == "server.properties" { crate::properties_validation::MAX_BYTES as u64 } else { CONFIG_LIMIT };
        use super::manager::{open_directory_nofollow, open_relative, require_single_link_regular};
        let dir = open_directory_nofollow(&directory)?;
        let mut file = open_relative(&dir, std::ffi::OsStr::new(name), libc::O_RDONLY)?;
        require_single_link_regular(&file)?;
        use std::os::unix::fs::MetadataExt;
        if file.metadata()?.dev() != dir.metadata()?.dev() { return Err(std::io::Error::other("配置文件跨越文件系统边界")); }
        let (bytes, _) = crate::instance_files::read_stable_limit(&mut file, limit, "配置文件超过大小限制")
            .map_err(|error| std::io::Error::other(error.1))?;
        String::from_utf8(bytes).map_err(|_| std::io::Error::other("Configuration is not UTF-8"))
    });
    tokio::time::timeout(std::time::Duration::from_secs(1), work).await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "Configuration read timed out"))?
        .map_err(std::io::Error::other)?
}

fn unsafe_properties(error: std::io::Error) -> PreflightCheckItem {
    PreflightCheckItem {
        name: "port_availability".into(), title: "服务器配置读取".into(),
        status: PreflightStatus::Failed,
        message: format!("无法安全读取 server.properties: {error}"), detail: None,
    }
}

/// 读取 server.properties 中的 server-port
async fn parse_server_port_from_properties(instance_dir: &Path) -> std::io::Result<Option<u16>> {
    let content = match read_config(instance_dir, "server.properties").await {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let parsed = crate::properties_validation::parse(&content).map_err(std::io::Error::other)?;
    parsed.get("server-port").map(|value| value.parse::<u16>().map_err(|_| std::io::Error::other("server-port 必须是有效端口整数"))).transpose()
}

/// 检查 EULA 状态
async fn check_eula_status(instance_dir: &Path) -> PreflightCheckItem {
    match read_config(instance_dir, "eula.txt").await {
        Ok(content) => {
            // Java properties use the last assignment; never accept trueevil.
            let agreed = content.lines().filter_map(|line| {
                let line = line.trim();
                if line.starts_with(['#', '!']) { return None; }
                let (key, value) = line.split_once('=')?;
                (key.trim() == "eula").then(|| value.trim() == "true")
            }).next_back().unwrap_or(false);

            if agreed {
                PreflightCheckItem {
                    name: "eula_agreed".to_string(),
                    title: "Minecraft EULA 协议确认".to_string(),
                    status: PreflightStatus::Pass,
                    message: "EULA 协议已确认同意 (eula=true)".to_string(),
                    detail: None,
                }
            } else {
                PreflightCheckItem {
                    name: "eula_agreed".to_string(),
                    title: "Minecraft EULA 协议确认".to_string(),
                    status: PreflightStatus::Failed,
                    message: "EULA 尚未同意 (eula!=true)，首次启动会强制退出".to_string(),
                    detail: Some("请将 eula.txt 改为 eula=true".to_string()),
                }
            }
        }
        Err(e) => PreflightCheckItem {
            name: "eula_agreed".to_string(),
            title: "Minecraft EULA 协议确认".to_string(),
            status: PreflightStatus::Failed,
            message: format!("无法读取 eula.txt 文件: {}", e),
            detail: None,
        },
    }
}

// Validate the exact explicit JVM entry, not an unrelated server.jar elsewhere.
// Paths are interpreted relative to LaunchSpec.working_dir, just as Java does.
fn explicit_entrypoint_validity(instance: &InstanceMetadata) -> Option<bool> {
    let args = &instance.launch_spec.jvm_args;
    let mut entries = Vec::new();
    let mut index = 0;
    while index < args.len() {
        if args[index] == "-jar" {
            let Some(path) = args.get(index + 1) else { return Some(false); };
            entries.push(path.as_str());
            break; // subsequent arguments belong to the application, not the JVM
        }
        if let Some(path) = args[index].strip_prefix('@') { entries.push(path); }
        index += 1;
    }
    if entries.is_empty() { return None; }
    let Ok(root) = instance.instance_dir.canonicalize() else { return Some(false); };
    let Ok(working) = instance.launch_spec.working_dir.canonicalize() else { return Some(false); };
    if !working.starts_with(&root) { return Some(false); }
    Some(entries.into_iter().all(|entry| {
        let path = Path::new(entry);
        if path.as_os_str().is_empty() || path.is_absolute()
            || path.components().any(|part| !matches!(part, std::path::Component::Normal(_))) {
            return false;
        }
        working.join(path).canonicalize().is_ok_and(|resolved| {
            resolved.starts_with(&root) && resolved.is_file()
        })
    }))
}

/// 检查入口引导文件是否存在 (unix_args.txt 或 server.jar)
async fn check_entrypoint_validity(instance: &InstanceMetadata) -> PreflightCheckItem {
    if let Some(valid) = explicit_entrypoint_validity(instance) {
        return PreflightCheckItem {
            name: "entrypoint_exists".into(), title: "服务端引导入口检测".into(),
            status: if valid { PreflightStatus::Pass } else { PreflightStatus::Failed },
            message: if valid { "显式 JVM 引导文件就绪" } else { "显式 JVM 引导文件缺失或不在实例目录内" }.into(),
            detail: None,
        };
    }
    let inst_dir = &instance.instance_dir;

    // 检查是否存在 loader unix_args.txt
    let has_unix_args = if inst_dir.join("libraries").exists() {
        // 递归检查
        find_any_unix_args(&inst_dir.join("libraries")).await
    } else {
        false
    };

    let has_server_jar = inst_dir.join("server.jar").exists()
        || inst_dir.join("paper.jar").exists()
        || inst_dir.join("fabric-server-launch.jar").exists();

    if has_unix_args {
        PreflightCheckItem {
            name: "entrypoint_exists".to_string(),
            title: "服务端引导入口检测".to_string(),
            status: PreflightStatus::Pass,
            message: "检测到 Loader 引导依赖与 unix_args.txt 规范就绪".to_string(),
            detail: None,
        }
    } else if has_server_jar {
        PreflightCheckItem {
            name: "entrypoint_exists".to_string(),
            title: "服务端引导入口检测".to_string(),
            status: PreflightStatus::Pass,
            message: "检测到可执行核心 JAR (server.jar / paper.jar) 就绪".to_string(),
            detail: None,
        }
    } else {
        PreflightCheckItem {
            name: "entrypoint_exists".to_string(),
            title: "服务端引导入口检测".to_string(),
            status: PreflightStatus::Failed,
            message: "未在实例工作目录中找到有效的引导文件 (server.jar 或 libraries/.../unix_args.txt)".to_string(),
            detail: Some("请检查安装流水线是否完整交付，或在文件管理中确认文件结构".to_string()),
        }
    }
}

async fn find_any_unix_args(dir: &Path) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        if let Ok(mut read) = tokio::fs::read_dir(&current).await {
            while let Ok(Some(entry)) = read.next_entry().await {
                let p = entry.path();
                if p.is_file() && entry.file_name() == "unix_args.txt" {
                    return true;
                } else if p.is_dir() {
                    stack.push(p);
                }
            }
        }
    }
    false
}

/// 检查 Java 环境有效性与版本要求
async fn check_java_environment(instance: &InstanceMetadata) -> PreflightCheckItem {
    let java_path = &instance.launch_spec.java_path;
    if !java_path.exists() {
        return PreflightCheckItem {
            name: "java_compatibility".to_string(),
            title: "Java 运行环境检测".to_string(),
            status: PreflightStatus::Failed,
            message: format!("配置的 Java 可执行程序不存在: {:?}", java_path),
            detail: Some("请在概览面板中切换至系统有效安装的 Java 路径".to_string()),
        };
    }

    use crate::jvm::{DefaultJvmRuleEngine, JvmRuleEngine};
    let mc_ver = &instance.mc_version;
    let expected_major = match DefaultJvmRuleEngine::new()
        .resolve_requirement(mc_ver, instance.loader) {
        Ok(requirement) => requirement.recommended_major,
        Err(error) => return PreflightCheckItem {
            name: "java_compatibility".into(), title: "Java 运行环境检测".into(),
            status: PreflightStatus::Warning,
            message: format!("Java 路径有效，但无法推断 MC 版本的 Java 要求: {error}"),
            detail: None,
        },
    };
    // 报告实例实际使用的 JVM 主版本，而不仅仅是推荐值：两者可能不同
    // （例如某 MC 版本推荐 21，但实际配置的 java 是 25）。探测失败时不臆造版本，
    // 回退为仅推荐值的措辞。
    let message = match probe_java_major(java_path).await {
        Some(actual_major) => format!(
            "Java 路径有效，实际运行时 Java {}（该 MC 版本推荐 Java {}）",
            actual_major, expected_major
        ),
        None => format!("Java 路径有效，推荐主版本 Java {} (当前 MC {})", expected_major, mc_ver),
    };
    PreflightCheckItem {
        name: "java_compatibility".to_string(),
        title: "Java 运行环境检测".to_string(),
        status: PreflightStatus::Pass,
        message,
        detail: None,
    }
}

/// 探测实例实际将运行的 Java 主版本（执行 `java -version`）。任何失败
/// （二进制无效、超时、输出无法解析）都返回 `None`，由调用方回退到推荐值，
/// 绝不臆造版本号。
async fn probe_java_major(java_path: &Path) -> Option<u32> {
    use crate::jvm::{JvmProbe, SystemProcessProbe};
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        SystemProcessProbe::new().probe(java_path),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .map(|runtime| runtime.major_version)
}

fn explicit_max_heap_mb(args: &[String]) -> Option<u32> {
    let value = args.iter().take_while(|arg| arg.as_str() != "-jar")
        .filter_map(|arg| arg.strip_prefix("-Xmx")).last()?;
    // Keep the existing memory syntax, but avoid overflowing on untrusted G values.
    let upper = value.trim().to_ascii_uppercase();
    if let Some(gib) = upper.strip_suffix('G') {
        gib.parse::<u32>().ok()?.checked_mul(1024)
    } else {
        parse_memory_to_mb(value)
    }
}

/// 检查宿主机剩余内存
async fn check_memory_headroom(instance: &InstanceMetadata) -> PreflightCheckItem {
    let xmx_mb = if let Some(ref opts) = instance.jvm_options {
        parse_memory_to_mb(&opts.xmx).unwrap_or(2048)
    } else {
        explicit_max_heap_mb(&instance.launch_spec.jvm_args).unwrap_or(2048)
    };

    let available_mb = get_host_available_memory_mb().await.unwrap_or(4096);

    if available_mb < (xmx_mb as u64) {
        PreflightCheckItem {
            name: "memory_headroom".to_string(),
            title: "宿主机内存余量巡检".to_string(),
            status: PreflightStatus::Warning,
            message: format!(
                "宿主机当前可用物理内存 ({} MB) 低于实例最大堆内存配额 (-Xmx {} MB)",
                available_mb, xmx_mb
            ),
            detail: Some("实例高负载时可能触发系统 OOM Killer，建议适当调小 -Xmx 或释放宿主机内存".to_string()),
        }
    } else {
        PreflightCheckItem {
            name: "memory_headroom".to_string(),
            title: "宿主机内存余量巡检".to_string(),
            status: PreflightStatus::Pass,
            message: format!(
                "宿主机可用物理内存充足 (剩余: {} MB, 实例配额: {} MB)",
                available_mb, xmx_mb
            ),
            detail: None,
        }
    }
}

/// 读取 Linux /proc/meminfo 中的 MemAvailable (以 MB 为单位)
async fn get_host_available_memory_mb() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(content) = tokio::fs::read_to_string("/proc/meminfo").await {
            for line in content.lines() {
                if line.starts_with("MemAvailable:") {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    if parts.len() >= 2 {
                        if let Ok(kb) = parts[1].parse::<u64>() {
                            return Some(kb / 1024);
                        }
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::types::LaunchSpec;
    use crate::modpack::ModLoaderType;
    use std::collections::HashMap;

    use tempfile::tempdir;

    #[tokio::test]
    async fn explicit_launch_heap_and_mc_120_java_recommendation() {
        let game = tempdir().unwrap();
        let java = game.path().join("java");
        std::fs::write(&java, "not executed by preflight").unwrap();
        let mut instance = InstanceMetadata {
            id: "explicit".into(), name: "explicit".into(), mc_version: "1.20".into(),
            loader: None, loader_version: None, instance_dir: game.path().into(),
            launch_spec: LaunchSpec {
                java_path: java, working_dir: game.path().into(),
                jvm_args: vec!["-Xms512M".into(), "-Xmx1024M".into(), "-jar".into(), "forge.jar".into(), "nogui".into()],
                env: HashMap::new(),
            },
            jvm_options: None, state: InstanceState::Stopped, pid: None,
            modpack_info: None, created_at: String::new(), updated_at: String::new(),
        };
        assert_eq!(explicit_max_heap_mb(&instance.launch_spec.jvm_args), Some(1024));
        assert!(check_memory_headroom(&instance).await.message.contains("1024 MB"));
        let java = check_java_environment(&instance).await;
        assert_eq!(java.status, PreflightStatus::Pass);
        // The fake java file is not executable, so the probe fails and the
        // check must fall back to the recommendation-only wording (no invented
        // actual runtime version).
        assert!(java.message.contains("推荐主版本 Java 17"), "{}", java.message);
        assert!(!java.message.contains("实际运行时"), "{}", java.message);
        for (args, expected) in [
            (vec!["-Xmx1G", "-Xmx3G"], Some(3072)),
            (vec!["-Xmx512m", "-jar", "server.jar", "-Xmx9G"], Some(512)),
            (vec!["-Xmxinvalid"], None),
            (vec!["-Xmx4294967295G"], None),
            (vec!["-Xms512M"], None),
        ] {
            instance.launch_spec.jvm_args = args.into_iter().map(String::from).collect();
            assert_eq!(explicit_max_heap_mb(&instance.launch_spec.jvm_args), expected);
            if expected.is_none() {
                assert!(check_memory_headroom(&instance).await.message.contains("2048 MB"));
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn java_environment_reports_actual_probed_major() {
        use std::os::unix::fs::PermissionsExt;
        let game = tempdir().unwrap();
        let java = game.path().join("java");
        // A real executable that reports a JVM different from the recommendation
        // for MC 1.20 (Java 17). The check must report BOTH facts.
        std::fs::write(
            &java,
            "#!/bin/sh\necho 'openjdk version \"25.0.1\" 2025-10-21' >&2\n",
        )
        .unwrap();
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();
        let instance = InstanceMetadata {
            id: "probe".into(), name: "probe".into(), mc_version: "1.20".into(),
            loader: None, loader_version: None, instance_dir: game.path().into(),
            launch_spec: LaunchSpec {
                java_path: java, working_dir: game.path().into(),
                jvm_args: vec!["-jar".into(), "server.jar".into()],
                env: HashMap::new(),
            },
            jvm_options: None, state: InstanceState::Stopped, pid: None,
            modpack_info: None, created_at: String::new(), updated_at: String::new(),
        };
        let java_check = check_java_environment(&instance).await;
        assert_eq!(java_check.status, PreflightStatus::Pass);
        assert!(java_check.message.contains("实际运行时 Java 25"), "{}", java_check.message);
        assert!(java_check.message.contains("推荐 Java 17"), "{}", java_check.message);
    }

    #[tokio::test]
    async fn java_environment_falls_back_when_probe_fails() {
        let game = tempdir().unwrap();
        let java = game.path().join("java");
        // Not an executable JVM: the probe must fail and never fabricate a version.
        std::fs::write(&java, "not a jvm").unwrap();
        let instance = InstanceMetadata {
            id: "noprobe".into(), name: "noprobe".into(), mc_version: "1.20".into(),
            loader: None, loader_version: None, instance_dir: game.path().into(),
            launch_spec: LaunchSpec {
                java_path: java, working_dir: game.path().into(),
                jvm_args: vec!["-jar".into(), "server.jar".into()],
                env: HashMap::new(),
            },
            jvm_options: None, state: InstanceState::Stopped, pid: None,
            modpack_info: None, created_at: String::new(), updated_at: String::new(),
        };
        let java_check = check_java_environment(&instance).await;
        assert_eq!(java_check.status, PreflightStatus::Pass);
        assert!(java_check.message.contains("推荐主版本 Java 17"), "{}", java_check.message);
        assert!(!java_check.message.contains("实际运行时"), "{}", java_check.message);
    }

    #[tokio::test]
    async fn unsafe_configuration_files_fail_closed_without_hanging() {
        use std::os::unix::{ffi::OsStrExt, fs::symlink};
        let game = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let external = outside.path().join("config");
        std::fs::write(&external, "eula=true\nserver-port=25565\n").unwrap();
        for name in ["eula.txt", "server.properties"] {
            let path = game.path().join(name);
            symlink(&external, &path).unwrap();
            assert!(read_config(game.path(), name).await.is_err());
            std::fs::remove_file(&path).unwrap();
            std::fs::hard_link(&external, &path).unwrap();
            assert!(read_config(game.path(), name).await.is_err());
            std::fs::remove_file(&path).unwrap();
            let fifo = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
            // Check the actual matching preflight item; the other missing config
            // retains its ordinary default behavior.
            tokio::time::timeout(std::time::Duration::from_millis(500), async {
                assert!(read_config(game.path(), name).await.is_err());
                if name == "eula.txt" {
                    assert_eq!(check_eula_status(game.path()).await.status, PreflightStatus::Failed);
                } else {
                    assert_eq!(check_port_availability(game.path(), &[]).await.status, PreflightStatus::Failed);
                }
            }).await.expect("FIFO must not block open/read");
            std::fs::remove_file(&path).unwrap();
            let file = std::fs::File::create(&path).unwrap();
            let limit = if name == "server.properties" { crate::properties_validation::MAX_BYTES as u64 } else { CONFIG_LIMIT };
            file.set_len(limit + 1).unwrap();
            assert!(read_config(game.path(), name).await.is_err());
            if name == "eula.txt" {
                assert_eq!(check_eula_status(game.path()).await.status, PreflightStatus::Failed);
            } else {
                assert_eq!(check_port_availability(game.path(), &[]).await.status, PreflightStatus::Failed);
            }
            std::fs::remove_file(&path).unwrap();
        }
        assert_eq!(std::fs::read_to_string(external).unwrap(), "eula=true\nserver-port=25565\n");
    }

    #[tokio::test]
    async fn eula_requires_an_exact_true_value_and_respects_last_assignment() {
        let temp = tempdir().unwrap();
        for (content, pass) in [
            ("eula=trueevil", false), ("# eula=true", false),
            ("eula=true\neula=false", false), ("not-eula=true", false),
            ("eula=TRUE", false), ("eula=true # comment", false),
            (" eula = true \n", true), ("eula=false\neula=true", true),
        ] {
            std::fs::write(temp.path().join("eula.txt"), content).unwrap();
            assert_eq!(check_eula_status(temp.path()).await.status == PreflightStatus::Pass, pass, "{content}");
        }
    }

    #[tokio::test]
    async fn test_preflight_checks_pass_and_failure() {
        let temp = tempdir().unwrap();
        let inst_dir = temp.path().join("preflight_inst");
        tokio::fs::create_dir_all(&inst_dir).await.unwrap();

        let fake_java = temp.path().join("bin/java");
        tokio::fs::create_dir_all(fake_java.parent().unwrap()).await.unwrap();
        tokio::fs::write(&fake_java, b"mock java").await.unwrap();

        let instance = InstanceMetadata {
            id: "pf_test".to_string(),
            name: "Preflight Test Server".to_string(),
            mc_version: "1.20.4".to_string(),
            loader: Some(ModLoaderType::NeoForge),
            loader_version: None,
            instance_dir: inst_dir.clone(),
            launch_spec: LaunchSpec {
                working_dir: inst_dir.clone(),
                java_path: fake_java.clone(),
                jvm_args: vec![],
                env: HashMap::new(),
            },
            jvm_options: None,
            state: InstanceState::Stopped,
            pid: None,
            modpack_info: None,
            created_at: "2026-11-05".to_string(),
            updated_at: "2026-11-05".to_string(),
        };

        // 初始状态：未写 eula，未就绪 server.jar，预期 failed
        let report_1 = PreflightChecker::check(&instance, &[]).await;
        assert!(!report_1.passed);
        assert!(report_1.checks.iter().any(|c| c.name == "eula_agreed" && c.status == PreflightStatus::Failed));
        assert!(report_1.checks.iter().any(|c| c.name == "entrypoint_exists" && c.status == PreflightStatus::Failed));

        // 修复 1: 写入 eula.txt
        tokio::fs::write(inst_dir.join("eula.txt"), "eula=true\n").await.unwrap();

        // 修复 2: 放置 NeoForge libraries/.../unix_args.txt
        let neoforge_args = inst_dir.join("libraries/net/neoforged/neoforge/20.4.80/unix_args.txt");
        tokio::fs::create_dir_all(neoforge_args.parent().unwrap()).await.unwrap();
        tokio::fs::write(&neoforge_args, "-cp mock.jar Main").await.unwrap();

        // 修复 3: 写入 server.properties (选用一个极高空闲端口以防测试机冲突)
        tokio::fs::write(inst_dir.join("server.properties"), "server-port=29584\n").await.unwrap();

        let report_2 = PreflightChecker::check(&instance, &[]).await;
        assert!(report_2.passed, "After placing unix_args.txt, eula=true and valid port, preflight must pass");
        assert!(report_2.checks.iter().any(|c| c.name == "entrypoint_exists" && c.status == PreflightStatus::Pass));
        assert!(report_2.checks.iter().any(|c| c.name == "eula_agreed" && c.status == PreflightStatus::Pass));
        assert!(report_2.checks.iter().any(|c| c.name == "port_availability" && c.status == PreflightStatus::Pass));

        // Explicit Forge jar / argument-file entries override legacy auto-detection.
        let mut explicit = instance.clone();
        let forge = "forge-1.12.2-14.23.5.2860.jar";
        std::fs::write(inst_dir.join(forge), "jar").unwrap();
        explicit.launch_spec.jvm_args = vec!["-Xms1G".into(), "-Xmx2G".into(), "-jar".into(), forge.into(), "nogui".into()];
        assert_eq!(check_entrypoint_validity(&explicit).await.status, PreflightStatus::Pass);
        explicit.launch_spec.jvm_args = vec!["@libraries/net/neoforged/neoforge/20.4.80/unix_args.txt".into(), "nogui".into()];
        assert_eq!(check_entrypoint_validity(&explicit).await.status, PreflightStatus::Pass);
        for entry in ["missing.jar", "../outside.jar", "/etc/passwd"] {
            explicit.launch_spec.jvm_args = vec!["-jar".into(), entry.into()];
            assert_eq!(check_entrypoint_validity(&explicit).await.status, PreflightStatus::Failed);
            explicit.launch_spec.jvm_args = vec![format!("@{entry}")];
            assert_eq!(check_entrypoint_validity(&explicit).await.status, PreflightStatus::Failed);
        }
        std::os::unix::fs::symlink(&fake_java, inst_dir.join("escape.jar")).unwrap();
        explicit.launch_spec.jvm_args = vec!["-jar".into(), "escape.jar".into()];
        assert_eq!(check_entrypoint_validity(&explicit).await.status, PreflightStatus::Failed);
        explicit.launch_spec.jvm_args = vec!["-jar".into()];
        assert_eq!(check_entrypoint_validity(&explicit).await.status, PreflightStatus::Failed);

        // 测试冲突：另一个运行中的实例占用了 29584
        let other_running = InstanceMetadata {
            id: "other_running".to_string(),
            name: "Other Server".to_string(),
            mc_version: "1.20.4".to_string(),
            loader: None,
            loader_version: None,
            instance_dir: inst_dir.clone(), // 相同目录或相同 port 配置
            launch_spec: instance.launch_spec.clone(),
            jvm_options: None,
            state: InstanceState::Running,
            pid: Some(8888),
            modpack_info: None,
            created_at: "2026-11-05".to_string(),
            updated_at: "2026-11-05".to_string(),
        };

        let report_conflict = PreflightChecker::check(&instance, &[other_running]).await;
        assert!(!report_conflict.passed);
        assert!(report_conflict.checks.iter().any(|c| c.name == "port_availability" && c.status == PreflightStatus::Failed));
    }
}
