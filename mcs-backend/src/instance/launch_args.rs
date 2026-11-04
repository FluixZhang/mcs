use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum JvmOptionsError {
    #[error("Invalid memory format '{0}'. Expected format like '1024M', '2G', '4096M'.")]
    InvalidMemoryFormat(String),

    #[error("Initial heap size (-Xms {xms_mb}MB) cannot exceed maximum heap size (-Xmx {xmx_mb}MB)")]
    XmsExceedsXmx { xms_mb: u32, xmx_mb: u32 },

    #[error("Maximum heap size (-Xmx {0}MB) is below the minimum required threshold of 512MB")]
    XmxTooSmall(u32),

    #[error("Java executable does not exist at '{0}'")]
    JavaNotFound(String),

    #[error("Disallowed JVM flag detected: '{0}'. System security prohibits this flag.")]
    DisallowedFlag(String),
}

/// 用户可配置的实例运行环境与启动参数
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceJvmOptions {
    /// 绑定的 Java 可执行文件路径
    pub java_path: PathBuf,
    /// 初始堆内存大小 (如 "1024M", "2G")
    pub xms: String,
    /// 最大堆内存大小 (如 "4096M", "6G")
    pub xmx: String,
    /// 自定义 JVM Flags (如 "-XX:+UseG1GC", "-Dfile.encoding=UTF-8")
    #[serde(default)]
    pub custom_flags: Vec<String>,
    /// 游戏参数 (如 "nogui")
    #[serde(default)]
    pub game_args: Vec<String>,
    /// 环境变量 (如 TZ=Asia/Shanghai)
    #[serde(default)]
    pub env: HashMap<String, String>,
}

impl Default for InstanceJvmOptions {
    fn default() -> Self {
        Self {
            java_path: PathBuf::from("java"),
            xms: "1024M".to_string(),
            xmx: "2048M".to_string(),
            custom_flags: vec!["-XX:+UseG1GC".to_string()],
            game_args: vec!["nogui".to_string()],
            env: HashMap::new(),
        }
    }
}

impl InstanceJvmOptions {
    /// 校验启动参数的数值合法性与安全边界
    pub fn validate(&self, check_java_exists: bool) -> Result<(), JvmOptionsError> {
        let xms_mb = parse_memory_to_mb(&self.xms)
            .ok_or_else(|| JvmOptionsError::InvalidMemoryFormat(self.xms.clone()))?;
        let xmx_mb = parse_memory_to_mb(&self.xmx)
            .ok_or_else(|| JvmOptionsError::InvalidMemoryFormat(self.xmx.clone()))?;

        if xmx_mb < 512 {
            return Err(JvmOptionsError::XmxTooSmall(xmx_mb));
        }

        if xms_mb > xmx_mb {
            return Err(JvmOptionsError::XmsExceedsXmx { xms_mb, xmx_mb });
        }

        if check_java_exists && !self.java_path.exists() {
            return Err(JvmOptionsError::JavaNotFound(
                self.java_path.display().to_string(),
            ));
        }

        // 安全检查：禁止恶意参数
        for flag in &self.custom_flags {
            let trimmed = flag.trim();
            if trimmed.starts_with("-agentpath") || trimmed.starts_with("-Xrun") {
                return Err(JvmOptionsError::DisallowedFlag(flag.clone()));
            }
        }

        Ok(())
    }

    /// 动态合成最终的完整启动参数列表
    ///
    /// 合成规则 (遵循设计文档 3.1 节规范):
    /// 1. `-Xms{xms}` 与 `-Xmx{xmx}`
    /// 2. `{custom_flags}`
    /// 3. 若检测到只读 `libraries/.../unix_args.txt`，添加 `@{loader_unix_args_path}`
    ///    否则如果指定了核心 jar (如 `server.jar`)，添加 `-jar {target_jar}`
    /// 4. `{game_args}` (如 `nogui`)
    pub fn synthesize_args(
        &self,
        instance_dir: &Path,
        unix_args_rel_path: Option<&Path>,
        target_jar_name: Option<&str>,
    ) -> Vec<String> {
        let mut args = Vec::new();

        // 1. 堆内存参数
        args.push(format!("-Xms{}", self.xms.trim()));
        args.push(format!("-Xmx{}", self.xmx.trim()));

        // 2. 自定义 JVM 标志
        for flag in &self.custom_flags {
            let trimmed = flag.trim();
            if !trimmed.is_empty() {
                args.push(trimmed.to_string());
            }
        }

        // 3. Loader 或核心 Jar
        if let Some(unix_args) = unix_args_rel_path {
            // 验证 unix_args.txt 是否物理存在
            let full_unix_args = instance_dir.join(unix_args);
            if full_unix_args.exists() {
                args.push(format!("@{}", unix_args.display()));
            } else if let Some(jar) = target_jar_name {
                args.push("-jar".to_string());
                args.push(jar.to_string());
            }
        } else if let Some(jar) = target_jar_name {
            args.push("-jar".to_string());
            args.push(jar.to_string());
        }

        // 4. 游戏端参数
        for g_arg in &self.game_args {
            let trimmed = g_arg.trim();
            if !trimmed.is_empty() {
                args.push(trimmed.to_string());
            }
        }

        args
    }

    /// 合成人类可读的单行启动命令预览
    pub fn synthesize_command_preview(
        &self,
        instance_dir: &Path,
        unix_args_rel_path: Option<&Path>,
        target_jar_name: Option<&str>,
    ) -> String {
        let args = self.synthesize_args(instance_dir, unix_args_rel_path, target_jar_name);
        format!("{} {}", self.java_path.display(), args.join(" "))
    }
}

/// 解析类似 "1024M", "2G", "4096m", "8g" 的内存字符串转换为 MB
pub fn parse_memory_to_mb(mem_str: &str) -> Option<u32> {
    let trimmed = mem_str.trim().to_uppercase();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(stripped) = trimmed.strip_suffix('M') {
        stripped.parse::<u32>().ok()
    } else if let Some(stripped) = trimmed.strip_suffix('G') {
        stripped.parse::<u32>().ok().map(|g| g * 1024)
    } else {
        // 纯数字默认按 MB 处理
        trimmed.parse::<u32>().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_parse_memory_to_mb() {
        assert_eq!(parse_memory_to_mb("1024M"), Some(1024));
        assert_eq!(parse_memory_to_mb("2048m"), Some(2048));
        assert_eq!(parse_memory_to_mb("2G"), Some(2048));
        assert_eq!(parse_memory_to_mb("4g"), Some(4096));
        assert_eq!(parse_memory_to_mb("512"), Some(512));
        assert_eq!(parse_memory_to_mb("invalid"), None);
        assert_eq!(parse_memory_to_mb(""), None);
    }

    #[test]
    fn test_validate_jvm_options() {
        let mut opts = InstanceJvmOptions {
            java_path: PathBuf::from("java"),
            xms: "1024M".to_string(),
            xmx: "2048M".to_string(),
            custom_flags: vec!["-XX:+UseG1GC".to_string()],
            game_args: vec!["nogui".to_string()],
            env: HashMap::new(),
        };

        assert!(opts.validate(false).is_ok());

        // xms > xmx 报错
        opts.xms = "4G".to_string();
        opts.xmx = "2G".to_string();
        assert!(matches!(
            opts.validate(false),
            Err(JvmOptionsError::XmsExceedsXmx { .. })
        ));

        // xmx < 512M 报错
        opts.xms = "256M".to_string();
        opts.xmx = "256M".to_string();
        assert!(matches!(
            opts.validate(false),
            Err(JvmOptionsError::XmxTooSmall(256))
        ));

        // 内存格式非法
        opts.xmx = "invalid".to_string();
        assert!(matches!(
            opts.validate(false),
            Err(JvmOptionsError::InvalidMemoryFormat(_))
        ));

        // 包含被禁止的参数
        opts.xms = "1G".to_string();
        opts.xmx = "2G".to_string();
        opts.custom_flags = vec!["-agentpath:/tmp/evil.so".to_string()];
        assert!(matches!(
            opts.validate(false),
            Err(JvmOptionsError::DisallowedFlag(_))
        ));
    }

    #[test]
    fn test_synthesize_args_and_preview() {
        let temp = tempdir().unwrap();
        let inst_dir = temp.path();

        let opts = InstanceJvmOptions {
            java_path: PathBuf::from("/usr/bin/java"),
            xms: "2048M".to_string(),
            xmx: "4096M".to_string(),
            custom_flags: vec![
                "-XX:+UseG1GC".to_string(),
                "-Dfile.encoding=UTF-8".to_string(),
            ],
            game_args: vec!["nogui".to_string()],
            env: HashMap::new(),
        };

        // 场景 1: 原版 server.jar
        let args_vanilla = opts.synthesize_args(inst_dir, None, Some("server.jar"));
        assert_eq!(
            args_vanilla,
            vec![
                "-Xms2048M",
                "-Xmx4096M",
                "-XX:+UseG1GC",
                "-Dfile.encoding=UTF-8",
                "-jar",
                "server.jar",
                "nogui"
            ]
        );

        let preview_vanilla = opts.synthesize_command_preview(inst_dir, None, Some("server.jar"));
        assert_eq!(
            preview_vanilla,
            "/usr/bin/java -Xms2048M -Xmx4096M -XX:+UseG1GC -Dfile.encoding=UTF-8 -jar server.jar nogui"
        );

        // 场景 2: NeoForge / Forge 带 unix_args.txt
        let unix_args_rel = PathBuf::from("libraries/net/neoforged/neoforge/unix_args.txt");
        let full_unix_args = inst_dir.join(&unix_args_rel);
        std::fs::create_dir_all(full_unix_args.parent().unwrap()).unwrap();
        std::fs::write(&full_unix_args, "fake module args").unwrap();

        let args_neoforge = opts.synthesize_args(inst_dir, Some(&unix_args_rel), Some("server.jar"));
        assert_eq!(
            args_neoforge,
            vec![
                "-Xms2048M",
                "-Xmx4096M",
                "-XX:+UseG1GC",
                "-Dfile.encoding=UTF-8",
                "@libraries/net/neoforged/neoforge/unix_args.txt",
                "nogui"
            ]
        );

        let preview_neoforge = opts.synthesize_command_preview(inst_dir, Some(&unix_args_rel), Some("server.jar"));
        assert!(preview_neoforge.contains("@libraries/net/neoforged/neoforge/unix_args.txt"));
    }
}
