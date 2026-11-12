use crate::jvm::traits::*;
use crate::jvm::types::*;
use crate::modpack::ModLoaderType;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc::Sender;
use tracing::{info, warn};

/// JVM 管理协调器
pub struct JvmManager {
    store: Arc<dyn JvmStore>,
    probe: Arc<dyn JvmProbe>,
    rule_engine: Arc<dyn JvmRuleEngine>,
    release_provider: Arc<dyn JvmReleaseProvider>,
    downloader: Arc<dyn JvmDownloader>,
    runtimes_dir: PathBuf,
}

impl JvmManager {
    pub fn new(
        store: Arc<dyn JvmStore>,
        probe: Arc<dyn JvmProbe>,
        rule_engine: Arc<dyn JvmRuleEngine>,
        release_provider: Arc<dyn JvmReleaseProvider>,
        downloader: Arc<dyn JvmDownloader>,
        runtimes_dir: PathBuf,
    ) -> Self {
        Self {
            store,
            probe,
            rule_engine,
            release_provider,
            downloader,
            runtimes_dir,
        }
    }

    /// 获取所有已知已注册的 Java 运行时
    pub async fn list_runtimes(&self) -> Result<Vec<JvmRuntime>, JvmError> {
        self.store.list_all().await
    }

    /// 扫描指定的候选路径并注册有效的 Java 二进制
    pub async fn scan_system_candidates(&self, candidates: &[PathBuf]) -> Vec<JvmRuntime> {
        let mut discovered = Vec::new();
        for path in candidates {
            if path.exists() {
                match self.probe.probe(path).await {
                    Ok(mut jvm) => {
                        jvm.source = JvmSource::System;
                        if let Err(e) = self.store.save(&jvm).await {
                            warn!("Failed to save probed JVM {}: {}", jvm.id, e);
                        } else {
                            info!("Discovered system Java: {} at {:?}", jvm.display_name, jvm.java_path);
                            discovered.push(jvm);
                        }
                    }
                    Err(e) => {
                        warn!("Skipped invalid candidate {:?}: {}", path, e);
                    }
                }
            }
        }

        // 同时扫描 runtimes_dir 内部已有的 Java 运行时 (如之前已下载好的 temurin-8 等)
        if self.runtimes_dir.exists() {
            let mut stack = vec![self.runtimes_dir.clone()];
            while let Some(dir) = stack.pop() {
                if let Ok(mut read) = tokio::fs::read_dir(&dir).await {
                    while let Ok(Some(entry)) = read.next_entry().await {
                        let path = entry.path();
                        if path.is_file() {
                            let name = entry.file_name().to_string_lossy().to_string();
                            if name == "java" || name == "java.exe" {
                                if let Ok(mut jvm) = self.probe.probe(&path).await {
                                    jvm.source = JvmSource::Managed;
                                    let _ = self.store.save(&jvm).await;
                                    discovered.push(jvm);
                                }
                            }
                        } else if path.is_dir() {
                            stack.push(path);
                        }
                    }
                }
            }
        }
        discovered
    }

    /// 手动注册自定义 Java 路径
    pub async fn register_custom(&self, java_bin: &Path) -> Result<JvmRuntime, JvmError> {
        let mut jvm = self.probe.probe(java_bin).await?;
        jvm.source = JvmSource::Custom;
        self.store.save(&jvm).await?;
        Ok(jvm)
    }

    /// 根据 Minecraft 版本推断并寻找最佳可用的本地 Java
    pub async fn resolve_for_mc(
        &self,
        mc_version: &str,
        loader: Option<ModLoaderType>,
    ) -> Result<JvmResolveResult, JvmError> {
        let req = self.rule_engine.resolve_requirement(mc_version, loader)?;
        let runtimes = self.store.list_all().await?;

        // 1. 尝试寻找完美匹配（主版本与官方推荐完全一致）
        let exact_match = runtimes
            .iter()
            .find(|jvm| jvm.major_version == req.recommended_major);

        if let Some(jvm) = exact_match {
            return Ok(JvmResolveResult {
                matched_jvm: jvm.clone(),
                recommended_major: req.recommended_major,
                notices: vec![format!(
                    "Matched exact recommended Java {} (found {})",
                    req.recommended_major, jvm.full_version
                )],
            });
        }

        // 2. 如果允许兼容高版本，尝试寻找满足 min_major 与 max_major 边界的候选
        if req.allow_higher_compatible {
            let mut candidates: Vec<&JvmRuntime> = runtimes
                .iter()
                .filter(|jvm| {
                    if jvm.major_version < req.min_major {
                        return false;
                    }
                    if let Some(max) = req.max_major {
                        if jvm.major_version > max {
                            return false;
                        }
                    }
                    // 黑名单过滤
                    if req.blacklisted_versions.contains(&jvm.full_version) {
                        return false;
                    }
                    true
                })
                .collect();

            // 优先选择最接近 recommended_major 的版本
            candidates.sort_by_key(|jvm| jvm.major_version);

            if let Some(best) = candidates.first() {
                return Ok(JvmResolveResult {
                    matched_jvm: (*best).clone(),
                    recommended_major: req.recommended_major,
                    notices: vec![
                        format!(
                            "Recommended Java {} not found. Falling back to compatible Java {} ({})",
                            req.recommended_major, best.major_version, best.full_version
                        ),
                        req.explanation,
                    ],
                });
            }
        }

        let available: Vec<u32> = runtimes.iter().map(|j| j.major_version).collect();
        Err(JvmError::MissingRequiredVersion {
            mc_version: mc_version.to_string(),
            required_major: req.recommended_major,
            available,
        })
    }

    /// 确保指定主版本的 Java 可用（本地没有则自动下载安装并自检注册）
    pub async fn ensure_version(
        &self,
        major_version: u32,
        progress_tx: Option<Sender<DownloadProgress>>,
    ) -> Result<JvmRuntime, JvmError> {
        // 先检查本地 store 是否已有对应版本
        let runtimes = self.store.list_all().await?;
        if let Some(existing) = runtimes.into_iter().find(|j| j.major_version == major_version) {
            return Ok(existing);
        }

        let os = if cfg!(target_os = "windows") {
            "windows"
        } else if cfg!(target_os = "macos") {
            "mac"
        } else {
            "linux"
        };
        let arch = std::env::consts::ARCH;

        info!("Querying remote release for Java {} ({}/{})", major_version, os, arch);
        let asset = self.release_provider.query_release(major_version, os, arch).await?;

        let install_sub_dir = format!("temurin-{}-{}", major_version, arch);
        let target_dir = self.runtimes_dir.join(install_sub_dir);

        info!("Starting download and extraction for Java {} to {:?}", major_version, target_dir);
        let java_bin = self
            .downloader
            .download_and_extract(&asset, &target_dir, progress_tx)
            .await?;

        // 探针自检
        info!("Probing and verifying downloaded Java at {:?}", java_bin);
        let mut runtime = self.probe.probe(&java_bin).await?;
        if runtime.major_version != major_version {
            return Err(JvmError::ProbeFailed { path: java_bin, message: format!("Requested Java {major_version}, downloaded runtime reports Java {}", runtime.major_version) });
        }
        runtime.source = JvmSource::Managed;
        runtime.id = format!("managed:temurin-{}-{}", major_version, arch);
        runtime.display_name = format!("Eclipse Temurin {} (Managed)", runtime.full_version);

        self.store.save(&runtime).await?;
        info!("Successfully registered managed Java: {}", runtime.display_name);

        Ok(runtime)
    }

    /// 一站式智能决策：尝试匹配本地，若缺失则自动下载安装
    pub async fn resolve_or_ensure(
        &self,
        mc_version: &str,
        loader: Option<ModLoaderType>,
        progress_tx: Option<Sender<DownloadProgress>>,
    ) -> Result<JvmResolveResult, JvmError> {
        let requirement = self.rule_engine.resolve_requirement(mc_version, loader)?;
        match self.resolve_for_mc(mc_version, loader).await {
            Ok(result) if result.matched_jvm.major_version == requirement.recommended_major => Ok(result),
            Ok(_) | Err(JvmError::MissingRequiredVersion { .. }) => {
                // A class-file minimum does not prove that a modpack/loader is
                // compatible with a newer major. Automatic installs provision
                // the declared/recommended major, never silently reuse Java 25
                // merely because Java 21 is absent.
                let installed = self.ensure_version(requirement.recommended_major, progress_tx).await?;
                Ok(JvmResolveResult {
                    matched_jvm: installed,
                    recommended_major: requirement.recommended_major,
                    notices: vec![format!("Provisioned exact recommended Java {} for Minecraft {}; higher majors were not substituted", requirement.recommended_major, mc_version)],
                })
            }
            Err(error) => Err(error),
        }
    }
}
