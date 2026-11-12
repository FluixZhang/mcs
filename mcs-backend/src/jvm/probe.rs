use crate::jvm::traits::JvmProbe;
use crate::jvm::types::*;
use async_trait::async_trait;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;

/// 从 java -version 的文本输出中解析出详细元信息
pub fn parse_version_output(output: &str, java_path: &Path) -> Result<JvmRuntime, JvmError> {
    let lower = output.to_lowercase();

    // 1. 提取版本号（通常在第一行引号内，形如 version "17.0.10" 或 "1.8.0_391"）
    let full_version = extract_quoted_version(output).ok_or_else(|| {
        JvmError::UnrecognizedVersionString(format!(
            "Could not find quoted version string in output: {:?}",
            output
        ))
    })?;

    // 2. 解析主版本 major_version
    let major_version = parse_major_version(&full_version).ok_or_else(|| {
        JvmError::UnrecognizedVersionString(format!(
            "Could not determine major version from: '{}'",
            full_version
        ))
    })?;

    // 3. 识别厂商 Vendor
    let vendor = if lower.contains("temurin") || lower.contains("adoptium") || lower.contains("adoptopenjdk") {
        JvmVendor::EclipseAdoptium
    } else if lower.contains("graalvm") {
        JvmVendor::GraalVm
    } else if lower.contains("zulu") {
        JvmVendor::Zulu
    } else if lower.contains("microsoft") {
        JvmVendor::Microsoft
    } else if lower.contains("openjdk") {
        JvmVendor::OpenJdk
    } else if lower.contains("oracle") || lower.contains("java(tm)") {
        JvmVendor::Oracle
    } else {
        JvmVendor::Unknown
    };

    // 4. 识别架构
    let architecture = if lower.contains("64-bit") || lower.contains("x86_64") || lower.contains("amd64") {
        "x86_64".to_string()
    } else if lower.contains("aarch64") || lower.contains("arm64") {
        "aarch64".to_string()
    } else {
        std::env::consts::ARCH.to_string()
    };

    // 5. 推断 home_path 与 is_jdk
    let canonical_java = java_path.canonicalize().unwrap_or_else(|_| java_path.to_path_buf());
    let bin_dir = canonical_java.parent().unwrap_or(Path::new("/"));
    let home_path = bin_dir.parent().unwrap_or(Path::new("/")).to_path_buf();
    
    // 检查 bin/javac 是否存在
    let javac_path = bin_dir.join(if cfg!(windows) { "javac.exe" } else { "javac" });
    let is_jdk = javac_path.exists() || lower.contains("jdk");

    let display_name = format!("{} {} ({})", vendor, full_version, architecture);
    let id = format!(
        "{}-{}-{}",
        vendor_slug(vendor),
        major_version,
        architecture
    );

    Ok(JvmRuntime {
        id,
        display_name,
        source: JvmSource::System,
        java_path: canonical_java,
        home_path,
        major_version,
        full_version,
        vendor,
        architecture,
        is_jdk,
        detected_at: chrono_like_now(),
    })
}

fn vendor_slug(vendor: JvmVendor) -> &'static str {
    match vendor {
        JvmVendor::EclipseAdoptium => "temurin",
        JvmVendor::Oracle => "oracle",
        JvmVendor::OpenJdk => "openjdk",
        JvmVendor::GraalVm => "graalvm",
        JvmVendor::Microsoft => "microsoft",
        JvmVendor::Zulu => "zulu",
        JvmVendor::Unknown => "java",
    }
}

fn extract_quoted_version(output: &str) -> Option<String> {
    for line in output.lines() {
        if let Some(start) = line.find('"') {
            if let Some(end) = line[start + 1..].find('"') {
                return Some(line[start + 1..start + 1 + end].trim().to_string());
            }
        }
    }
    None
}

fn parse_major_version(full_version: &str) -> Option<u32> {
    let clean = full_version.trim();
    if clean.starts_with("1.") {
        // 经典 Java 8: "1.8.0_391" -> 取 "8"
        let parts: Vec<&str> = clean.split('.').collect();
        if parts.len() > 1 {
            return parts[1].parse().ok();
        }
    } else {
        // 现代 Java: "17.0.10" 或 "21.0.3+9" -> 取 "17" 或 "21"
        let main_part = clean.split(|c| c == '.' || c == '+' || c == '-').next()?;
        return main_part.parse().ok();
    }
    None
}

fn chrono_like_now() -> String {
    // 简单生成可读时间戳
    let now = std::time::SystemTime::now();
    let duration = now.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("timestamp:{}", duration.as_secs())
}

/// 生产环境真实进程探针 (执行 java -version)
#[derive(Debug, Default, Clone)]
pub struct SystemProcessProbe;

impl SystemProcessProbe {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl JvmProbe for SystemProcessProbe {
    async fn probe(&self, java_bin: &Path) -> Result<JvmRuntime, JvmError> {
        if !java_bin.exists() {
            return Err(JvmError::NotFound(format!("File does not exist: {:?}", java_bin)));
        }

        let output = tokio::time::timeout(std::time::Duration::from_secs(5), tokio::process::Command::new(java_bin)
            .env_clear()
            .kill_on_drop(true)
            .arg("-Xmx64M")
            .arg("-version")
            .output()).await
            .map_err(|_| JvmError::ProbeFailed { path: java_bin.to_path_buf(), message: "Java version probe exceeded 5 seconds".into() })?
            .map_err(|e| JvmError::ProbeFailed { path: java_bin.to_path_buf(), message: e.to_string() })?;

        // java -version 很多实现输出在 stderr 上
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = format!("{}\n{}", stdout, stderr);

        if !output.status.success() {
            return Err(JvmError::ProbeFailed {
                path: java_bin.to_path_buf(),
                message: format!("Process exited with: {:?}", output.status),
            });
        }

        parse_version_output(&combined, java_bin)
    }
}

/// 测试用仿真探针 (基于内存路径直接返回预设输出)
#[derive(Debug, Default, Clone)]
pub struct MockProbe {
    mock_outputs: Arc<RwLock<HashMap<PathBuf, String>>>,
}

impl MockProbe {
    pub fn new() -> Self {
        Self {
            mock_outputs: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub async fn register_mock_output(&self, path: PathBuf, output: String) {
        self.mock_outputs.write().await.insert(path, output);
    }
}

#[async_trait]
impl JvmProbe for MockProbe {
    async fn probe(&self, java_bin: &Path) -> Result<JvmRuntime, JvmError> {
        let lock = self.mock_outputs.read().await;
        if let Some(output) = lock.get(java_bin) {
            parse_version_output(output, java_bin)
        } else {
            Err(JvmError::NotFound(format!("Mock probe: no configured output for {:?}", java_bin)))
        }
    }
}
