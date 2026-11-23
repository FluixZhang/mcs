use crate::jvm::traits::{JvmDownloader, JvmReleaseProvider};
use crate::jvm::types::*;
use async_trait::async_trait;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc::Sender;
use tokio::sync::RwLock;

/// Eclipse Adoptium (Temurin) 官方 API 发布索引器
#[derive(Clone)]
pub struct AdoptiumReleaseProvider {
    client: reqwest::Client,
    base_url: String,
    config: Option<Arc<dyn crate::config::ConfigStore>>,
}

impl Default for AdoptiumReleaseProvider {
    fn default() -> Self {
        Self::new(crate::fetcher::sources::ADOPTIUM.1)
    }
}

impl AdoptiumReleaseProvider {
    pub fn configured(store: Arc<dyn crate::config::ConfigStore>) -> Self {
        Self { config: Some(store), ..Self::default() }
    }

    pub fn new(base_url: &str) -> Self {
        Self {
            client: reqwest::Client::builder()
                .user_agent(crate::fetcher::sources::UA.1)
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .unwrap_or_default(),
            config: None,
            base_url: base_url.trim_end_matches('/').to_string(),
        }
    }
}

#[async_trait]
impl JvmReleaseProvider for AdoptiumReleaseProvider {
    async fn query_release(
        &self,
        major_version: u32,
        os: &str,
        arch: &str,
    ) -> Result<JvmRemoteAsset, JvmError> {
        // Adoptium arch 映射: x86_64 -> x64, aarch64 -> aarch64
        let adoptium_arch = match arch {
            "x86_64" | "amd64" => "x64",
            "aarch64" | "arm64" => "aarch64",
            other => other,
        };

        let base = match self.config.as_deref() {
            Some(store) => crate::fetcher::sources::ADOPTIUM.base(Some(store)).await,
            None => self.base_url.clone(),
        };
        let url = format!(
            "{}/assets/feature_releases/{}/ga?architecture={}&image_type=jdk&os={}&page_size=1",
            base, major_version, adoptium_arch, os
        );

        let res = self
            .client
            .get(&url)
            .header(reqwest::header::USER_AGENT, crate::fetcher::sources::UA.read(self.config.as_deref()).await)
            .timeout(crate::fetcher::sources::api_timeout(self.config.as_deref()).await)
            .send()
            .await
            .map_err(|e| JvmError::DownloadFailed {
                url: url.clone(),
                message: format!("Failed to query Adoptium API: {}", e),
            })?;

        if !res.status().is_success() {
            return Err(JvmError::DownloadFailed {
                url,
                message: format!("Adoptium API returned HTTP {}", res.status()),
            });
        }

        let json: serde_json::Value = res.json().await.map_err(|e| JvmError::DownloadFailed {
            url,
            message: format!("Failed to parse Adoptium response JSON: {}", e),
        })?;

        let release = json
            .as_array()
            .and_then(|arr| arr.first())
            .ok_or_else(|| JvmError::NotFound(format!("No release found for Java {} on {}/{}", major_version, os, arch)))?;

        let full_version = release
            .get("release_name")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();

        let binary = release
            .get("binaries")
            .and_then(|b| b.as_array())
            .and_then(|arr| arr.first())
            .ok_or_else(|| JvmError::NotFound("Missing binary in Adoptium release payload".into()))?;

        let package = binary
            .get("package")
            .ok_or_else(|| JvmError::NotFound("Missing package in binary".into()))?;

        let download_url = package
            .get("link")
            .and_then(|l| l.as_str())
            .ok_or_else(|| JvmError::NotFound("Missing package download link".into()))?
            .to_string();

        let checksum_sha256 = package
            .get("checksum")
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_string();

        let file_size = package.get("size").and_then(|s| s.as_u64()).unwrap_or(0);

        Ok(JvmRemoteAsset {
            vendor: JvmVendor::EclipseAdoptium,
            major_version,
            full_version,
            os: os.to_string(),
            architecture: arch.to_string(),
            download_url,
            checksum_sha256,
            file_size,
        })
    }
}

/// 测试用发布版本提供者 (返回预设资产)
#[derive(Debug, Default, Clone)]
pub struct MockReleaseProvider {
    assets: Arc<RwLock<std::collections::HashMap<(u32, String), JvmRemoteAsset>>>,
}

impl MockReleaseProvider {
    pub fn new() -> Self {
        Self {
            assets: Arc::new(RwLock::new(std::collections::HashMap::new())),
        }
    }

    pub async fn register_asset(&self, asset: JvmRemoteAsset) {
        let key = (asset.major_version, asset.architecture.clone());
        self.assets.write().await.insert(key, asset);
    }
}

#[async_trait]
impl JvmReleaseProvider for MockReleaseProvider {
    async fn query_release(
        &self,
        major_version: u32,
        _os: &str,
        arch: &str,
    ) -> Result<JvmRemoteAsset, JvmError> {
        let lock = self.assets.read().await;
        if let Some(asset) = lock.get(&(major_version, arch.to_string())) {
            Ok(asset.clone())
        } else {
            Err(JvmError::NotFound(format!(
                "MockReleaseProvider: no asset configured for Java {} ({})",
                major_version, arch
            )))
        }
    }
}

/// 生产环境真实下载解压管道 (基于 reqwest + sha2 + tar.gz)
#[derive(Debug, Clone)]
pub struct ArchiveDownloader {
    client: reqwest::Client,
}

impl Default for ArchiveDownloader {
    fn default() -> Self {
        Self::new()
    }
}

impl ArchiveDownloader {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::builder()
                .user_agent(crate::fetcher::sources::UA.1)
                .build()
                .unwrap_or_default(),
        }
    }

    /// 在解压后的目录中递归查找 bin/java
    pub fn locate_java_binary(root: &Path) -> Option<PathBuf> {
        super::managed_java_candidates(root).into_iter().next()
    }

    #[cfg(unix)]
    fn ensure_executable_permissions(file_path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = std::fs::metadata(file_path) {
            let mut perms = metadata.permissions();
            perms.set_mode(0o755);
            let _ = std::fs::set_permissions(file_path, perms);
        }
    }

    #[cfg(not(unix))]
    fn ensure_executable_permissions(_file_path: &Path) {}
}

#[async_trait]
impl JvmDownloader for ArchiveDownloader {
    async fn download_and_extract(
        &self,
        asset: &JvmRemoteAsset,
        target_dir: &Path,
        progress_tx: Option<Sender<DownloadProgress>>,
    ) -> Result<PathBuf, JvmError> {
        if !target_dir.is_absolute() || target_dir.components().any(|c| c == std::path::Component::ParentDir) {
            return Err(JvmError::ExtractFailed("Expected absolute managed installation directory".into()));
        }
        for parent in target_dir.ancestors() {
            match std::fs::symlink_metadata(parent) {
                Ok(meta) if !meta.is_dir() => return Err(JvmError::ExtractFailed("Managed installation directory is redirected".into())),
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => (),
            }
        }
        tokio::fs::create_dir_all(target_dir).await?;

        let temp_archive = target_dir.join("download.archive.tmp");

        // 1. 发起流式下载并边计算 SHA256
        let res = self
            .client
            .get(&asset.download_url)
            .send()
            .await
            .map_err(|e| JvmError::DownloadFailed {
                url: asset.download_url.clone(),
                message: e.to_string(),
            })?;

        if !res.status().is_success() {
            return Err(JvmError::DownloadFailed {
                url: asset.download_url.clone(),
                message: format!("HTTP {}", res.status()),
            });
        }

        let total_bytes = res.content_length().unwrap_or(asset.file_size);
        let mut downloaded_bytes: u64 = 0;
        let mut hasher = Sha256::new();

        let mut file = File::create(&temp_archive)?;
        let mut stream = res.bytes_stream();

        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.map_err(|e| JvmError::DownloadFailed {
                url: asset.download_url.clone(),
                message: format!("Stream interrupted: {}", e),
            })?;

            hasher.update(&chunk);
            file.write_all(&chunk)?;

            downloaded_bytes += chunk.len() as u64;
            if let Some(ref tx) = progress_tx {
                let percent = if total_bytes > 0 {
                    (downloaded_bytes as f32 / total_bytes as f32) * 100.0
                } else {
                    0.0
                };
                let _ = tx.send(DownloadProgress {
                    downloaded_bytes,
                    total_bytes,
                    percent,
                }).await;
            }
        }
        file.flush()?;
        drop(file);

        // 2. 校验 SHA-256
        let actual_checksum = hex::encode(hasher.finalize());
        if !asset.checksum_sha256.is_empty()
            && !actual_checksum.eq_ignore_ascii_case(&asset.checksum_sha256)
        {
            let _ = tokio::fs::remove_file(&temp_archive).await;
            return Err(JvmError::ChecksumMismatch {
                filename: asset.download_url.clone(),
                expected: asset.checksum_sha256.clone(),
                actual: actual_checksum,
            });
        }

        // 3. 解压 tar.gz (阻塞任务放入 spawn_blocking)
        let archive_path = temp_archive.clone();
        let extract_dest = target_dir.to_path_buf();

        tokio::task::spawn_blocking(move || -> Result<(), JvmError> {
            let tar_gz = File::open(&archive_path)?;
            let tar = flate2::read::GzDecoder::new(tar_gz);
            let mut archive = tar::Archive::new(tar);
            archive.unpack(&extract_dest).map_err(|e| {
                JvmError::ExtractFailed(format!("Failed to unpack tar archive: {}", e))
            })?;
            Ok(())
        })
        .await
        .map_err(|e| JvmError::ExtractFailed(e.to_string()))??;

        // 清理临时压缩包
        let _ = tokio::fs::remove_file(&temp_archive).await;

        // 4. 定位生成的 bin/java 并赋予权限
        let java_bin = Self::locate_java_binary(target_dir).ok_or_else(|| {
            JvmError::ExtractFailed("Archive unpacked but bin/java was not found".into())
        })?;

        Self::ensure_executable_permissions(&java_bin);

        Ok(java_bin)
    }
}

/// 测试用模拟下载解压器 (纯内存/本地伪造文件，零外网)
#[derive(Debug, Default, Clone)]
pub struct MockJvmDownloader {
    simulate_checksum_mismatch: Arc<RwLock<bool>>,
}

impl MockJvmDownloader {
    pub fn new() -> Self {
        Self {
            simulate_checksum_mismatch: Arc::new(RwLock::new(false)),
        }
    }

    pub async fn set_simulate_checksum_mismatch(&self, mismatch: bool) {
        *self.simulate_checksum_mismatch.write().await = mismatch;
    }
}

#[async_trait]
impl JvmDownloader for MockJvmDownloader {
    async fn download_and_extract(
        &self,
        asset: &JvmRemoteAsset,
        target_dir: &Path,
        progress_tx: Option<Sender<DownloadProgress>>,
    ) -> Result<PathBuf, JvmError> {
        if *self.simulate_checksum_mismatch.read().await {
            return Err(JvmError::ChecksumMismatch {
                filename: "mock_asset.tar.gz".into(),
                expected: asset.checksum_sha256.clone(),
                actual: "bad_checksum_hash".into(),
            });
        }

        // 模拟进度流
        if let Some(ref tx) = progress_tx {
            let _ = tx.send(DownloadProgress {
                downloaded_bytes: asset.file_size / 2,
                total_bytes: asset.file_size,
                percent: 50.0,
            }).await;
            let _ = tx.send(DownloadProgress {
                downloaded_bytes: asset.file_size,
                total_bytes: asset.file_size,
                percent: 100.0,
            }).await;
        }

        // 创建假的 bin/java 脚本或可执行文件
        let bin_dir = target_dir.join("bin");
        tokio::fs::create_dir_all(&bin_dir).await?;

        let java_bin = bin_dir.join(if cfg!(windows) { "java.bat" } else { "java" });
        
        #[cfg(unix)]
        {
            let mut file = File::create(&java_bin)?;
            writeln!(file, "#!/bin/sh\necho 'Mock Java {}'", asset.major_version)?;
            use std::os::unix::fs::PermissionsExt;
            let mut perms = file.metadata()?.permissions();
            perms.set_mode(0o755);
            file.set_permissions(perms)?;
        }
        #[cfg(not(unix))]
        {
            tokio::fs::write(&java_bin, b"mock").await?;
        }

        Ok(java_bin)
    }
}

// 辅助 hex 编码
mod hex {
    pub fn encode<T: AsRef<[u8]>>(data: T) -> String {
        data.as_ref().iter().map(|b| format!("{:02x}", b)).collect()
    }
}
