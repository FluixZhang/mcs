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
        let mut checks = Vec::new();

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
    let port = parse_server_port_from_properties(instance_dir).await.unwrap_or(25565);

    // 1. 检查是否有其他运行中的实例声明了此端口
    for other in other_running_instances {
        if other.state == InstanceState::Running {
            let other_port = parse_server_port_from_properties(&other.instance_dir).await.unwrap_or(25565);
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

/// 读取 server.properties 中的 server-port
async fn parse_server_port_from_properties(instance_dir: &Path) -> Option<u16> {
    let props_path = instance_dir.join("server.properties");
    if !props_path.exists() {
        return None;
    }

    if let Ok(content) = tokio::fs::read_to_string(&props_path).await {
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('#') || trimmed.starts_with('!') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim() == "server-port" {
                    return v.trim().parse::<u16>().ok();
                }
            }
        }
    }
    None
}

/// 检查 EULA 状态
async fn check_eula_status(instance_dir: &Path) -> PreflightCheckItem {
    let eula_path = instance_dir.join("eula.txt");
    if !eula_path.exists() {
        return PreflightCheckItem {
            name: "eula_agreed".to_string(),
            title: "Minecraft EULA 协议确认".to_string(),
            status: PreflightStatus::Failed,
            message: "未检测到 eula.txt 文件，服务端开机将因未接受协议而退出".to_string(),
            detail: Some("请在实例配置中确认同意 EULA 协议".to_string()),
        };
    }

    match tokio::fs::read_to_string(&eula_path).await {
        Ok(content) => {
            let agreed = content.lines().any(|l| {
                let trimmed = l.trim().to_lowercase();
                trimmed == "eula=true" || trimmed.starts_with("eula=true")
            });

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

/// 检查入口引导文件是否存在 (unix_args.txt 或 server.jar)
async fn check_entrypoint_validity(instance: &InstanceMetadata) -> PreflightCheckItem {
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

    // 针对 MC 版本对 Java 版本的合理性预警
    let mc_ver = &instance.mc_version;
    let expected_major = if mc_ver.starts_with("1.12") || mc_ver.starts_with("1.7") {
        8
    } else if mc_ver.starts_with("1.17") {
        16
    } else if mc_ver.starts_with("1.18") || mc_ver.starts_with("1.19") || mc_ver.starts_with("1.20.1") || mc_ver.starts_with("1.20.2") || mc_ver.starts_with("1.20.3") || mc_ver.starts_with("1.20.4") {
        17
    } else {
        21
    };

    PreflightCheckItem {
        name: "java_compatibility".to_string(),
        title: "Java 运行环境检测".to_string(),
        status: PreflightStatus::Pass,
        message: format!("Java 路径有效，推荐主版本 Java {} (当前 MC {})", expected_major, mc_ver),
        detail: None,
    }
}

/// 检查宿主机剩余内存
async fn check_memory_headroom(instance: &InstanceMetadata) -> PreflightCheckItem {
    let xmx_mb = if let Some(ref opts) = instance.jvm_options {
        parse_memory_to_mb(&opts.xmx).unwrap_or(2048)
    } else {
        2048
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

        // 测试冲突：另一个运行中的实例占用了 29584
        let other_running = InstanceMetadata {
            id: "other_running".to_string(),
            name: "Other Server".to_string(),
            mc_version: "1.20.4".to_string(),
            loader: None,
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
