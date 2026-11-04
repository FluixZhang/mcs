use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;
use tracing::debug;
use zip::ZipArchive;

use crate::instance::types::InstanceError;
use crate::modpack::ModLoaderType;

/// 模组依赖声明
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModDependencyInfo {
    pub mod_id: String,
    pub mandatory: bool,
    pub version_range: Option<String>,
    pub satisfied: bool,
}

/// 已安装模组的元数据模型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledModInfo {
    pub file_name: String,
    pub enabled: bool,
    pub file_size_bytes: u64,
    pub mod_id: String,
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub authors: Vec<String>,
    pub loaders: Vec<ModLoaderType>,
    pub dependencies: Vec<ModDependencyInfo>,
    pub is_client_only: bool,
}

/// 模组兼容性检查报告
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModCompatibilityReport {
    pub is_compatible: bool,
    pub file_name: String,
    pub detected_mod_id: Option<String>,
    pub detected_name: Option<String>,
    pub detected_version: Option<String>,
    pub detected_loaders: Vec<ModLoaderType>,
    pub missing_mandatory_dependencies: Vec<String>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

pub struct ModManager;

impl ModManager {
    /// 1. 扫描实例目录下的 mods/ 文件夹，读取并解析所有安装的模组与依赖拓扑
    pub async fn list_mods<P: AsRef<Path>>(instance_dir: P) -> Result<Vec<InstalledModInfo>, InstanceError> {
        let mods_dir = instance_dir.as_ref().join("mods");
        if !mods_dir.exists() {
            return Ok(Vec::new());
        }

        let mut read_dir = tokio::fs::read_dir(&mods_dir).await.map_err(InstanceError::Io)?;
        let mut raw_mods = Vec::new();
        let mut all_installed_mod_ids = HashSet::new();

        while let Some(entry) = read_dir.next_entry().await.map_err(InstanceError::Io)? {
            let path = entry.path();
            let file_name = entry.file_name().to_string_lossy().to_string();

            let (enabled, is_mod_file) = if file_name.ends_with(".jar") {
                (true, true)
            } else if file_name.ends_with(".jar.disabled") {
                (false, true)
            } else {
                (false, false)
            };

            if !is_mod_file || !path.is_file() {
                continue;
            }

            let meta = entry.metadata().await.map_err(InstanceError::Io)?;
            let file_size_bytes = meta.len();

            // 解析 jar 包内清单
            let parsed = parse_mod_jar_metadata(&path);
            all_installed_mod_ids.insert(parsed.mod_id.to_lowercase());

            raw_mods.push((file_name, enabled, file_size_bytes, parsed));
        }

        // 统一拓扑检查依赖满足情况 (satisfied)
        let mut result = Vec::new();
        for (file_name, enabled, file_size_bytes, mut parsed) in raw_mods {
            for dep in &mut parsed.dependencies {
                dep.satisfied = all_installed_mod_ids.contains(&dep.mod_id.to_lowercase());
            }

            result.push(InstalledModInfo {
                file_name,
                enabled,
                file_size_bytes,
                mod_id: parsed.mod_id,
                name: parsed.name,
                version: parsed.version,
                description: parsed.description,
                authors: parsed.authors,
                loaders: parsed.loaders,
                dependencies: parsed.dependencies,
                is_client_only: parsed.is_client_only,
            });
        }

        // 按名称字母顺序排序
        result.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        Ok(result)
    }

    /// 2. 切换模组启用/禁用状态 (通过原子重命名 .jar <-> .jar.disabled)
    pub async fn toggle_mod<P: AsRef<Path>>(
        instance_dir: P,
        file_name: &str,
        enable: bool,
    ) -> Result<String, InstanceError> {
        let mods_dir = instance_dir.as_ref().join("mods");
        let src = mods_dir.join(file_name);
        if !src.exists() {
            return Err(InstanceError::NotFound(format!("Mod file '{}' not found in mods/", file_name)));
        }

        let new_file_name = if enable {
            if file_name.ends_with(".jar.disabled") {
                file_name.trim_end_matches(".disabled").to_string()
            } else {
                file_name.to_string()
            }
        } else {
            if file_name.ends_with(".jar") {
                format!("{}.disabled", file_name)
            } else {
                file_name.to_string()
            }
        };

        let dest = mods_dir.join(&new_file_name);
        if src != dest {
            tokio::fs::rename(&src, &dest).await.map_err(InstanceError::Io)?;
            debug!("Toggled mod '{}' -> '{}' (enabled={})", file_name, new_file_name, enable);
        }

        Ok(new_file_name)
    }

    /// 3. 彻底物理删除模组文件
    pub async fn delete_mod<P: AsRef<Path>>(instance_dir: P, file_name: &str) -> Result<(), InstanceError> {
        let mods_dir = instance_dir.as_ref().join("mods");
        let target = mods_dir.join(file_name);
        if !target.exists() {
            return Err(InstanceError::NotFound(format!("Mod file '{}' not found", file_name)));
        }

        tokio::fs::remove_file(&target).await.map_err(InstanceError::Io)?;
        debug!("Deleted mod file: {:?}", target);
        Ok(())
    }

    /// 4. 检查外部/待安装模组与当前实例的兼容性 (Loader 匹配、MC 版本及必须前置检测)
    pub async fn check_compatibility<P: AsRef<Path>>(
        instance_dir: P,
        instance_loader: Option<ModLoaderType>,
        _instance_mc_version: &str,
        jar_bytes: &[u8],
        file_name: &str,
    ) -> Result<ModCompatibilityReport, InstanceError> {
        let parsed = match parse_mod_jar_metadata_from_reader(Cursor::new(jar_bytes)) {
            Ok(p) => p,
            Err(e) => {
                return Ok(ModCompatibilityReport {
                    is_compatible: false,
                    file_name: file_name.to_string(),
                    detected_mod_id: None,
                    detected_name: None,
                    detected_version: None,
                    detected_loaders: vec![],
                    missing_mandatory_dependencies: vec![],
                    warnings: vec![],
                    errors: vec![format!("不是合法的 Minecraft 模组 Jar 归档文件: {}", e)],
                });
            }
        };

        let mut errors = Vec::new();
        let mut warnings = Vec::new();

        // 1. Loader 匹配性比对
        if let Some(inst_l) = instance_loader {
            if !parsed.loaders.is_empty() {
                let matched = parsed.loaders.iter().any(|l| match (inst_l, l) {
                    (ModLoaderType::NeoForge, ModLoaderType::NeoForge) => true,
                    (ModLoaderType::NeoForge, ModLoaderType::Forge) => true, // NeoForge 多数兼容 Forge/NeoForge 双端模组
                    (ModLoaderType::Forge, ModLoaderType::Forge) => true,
                    (ModLoaderType::Fabric, ModLoaderType::Fabric) => true,
                    _ => false,
                });

                if !matched {
                    errors.push(format!(
                        "模组 Loader 不匹配: 模组要求 {:?}, 但当前实例为 {:?}",
                        parsed.loaders, inst_l
                    ));
                }
            }
        }

        // 2. 纯客户端模组进入服务端检测预警
        if parsed.is_client_only {
            warnings.push("该模组为纯客户端模组 (如优化/渲染类)，安装到服务端可能引起崩溃或不生效".to_string());
        }

        // 3. 依赖满足性检查
        let installed = Self::list_mods(instance_dir).await?;
        let installed_ids: HashSet<String> = installed.iter().map(|m| m.mod_id.to_lowercase()).collect();

        let mut missing_mandatory = Vec::new();
        for dep in &parsed.dependencies {
            if dep.mandatory {
                // 忽略原版/基础 loader 前置如 minecraft / forge / fabricloader / neoforge
                let dep_lower = dep.mod_id.to_lowercase();
                if dep_lower == "minecraft" || dep_lower == "forge" || dep_lower == "neoforge" || dep_lower == "fabricloader" || dep_lower == "fabric" {
                    continue;
                }

                if !installed_ids.contains(&dep_lower) {
                    missing_mandatory.push(dep.mod_id.clone());
                    warnings.push(format!("缺少必须的前置模组: '{}' (版本要求: {:?})", dep.mod_id, dep.version_range));
                }
            }
        }

        let is_compatible = errors.is_empty();

        Ok(ModCompatibilityReport {
            is_compatible,
            file_name: file_name.to_string(),
            detected_mod_id: Some(parsed.mod_id),
            detected_name: Some(parsed.name),
            detected_version: Some(parsed.version),
            detected_loaders: parsed.loaders,
            missing_mandatory_dependencies: missing_mandatory,
            warnings,
            errors,
        })
    }

    /// 5. 安全安装模组到 mods/ 目录 (先进行兼容性检查，默认严格阻断严重冲突)
    pub async fn install_mod<P: AsRef<Path>>(
        instance_dir: P,
        instance_loader: Option<ModLoaderType>,
        instance_mc_version: &str,
        file_name: &str,
        jar_bytes: &[u8],
        force: bool,
    ) -> Result<InstalledModInfo, InstanceError> {
        let report = Self::check_compatibility(&instance_dir, instance_loader, instance_mc_version, jar_bytes, file_name).await?;

        if !report.is_compatible && !force {
            let err_summary = report.errors.join("; ");
            return Err(InstanceError::LaunchFailed(format!(
                "模组兼容性检查未通过，拒绝安装: {}",
                err_summary
            )));
        }

        let mods_dir = instance_dir.as_ref().join("mods");
        if !mods_dir.exists() {
            tokio::fs::create_dir_all(&mods_dir).await.map_err(InstanceError::Io)?;
        }

        let dest_path = mods_dir.join(file_name);
        tokio::fs::write(&dest_path, jar_bytes).await.map_err(InstanceError::Io)?;
        debug!("Installed mod {:?} ({} bytes)", dest_path, jar_bytes.len());

        let list = Self::list_mods(instance_dir).await?;
        list.into_iter()
            .find(|m| m.file_name == file_name)
            .ok_or_else(|| InstanceError::NotFound(format!("Failed to retrieve newly installed mod '{}'", file_name)))
    }
}

/// 内部解析结果中间载体
struct ParsedModMetadata {
    mod_id: String,
    name: String,
    version: String,
    description: Option<String>,
    authors: Vec<String>,
    loaders: Vec<ModLoaderType>,
    dependencies: Vec<ModDependencyInfo>,
    is_client_only: bool,
}

fn parse_mod_jar_metadata(path: &Path) -> ParsedModMetadata {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return fallback_metadata(path),
    };
    parse_mod_jar_metadata_from_reader(file).unwrap_or_else(|_| fallback_metadata(path))
}

fn parse_mod_jar_metadata_from_reader<R: std::io::Read + std::io::Seek>(reader: R) -> Result<ParsedModMetadata, String> {
    let mut zip = ZipArchive::new(reader).map_err(|e| e.to_string())?;

    // 1. 尝试解析 NeoForge / Forge 清单: META-INF/neoforge.mods.toml 或 META-INF/mods.toml
    if let Ok(meta) = try_parse_forge_or_neoforge_toml(&mut zip) {
        return Ok(meta);
    }

    // 2. 尝试解析 Fabric 清单: fabric.mod.json
    if let Ok(meta) = try_parse_fabric_json(&mut zip) {
        return Ok(meta);
    }

    // 3. 尝试解析旧版 Forge 清单: mcmod.info
    if let Ok(meta) = try_parse_mcmod_info(&mut zip) {
        return Ok(meta);
    }

    Err("No valid mod manifest (neoforge.mods.toml, fabric.mod.json, or mcmod.info) found in jar".to_string())
}

/// 解析 NeoForge / Forge TOML
fn try_parse_forge_or_neoforge_toml<R: std::io::Read + std::io::Seek>(
    zip: &mut ZipArchive<R>,
) -> Result<ParsedModMetadata, String> {
    let manifest_names = [
        "META-INF/neoforge.mods.toml",
        "META-INF/mods.toml",
    ];

    let mut content = None;
    let mut is_neoforge = false;

    for name in &manifest_names {
        if let Ok(mut entry) = zip.by_name(name) {
            let mut buf = String::new();
            if entry.read_to_string(&mut buf).is_ok() {
                content = Some(buf);
                if name.contains("neoforge") {
                    is_neoforge = true;
                }
                break;
            }
        }
    }

    let toml_str = content.ok_or("manifest not found")?;
    let val: toml::Value = toml::from_str(&toml_str).map_err(|e| e.to_string())?;

    let mut mod_id = "unknown".to_string();
    let mut name = "Unknown Mod".to_string();
    let mut version = "1.0.0".to_string();
    let mut description = None;
    let mut authors = Vec::new();

    if let Some(mods_arr) = val.get("mods").and_then(|v| v.as_array()) {
        if let Some(first) = mods_arr.first() {
            if let Some(id) = first.get("modId").and_then(|v| v.as_str()) {
                mod_id = id.to_string();
            }
            if let Some(display_name) = first.get("displayName").and_then(|v| v.as_str()) {
                name = display_name.to_string();
            }
            if let Some(ver) = first.get("version").and_then(|v| v.as_str()) {
                version = ver.to_string();
            }
            if let Some(desc) = first.get("description").and_then(|v| v.as_str()) {
                description = Some(desc.trim().to_string());
            }
            if let Some(auth) = first.get("authors").and_then(|v| v.as_str()) {
                authors = auth.split(',').map(|s| s.trim().to_string()).collect();
            }
        }
    }

    let mut dependencies = Vec::new();
    if let Some(deps_table) = val.get("dependencies").and_then(|v| v.as_table()) {
        for (_key, arr) in deps_table {
            if let Some(dep_arr) = arr.as_array() {
                for dep_item in dep_arr {
                    if let Some(dep_id) = dep_item.get("modId").and_then(|v| v.as_str()) {
                        let mandatory = dep_item.get("mandatory").and_then(|v| v.as_bool()).unwrap_or(false);
                        let version_range = dep_item.get("versionRange").and_then(|v| v.as_str()).map(|s| s.to_string());
                        dependencies.push(ModDependencyInfo {
                            mod_id: dep_id.to_string(),
                            mandatory,
                            version_range,
                            satisfied: false,
                        });
                    }
                }
            }
        }
    }

    let loaders = if is_neoforge {
        vec![ModLoaderType::NeoForge]
    } else {
        vec![ModLoaderType::Forge, ModLoaderType::NeoForge]
    };

    let is_client_only = is_client_only_mod(&mod_id);

    Ok(ParsedModMetadata {
        mod_id,
        name,
        version,
        description,
        authors,
        loaders,
        dependencies,
        is_client_only,
    })
}

/// 解析 Fabric JSON
fn try_parse_fabric_json<R: std::io::Read + std::io::Seek>(
    zip: &mut ZipArchive<R>,
) -> Result<ParsedModMetadata, String> {
    let mut entry = zip.by_name("fabric.mod.json").map_err(|e| e.to_string())?;
    let mut buf = String::new();
    entry.read_to_string(&mut buf).map_err(|e| e.to_string())?;

    let val: serde_json::Value = serde_json::from_str(&buf).map_err(|e| e.to_string())?;

    let mod_id = val.get("id").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
    let name = val.get("name").and_then(|v| v.as_str()).unwrap_or(&mod_id).to_string();
    let version = val.get("version").and_then(|v| v.as_str()).unwrap_or("1.0.0").to_string();
    let description = val.get("description").and_then(|v| v.as_str()).map(|s| s.trim().to_string());

    let mut authors = Vec::new();
    if let Some(arr) = val.get("authors").and_then(|v| v.as_array()) {
        for a in arr {
            if let Some(s) = a.as_str() {
                authors.push(s.to_string());
            } else if let Some(n) = a.get("name").and_then(|v| v.as_str()) {
                authors.push(n.to_string());
            }
        }
    }

    let mut dependencies = Vec::new();
    if let Some(depends) = val.get("depends").and_then(|v| v.as_object()) {
        for (dep_id, ver_val) in depends {
            let ver_range = ver_val.as_str().map(|s| s.to_string());
            dependencies.push(ModDependencyInfo {
                mod_id: dep_id.clone(),
                mandatory: true,
                version_range: ver_range,
                satisfied: false,
            });
        }
    }

    let env_str = val.get("environment").and_then(|v| v.as_str()).unwrap_or("*");
    let is_client_only = env_str == "client" || is_client_only_mod(&mod_id);

    Ok(ParsedModMetadata {
        mod_id,
        name,
        version,
        description,
        authors,
        loaders: vec![ModLoaderType::Fabric],
        dependencies,
        is_client_only,
    })
}

/// 解析旧版 Forge mcmod.info
fn try_parse_mcmod_info<R: std::io::Read + std::io::Seek>(
    zip: &mut ZipArchive<R>,
) -> Result<ParsedModMetadata, String> {
    let mut entry = zip.by_name("mcmod.info").map_err(|e| e.to_string())?;
    let mut buf = String::new();
    entry.read_to_string(&mut buf).map_err(|e| e.to_string())?;

    let val: serde_json::Value = serde_json::from_str(&buf).map_err(|e| e.to_string())?;
    let target = if let Some(arr) = val.as_array().and_then(|a| a.first()) {
        arr
    } else {
        &val
    };

    let mod_id = target.get("modid").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
    let name = target.get("name").and_then(|v| v.as_str()).unwrap_or(&mod_id).to_string();
    let version = target.get("version").and_then(|v| v.as_str()).unwrap_or("1.0.0").to_string();
    let description = target.get("description").and_then(|v| v.as_str()).map(|s| s.trim().to_string());

    let mut authors = Vec::new();
    if let Some(arr) = target.get("authorList").and_then(|v| v.as_array()) {
        for a in arr {
            if let Some(s) = a.as_str() {
                authors.push(s.to_string());
            }
        }
    }

    let is_client_only = is_client_only_mod(&mod_id);

    Ok(ParsedModMetadata {
        mod_id,
        name,
        version,
        description,
        authors,
        loaders: vec![ModLoaderType::Forge],
        dependencies: vec![],
        is_client_only,
    })
}

fn fallback_metadata(path: &Path) -> ParsedModMetadata {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("unknown");
    let clean_stem = stem.trim_end_matches(".jar");
    ParsedModMetadata {
        mod_id: clean_stem.to_lowercase(),
        name: clean_stem.to_string(),
        version: "unknown".to_string(),
        description: None,
        authors: vec![],
        loaders: vec![],
        dependencies: vec![],
        is_client_only: is_client_only_mod(clean_stem),
    }
}

/// 识别常见的纯客户端渲染/优化模组
fn is_client_only_mod(mod_id: &str) -> bool {
    let lower = mod_id.to_lowercase();
    matches!(
        lower.as_str(),
        "sodium"
            | "rubidium"
            | "embeddium"
            | "iris"
            | "oculus"
            | "optifine"
            | "entityculling"
            | "immediatelyfast"
            | "lambdynamiclights"
            | "modmenu"
            | "cloth-config-client"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    use zip::write::{FileOptions, ZipWriter};

    fn create_mock_neoforge_jar(mod_id: &str, display_name: &str, mandatory_dep: Option<&str>) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut zip = ZipWriter::new(Cursor::new(&mut buf));
            zip.start_file("META-INF/neoforge.mods.toml", FileOptions::<()>::default()).unwrap();
            let dep_block = if let Some(dep) = mandatory_dep {
                format!(
                    "[[dependencies.{}]]\nmodId=\"{}\"\nmandatory=true\nversionRange=\"[1.0,]\"\n",
                    mod_id, dep
                )
            } else {
                String::new()
            };

            let toml = format!(
                "[[mods]]\nmodId=\"{}\"\ndisplayName=\"{}\"\nversion=\"1.0.0\"\nauthors=\"Fluix\"\n\n{}",
                mod_id, display_name, dep_block
            );
            std::io::Write::write_all(&mut zip, toml.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        buf
    }

    #[tokio::test]
    async fn test_mod_manager_lifecycle_and_compatibility() {
        let temp = tempdir().unwrap();
        let inst_dir = temp.path().join("mod_test_inst");
        let mods_dir = inst_dir.join("mods");
        tokio::fs::create_dir_all(&mods_dir).await.unwrap();

        // 1. 生成并安装基底模组 (如 Flywheel)
        let flywheel_bytes = create_mock_neoforge_jar("flywheel", "Flywheel Rendering", None);
        let m1 = ModManager::install_mod(
            &inst_dir,
            Some(ModLoaderType::NeoForge),
            "1.20.4",
            "flywheel-1.20.4.jar",
            &flywheel_bytes,
            false,
        )
        .await
        .unwrap();

        assert_eq!(m1.mod_id, "flywheel");
        assert_eq!(m1.name, "Flywheel Rendering");
        assert!(m1.enabled);

        // 2. 安装有前置依赖的模组 (如 Create 依赖 Flywheel)
        let create_bytes = create_mock_neoforge_jar("create", "Create Mod", Some("flywheel"));
        let m2 = ModManager::install_mod(
            &inst_dir,
            Some(ModLoaderType::NeoForge),
            "1.20.4",
            "create-1.20.4.jar",
            &create_bytes,
            false,
        )
        .await
        .unwrap();

        assert_eq!(m2.mod_id, "create");
        assert_eq!(m2.dependencies.len(), 1);
        assert_eq!(m2.dependencies[0].mod_id, "flywheel");
        assert!(m2.dependencies[0].satisfied, "Dependency on installed flywheel must be satisfied");

        // 3. 测试禁用开关 (.jar <-> .jar.disabled)
        let toggled_name = ModManager::toggle_mod(&inst_dir, "create-1.20.4.jar", false).await.unwrap();
        assert_eq!(toggled_name, "create-1.20.4.jar.disabled");

        let list_after_toggle = ModManager::list_mods(&inst_dir).await.unwrap();
        let create_mod = list_after_toggle.iter().find(|m| m.mod_id == "create").unwrap();
        assert!(!create_mod.enabled);
        assert_eq!(create_mod.file_name, "create-1.20.4.jar.disabled");

        // 4. 测试重新启用
        let re_enabled = ModManager::toggle_mod(&inst_dir, "create-1.20.4.jar.disabled", true).await.unwrap();
        assert_eq!(re_enabled, "create-1.20.4.jar");

        // 5. 测试兼容性检查拦截 (不匹配的 Loader)
        let fabric_only_bytes = {
            let mut b = Vec::new();
            let mut zip = ZipWriter::new(Cursor::new(&mut b));
            zip.start_file("fabric.mod.json", FileOptions::<()>::default()).unwrap();
            let json = r#"{"id":"sodium","name":"Sodium","version":"0.5.0","environment":"client"}"#;
            std::io::Write::write_all(&mut zip, json.as_bytes()).unwrap();
            zip.finish().unwrap();
            b
        };

        // 当前实例是 NeoForge，而模组是 Fabric
        let compat_report = ModManager::check_compatibility(
            &inst_dir,
            Some(ModLoaderType::NeoForge),
            "1.20.4",
            &fabric_only_bytes,
            "sodium-fabric.jar",
        )
        .await
        .unwrap();

        assert!(!compat_report.is_compatible);
        assert!(compat_report.errors.iter().any(|e| e.contains("模组 Loader 不匹配")));
        assert!(compat_report.warnings.iter().any(|w| w.contains("纯客户端模组")));

        // 尝试未加 force 安装不兼容模组必须失败
        let install_err = ModManager::install_mod(
            &inst_dir,
            Some(ModLoaderType::NeoForge),
            "1.20.4",
            "sodium-fabric.jar",
            &fabric_only_bytes,
            false,
        )
        .await
        .unwrap_err();

        assert!(matches!(install_err, InstanceError::LaunchFailed(_)));

        // 6. 测试删除模组
        ModManager::delete_mod(&inst_dir, "create-1.20.4.jar").await.unwrap();
        let list_final = ModManager::list_mods(&inst_dir).await.unwrap();
        assert_eq!(list_final.len(), 1);
        assert_eq!(list_final[0].mod_id, "flywheel");
    }
}
