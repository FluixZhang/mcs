use super::ModpackInstanceManager;
use crate::installer::types::InstallResult;
use crate::instance::types::*;
use std::collections::HashMap;
use std::path::PathBuf;
use tracing::info;

impl ModpackInstanceManager {
    /// 接收 Installer 安装交付的成果并注册为新实例 (初始状态为 STOPPED)
    /// 名称严格遵循平台信息生成真实展示名（如 "平台整合包名称 + 版本号"）
    pub async fn register_installed(
        &self,
        res: &InstallResult,
        custom_name: Option<&str>,
        instance_dir: PathBuf,
    ) -> Result<InstanceMetadata, InstanceError> {
        let display_name = match custom_name.filter(|s| !s.trim().is_empty()) {
            Some(n) => n.to_string(),
            None => {
                if let Some(ref origin) = res.receipt.modpack_origin {
                    let clean_ver = origin
                        .version_name
                        .trim_end_matches(".zip")
                        .trim_end_matches(".mrpack")
                        .trim_end_matches(".jar")
                        .trim();
                    if clean_ver.starts_with(&origin.project_name) {
                        clean_ver.to_string()
                    } else {
                        format!("{} {}", origin.project_name, clean_ver)
                    }
                } else if let Some(ref loader_ver) = res.receipt.loader_version {
                    format!("Minecraft {} ({})", res.receipt.mc_version, loader_ver)
                } else {
                    format!("Minecraft Server {}", res.receipt.mc_version)
                }
            }
        };

        let meta = InstanceMetadata {
            id: res.instance_id.clone(),
            name: display_name,
            mc_version: res.receipt.mc_version.clone(),
            loader: res.receipt.loader,
            loader_version: res.receipt.loader_version.clone(),
            instance_dir,
            launch_spec: res.launch_spec.clone(),
            jvm_options: Some(crate::instance::launch_args::InstanceJvmOptions {
                java_path: res.launch_spec.java_path.clone(),
                xms: "1024M".to_string(),
                xmx: "2048M".to_string(),
                custom_flags: vec!["-XX:+UseG1GC".to_string()],
                game_args: vec!["nogui".to_string()],
                env: res.launch_spec.env.clone(),
            }),
            state: InstanceState::Stopped,
            pid: None,
            modpack_info: res.receipt.modpack_origin.clone(),
            created_at: res.receipt.installed_at.clone(),
            updated_at: res.receipt.installed_at.clone(),
        };

        let mut lock = self.instances.write().await;
        ensure_registration_available(&lock, &meta)?;
        let mut loader_versions = self.installed_loader_versions.write().await;
        if let Some(version) = &res.receipt.loader_version {
            loader_versions.insert(meta.id.clone(), version.clone());
        } else {
            loader_versions.remove(&meta.id);
        }
        drop(loader_versions);
        lock.insert(meta.id.clone(), meta.clone());
        info!(
            "Registered new instance '{}' ({}) in STOPPED state.",
            meta.name, meta.id
        );
        Ok(meta)
    }

    /// 检查指定实例的整合包是否存在可用新版本
    pub async fn check_for_updates(
        &self,
        id: &str,
        fetcher: &dyn crate::fetcher::traits::ArtifactFetcher,
    ) -> Result<Option<ModpackUpdateNotice>, InstanceError> {
        // Snapshot provenance before network I/O; a slow provider must not block instance writes.
        let origin = {
            let instances = self.instances.read().await;
            let instance = instances
                .get(id)
                .ok_or_else(|| InstanceError::NotFound(id.to_string()))?;
            instance.modpack_info.clone()
        };
        let Some(origin) = origin else {
            return Ok(None);
        };

        // 查询该整合包在平台上的最新详情
        let detail = fetcher
            .get_modpack_detail(origin.provider, &origin.project_id)
            .await
            .map_err(|e| {
                InstanceError::LaunchFailed(format!("Failed to query remote modpack detail: {}", e))
            })?;

        // 查找最新版本
        if let Some(latest) = detail.versions.first() {
            let has_update = latest.version_id != origin.version_id;
            Ok(Some(ModpackUpdateNotice {
                current_version_id: origin.version_id.clone(),
                current_version_name: origin.version_name.clone(),
                latest_version_id: latest.version_id.clone(),
                latest_version_name: latest.version_name.clone(),
                has_update,
                release_channel: format!("{:?}", latest.channel).to_lowercase(),
            }))
        } else {
            Ok(None)
        }
    }

    /// 更新实例的 JVM 启动配置与参数 (受 State Guard 严格互斥保护: 只有 Stopped 状态才允许修改)
    pub async fn update_jvm_options(
        &self,
        id: &str,
        new_opts: crate::instance::launch_args::InstanceJvmOptions,
        check_java_exists: bool,
    ) -> Result<InstanceMetadata, InstanceError> {
        new_opts.validate(check_java_exists)?;

        let mut lock = self.instances.write().await;
        let inst = lock
            .get_mut(id)
            .ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        // State Guard 校验：必须处于 Stopped 状态
        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        // 重新同步 launch_spec 中的参数列表 (与安装期共享同一套解析)
        let target = crate::installer::loader::resolve_launch_target(&inst.instance_dir);

        let synthesized = new_opts.synthesize_args(
            &inst.instance_dir,
            target.unix_args.as_deref(),
            target.jar.as_deref(),
        );

        inst.launch_spec.java_path = new_opts.java_path.clone();
        inst.launch_spec.jvm_args = synthesized;
        inst.launch_spec.env = new_opts.env.clone();
        inst.jvm_options = Some(new_opts);
        inst.updated_at = format!(
            "timestamp:{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        );

        info!(
            "Updated JVM options for instance '{}' ({}).",
            inst.name, inst.id
        );
        Ok(inst.clone())
    }

    /// The application must validate/probe a service-owned Java path first.
    pub(crate) async fn apply_managed_java(
        &self,
        id: &str,
        java: std::path::PathBuf,
    ) -> Result<InstanceMetadata, InstanceError> {
        let mut instances = self.instances.write().await;
        let instance = instances
            .get_mut(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if instance.pid.is_some()
            || !matches!(
                instance.state,
                InstanceState::Stopped | InstanceState::Crashed
            )
        {
            return Err(InstanceError::NotStopped(id.into(), instance.state));
        }
        instance.launch_spec.java_path = java.clone();
        if let Some(options) = &mut instance.jvm_options {
            options.java_path = java;
        }
        Ok(instance.clone())
    }

    pub async fn apply_managed_jvm_parameters(
        &self,
        id: &str,
        spec: crate::installer::types::LaunchSpec,
        options: Option<crate::instance::launch_args::InstanceJvmOptions>,
    ) -> Result<InstanceMetadata, InstanceError> {
        let mut instances = self.instances.write().await;
        let instance = instances
            .get_mut(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if instance.pid.is_some()
            || !matches!(
                instance.state,
                InstanceState::Stopped | InstanceState::Crashed
            )
        {
            return Err(InstanceError::NotStopped(id.into(), instance.state));
        }
        if instance.launch_spec.java_path != spec.java_path
            || instance.launch_spec.working_dir != spec.working_dir
            || instance.launch_spec.env != spec.env
        {
            return Err(InstanceError::LaunchFailed(
                "只允许修改 JVM 参数，不允许替换 Java/工作目录/环境".into(),
            ));
        }
        instance.launch_spec = spec;
        instance.jvm_options = options;
        Ok(instance.clone())
    }

    /// 获取实例当前的启动命令单行预览字符串
    pub async fn get_command_preview(&self, id: &str) -> Result<String, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        let preview = if let Some(ref opts) = inst.jvm_options {
            let target = crate::installer::loader::resolve_launch_target(&inst.instance_dir);
            opts.synthesize_command_preview(
                &inst.instance_dir,
                target.unix_args.as_deref(),
                target.jar.as_deref(),
            )
        } else {
            format!(
                "{} {}",
                inst.launch_spec.java_path.display(),
                inst.launch_spec.jvm_args.join(" ")
            )
        };

        Ok(preview)
    }
}

pub(super) fn ensure_registration_available(
    instances: &HashMap<String, InstanceMetadata>,
    meta: &InstanceMetadata,
) -> Result<(), InstanceError> {
    if instances.contains_key(&meta.id) {
        return Err(InstanceError::LaunchFailed(
            "Instance ID already registered".into(),
        ));
    }
    let directory = normalized_directory(&meta.instance_dir)?;
    for existing in instances.values() {
        if normalized_directory(&existing.instance_dir)? == directory {
            return Err(InstanceError::LaunchFailed(
                "Instance directory already registered".into(),
            ));
        }
    }
    Ok(())
}

// Resolve existing ancestors as well as lexical aliases of not-yet-created paths.
fn normalized_directory(path: &std::path::Path) -> std::io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut result = PathBuf::new();
    for part in absolute.components() {
        match part {
            std::path::Component::ParentDir => {
                result.pop();
            }
            std::path::Component::CurDir => (),
            part => result.push(part),
        }
        match result.canonicalize() {
            Ok(canonical) => result = canonical,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    Ok(result)
}
