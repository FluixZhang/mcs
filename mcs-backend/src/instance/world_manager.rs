use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use tar::{Archive, Builder};
use tracing::info;

use crate::instance::types::InstanceError;

/// 世界存档组织格式类型
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorldFormatType {
    /// 原版/模组标准单体格式 (Vanilla / Modern Anvil: world/region, world/DIM-1, world/DIM1)
    UnifiedAnvil,
    /// Paper / Spigot / Bukkit 分离多世界格式 (world/, world_nether/DIM-1, world_the_end/DIM1)
    BukkitMultiWorld,
}

/// 维度详细元数据
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DimensionInfo {
    /// 维度唯一标识 (如 "minecraft:overworld", "minecraft:the_nether", "twilightforest:twilight_forest", "legacy:DIM7")
    pub id: String,
    /// 友好显示名称 (如 "主世界 (Overworld)", "下界 (The Nether)", "暮色森林 (The Twilight Forest)")
    pub name: String,
    /// 相对实例根目录的物理相对路径 (如 "world/region", "world/DIM-1", "world_nether/DIM-1", "world/dimensions/twilightforest/twilight_forest")
    pub relative_path: String,
    /// 是否为第三方模组扩展维度
    pub is_modded: bool,
    /// 该维度拥有的 .mca 区块文件数量 (region/*.mca)
    pub region_files_count: usize,
    /// 该维度实体区块数量 (entities/*.mca)
    pub entity_files_count: usize,
    /// 该维度占用的物理磁盘大小 (字节)
    pub total_size_bytes: u64,
}

/// 主世界与多维度综合视图
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorldOverview {
    pub level_name: String,
    pub format_type: WorldFormatType,
    pub seed: Option<i64>,
    pub game_time_ticks: Option<i64>,
    pub game_days: Option<i64>,
    pub total_world_size_bytes: u64,
    pub dimensions: Vec<DimensionInfo>,
}

/// 统一备份归档元数据
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupRecord {
    pub backup_id: String,
    pub file_name: String,
    pub file_size_bytes: u64,
    pub created_at: String,
    pub level_name: String,
    pub format_type: WorldFormatType,
    pub is_live_backup: bool,
    pub note: Option<String>,
}

pub struct WorldManager;

impl WorldManager {
    /// 1. 获取主世界信息与全维度扫描 (全面覆盖原版、Paper分离格式、现代模组与旧版数字维度)
    pub async fn get_world_overview<P: AsRef<Path>>(instance_dir: P) -> Result<WorldOverview, InstanceError> {
        let inst_p = instance_dir.as_ref();
        let level_name = parse_level_name_from_properties(inst_p).await.unwrap_or_else(|| "world".to_string());
        let world_dir = inst_p.join(&level_name);

        if !world_dir.exists() {
            return Ok(WorldOverview {
                level_name,
                format_type: WorldFormatType::UnifiedAnvil,
                seed: None,
                game_time_ticks: None,
                game_days: None,
                total_world_size_bytes: 0,
                dimensions: Vec::new(),
            });
        }

        // 解析 level.dat 获取 Seed 与游戏时间
        let (seed, game_time_ticks, game_days) = parse_level_dat(&world_dir.join("level.dat"));

        // 检测存档格式 (判断是否存在 Paper/Bukkit 的分离下界与末地)
        let format_type = detect_world_format(inst_p, &level_name);

        // 扫描所有维度
        let dimensions = scan_all_dimensions(inst_p, &level_name, format_type).await;

        let mut total_world_size_bytes = calculate_dir_size(&world_dir);
        if format_type == WorldFormatType::BukkitMultiWorld {
            let nether_p = inst_p.join(format!("{}_nether", level_name));
            if nether_p.exists() {
                total_world_size_bytes += calculate_dir_size(&nether_p);
            }
            let end_p = inst_p.join(format!("{}_the_end", level_name));
            if end_p.exists() {
                total_world_size_bytes += calculate_dir_size(&end_p);
            }
        }

        Ok(WorldOverview {
            level_name,
            format_type,
            seed,
            game_time_ticks,
            game_days,
            total_world_size_bytes,
            dimensions,
        })
    }

    /// 2. 独立重置指定维度 (仅删除该维度的 region, entities, poi 区块，保留主世界和其它维度)
    pub async fn reset_dimension<P: AsRef<Path>>(
        instance_dir: P,
        dimension_rel_path: &str,
    ) -> Result<usize, InstanceError> {
        let inst_p = instance_dir.as_ref();
        let target_dim_dir = inst_p.join(dimension_rel_path);

        if !target_dim_dir.exists() {
            return Err(InstanceError::NotFound(format!(
                "Dimension directory not found at {:?}",
                target_dim_dir
            )));
        }

        let mut deleted_files = 0;

        // 如果路径末尾就是 region 目录 (如 world/region)
        if target_dim_dir.file_name().and_then(|s| s.to_str()) == Some("region") {
            deleted_files += remove_chunk_files(&target_dim_dir).await?;
            // 尝试同时清理同级的 entities 与 poi
            if let Some(parent) = target_dim_dir.parent() {
                deleted_files += remove_chunk_files(&parent.join("entities")).await?;
                deleted_files += remove_chunk_files(&parent.join("poi")).await?;
            }
        } else {
            // 子维度目录：清理其下的 region, poi, entities
            deleted_files += remove_chunk_files(&target_dim_dir.join("region")).await?;
            deleted_files += remove_chunk_files(&target_dim_dir.join("entities")).await?;
            deleted_files += remove_chunk_files(&target_dim_dir.join("poi")).await?;
        }

        info!(
            "Successfully reset dimension at '{}' (deleted {} chunk files).",
            dimension_rel_path, deleted_files
        );

        Ok(deleted_files)
    }

    /// 3. 创建统一世界备份 (兼容 Paper 分离世界：一并完整归档主世界、下界与末地)
    pub async fn create_backup<P: AsRef<Path>>(
        instance_dir: P,
        is_live: bool,
        note: Option<&str>,
    ) -> Result<BackupRecord, InstanceError> {
        let inst_p = instance_dir.as_ref();
        let level_name = parse_level_name_from_properties(inst_p).await.unwrap_or_else(|| "world".to_string());
        let world_dir = inst_p.join(&level_name);

        if !world_dir.exists() {
            return Err(InstanceError::NotFound(format!(
                "World directory '{}' does not exist in instance",
                level_name
            )));
        }

        let format_type = detect_world_format(inst_p, &level_name);

        let backups_dir = inst_p.join("backups");
        if !backups_dir.exists() {
            tokio::fs::create_dir_all(&backups_dir).await.map_err(InstanceError::Io)?;
        }

        let now_ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let backup_id = format!("backup_{}", now_ts);
        let file_name = format!("{}.tar.gz", backup_id);
        let archive_path = backups_dir.join(&file_name);

        let archive_file = File::create(&archive_path).map_err(InstanceError::Io)?;
        let enc = GzEncoder::new(archive_file, Compression::fast());
        let mut tar = Builder::new(enc);

        // 1. 打包主世界目录
        tar.append_dir_all(&level_name, &world_dir).map_err(InstanceError::Io)?;

        // 2. 若为 Paper / Spigot 分离世界，连同 world_nether 与 world_the_end 一同打包
        if format_type == WorldFormatType::BukkitMultiWorld {
            let nether_dir = inst_p.join(format!("{}_nether", level_name));
            if nether_dir.exists() {
                tar.append_dir_all(format!("{}_nether", level_name), &nether_dir).map_err(InstanceError::Io)?;
            }
            let end_dir = inst_p.join(format!("{}_the_end", level_name));
            if end_dir.exists() {
                tar.append_dir_all(format!("{}_the_end", level_name), &end_dir).map_err(InstanceError::Io)?;
            }
        }

        // 3. 一并归档 server.properties 保证配置一致性
        let props_path = inst_p.join("server.properties");
        if props_path.exists() {
            tar.append_path_with_name(&props_path, "server.properties").map_err(InstanceError::Io)?;
        }

        tar.finish().map_err(InstanceError::Io)?;

        let meta = tokio::fs::metadata(&archive_path).await.map_err(InstanceError::Io)?;
        let file_size_bytes = meta.len();

        let record = BackupRecord {
            backup_id: backup_id.clone(),
            file_name: file_name.clone(),
            file_size_bytes,
            created_at: format!("{}", now_ts),
            level_name: level_name.clone(),
            format_type,
            is_live_backup: is_live,
            note: note.map(|s| s.to_string()),
        };

        // 将元数据写入 backups/{backup_id}.json
        let meta_json_path = backups_dir.join(format!("{}.json", backup_id));
        let json_str = serde_json::to_string_pretty(&record).map_err(|e| InstanceError::LaunchFailed(e.to_string()))?;
        tokio::fs::write(&meta_json_path, json_str).await.map_err(InstanceError::Io)?;

        info!(
            "Created unified backup '{}' (size: {}, format: {:?}, live: {})",
            file_name,
            crate::foundation_cache::format_bytes(file_size_bytes),
            format_type,
            is_live
        );

        Ok(record)
    }

    /// 4. 列出所有已知备份归档
    pub async fn list_backups<P: AsRef<Path>>(instance_dir: P) -> Result<Vec<BackupRecord>, InstanceError> {
        let backups_dir = instance_dir.as_ref().join("backups");
        if !backups_dir.exists() {
            return Ok(Vec::new());
        }

        let mut read = tokio::fs::read_dir(&backups_dir).await.map_err(InstanceError::Io)?;
        let mut list = Vec::new();

        while let Some(entry) = read.next_entry().await.map_err(InstanceError::Io)? {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json") {
                if let Ok(content) = tokio::fs::read_to_string(&p).await {
                    if let Ok(record) = serde_json::from_str::<BackupRecord>(&content) {
                        list.push(record);
                    }
                }
            }
        }

        list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(list)
    }

    /// 5. 安全回滚指定备份 (解压并原子覆写主世界及分离世界目录)
    pub async fn restore_backup<P: AsRef<Path>>(
        instance_dir: P,
        backup_id: &str,
    ) -> Result<(), InstanceError> {
        let inst_p = instance_dir.as_ref();
        let backups_dir = inst_p.join("backups");
        let archive_path = backups_dir.join(format!("{}.tar.gz", backup_id));

        if !archive_path.exists() {
            return Err(InstanceError::NotFound(format!(
                "Backup archive not found at {:?}",
                archive_path
            )));
        }

        let level_name = parse_level_name_from_properties(inst_p).await.unwrap_or_else(|| "world".to_string());
        let current_world = inst_p.join(&level_name);
        let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
        let temp_old_world = inst_p.join(format!(".tmp_old_world_{}", now_ms));

        // 备份当前状态作为安全垫
        if current_world.exists() {
            tokio::fs::rename(&current_world, &temp_old_world).await.map_err(InstanceError::Io)?;
        }

        // 解包
        let file = File::open(&archive_path).map_err(InstanceError::Io)?;
        let tar_gz = GzDecoder::new(file);
        let mut archive = Archive::new(tar_gz);

        match archive.unpack(inst_p) {
            Ok(_) => {
                if temp_old_world.exists() {
                    let _ = tokio::fs::remove_dir_all(&temp_old_world).await;
                }
                info!("Successfully restored backup '{}' into instance.", backup_id);
                Ok(())
            }
            Err(e) => {
                if temp_old_world.exists() {
                    let _ = tokio::fs::rename(&temp_old_world, &current_world).await;
                }
                Err(InstanceError::Io(e))
            }
        }
    }
}

/// 探测世界存档组织格式 (Vanilla vs Paper / Spigot)
fn detect_world_format(instance_dir: &Path, level_name: &str) -> WorldFormatType {
    let nether_split = instance_dir.join(format!("{}_nether", level_name));
    let end_split = instance_dir.join(format!("{}_the_end", level_name));

    if nether_split.exists() || end_split.exists() {
        WorldFormatType::BukkitMultiWorld
    } else {
        WorldFormatType::UnifiedAnvil
    }
}

/// 扫描所有维度 (跨格式全量覆盖)
async fn scan_all_dimensions(
    instance_dir: &Path,
    level_name: &str,
    format_type: WorldFormatType,
) -> Vec<DimensionInfo> {
    let mut dims = Vec::new();
    let world_dir = instance_dir.join(level_name);

    // 1. 主世界 (Overworld)
    let region_dir = world_dir.join("region");
    if region_dir.exists() {
        let (r_count, e_count, size) = scan_dimension_stats(&world_dir, "region").await;
        dims.push(DimensionInfo {
            id: "minecraft:overworld".to_string(),
            name: "主世界 (Overworld)".to_string(),
            relative_path: format!("{}/region", level_name),
            is_modded: false,
            region_files_count: r_count,
            entity_files_count: e_count,
            total_size_bytes: size,
        });
    }

    // 2. 下界 (The Nether)
    match format_type {
        WorldFormatType::UnifiedAnvil => {
            let nether_dir = world_dir.join("DIM-1");
            if nether_dir.exists() {
                let (r_count, e_count, size) = scan_dimension_stats(&nether_dir, "region").await;
                dims.push(DimensionInfo {
                    id: "minecraft:the_nether".to_string(),
                    name: "下界 (The Nether)".to_string(),
                    relative_path: format!("{}/DIM-1", level_name),
                    is_modded: false,
                    region_files_count: r_count,
                    entity_files_count: e_count,
                    total_size_bytes: size,
                });
            }
        }
        WorldFormatType::BukkitMultiWorld => {
            let split_nether = instance_dir.join(format!("{}_nether/DIM-1", level_name));
            if split_nether.exists() {
                let (r_count, e_count, size) = scan_dimension_stats(&split_nether, "region").await;
                dims.push(DimensionInfo {
                    id: "minecraft:the_nether".to_string(),
                    name: "下界 (Paper/Spigot 分离)".to_string(),
                    relative_path: format!("{}_nether/DIM-1", level_name),
                    is_modded: false,
                    region_files_count: r_count,
                    entity_files_count: e_count,
                    total_size_bytes: size,
                });
            }
        }
    }

    // 3. 末地 (The End)
    match format_type {
        WorldFormatType::UnifiedAnvil => {
            let end_dir = world_dir.join("DIM1");
            if end_dir.exists() {
                let (r_count, e_count, size) = scan_dimension_stats(&end_dir, "region").await;
                dims.push(DimensionInfo {
                    id: "minecraft:the_end".to_string(),
                    name: "末地 (The End)".to_string(),
                    relative_path: format!("{}/DIM1", level_name),
                    is_modded: false,
                    region_files_count: r_count,
                    entity_files_count: e_count,
                    total_size_bytes: size,
                });
            }
        }
        WorldFormatType::BukkitMultiWorld => {
            let split_end = instance_dir.join(format!("{}_the_end/DIM1", level_name));
            if split_end.exists() {
                let (r_count, e_count, size) = scan_dimension_stats(&split_end, "region").await;
                dims.push(DimensionInfo {
                    id: "minecraft:the_end".to_string(),
                    name: "末地 (Paper/Spigot 分离)".to_string(),
                    relative_path: format!("{}_the_end/DIM1", level_name),
                    is_modded: false,
                    region_files_count: r_count,
                    entity_files_count: e_count,
                    total_size_bytes: size,
                });
            }
        }
    }

    // 4. 现代模组自定义维度 (world/dimensions/{namespace}/{dimension_name})
    let dimensions_parent = world_dir.join("dimensions");
    if dimensions_parent.exists() {
        if let Ok(mut ns_read) = tokio::fs::read_dir(&dimensions_parent).await {
            while let Ok(Some(ns_entry)) = ns_read.next_entry().await {
                if ns_entry.file_type().await.map(|t| t.is_dir()).unwrap_or(false) {
                    let ns_name = ns_entry.file_name().to_string_lossy().to_string();
                    let ns_path = ns_entry.path();

                    if let Ok(mut dim_read) = tokio::fs::read_dir(&ns_path).await {
                        while let Ok(Some(dim_entry)) = dim_read.next_entry().await {
                            if dim_entry.file_type().await.map(|t| t.is_dir()).unwrap_or(false) {
                                let dim_name = dim_entry.file_name().to_string_lossy().to_string();
                                let dim_path = dim_entry.path();
                                let (r_count, e_count, size) = scan_dimension_stats(&dim_path, "region").await;

                                let dim_id = format!("{}:{}", ns_name, dim_name);
                                let friendly_name = format_modded_dimension_name(&ns_name, &dim_name);
                                let rel_path = format!("{}/dimensions/{}/{}", level_name, ns_name, dim_name);

                                dims.push(DimensionInfo {
                                    id: dim_id,
                                    name: friendly_name,
                                    relative_path: rel_path,
                                    is_modded: true,
                                    region_files_count: r_count,
                                    entity_files_count: e_count,
                                    total_size_bytes: size,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // 5. 旧版模组数字维度 (world/DIM{id}，如 1.12.2 暮色 DIM7)
    if let Ok(mut root_read) = tokio::fs::read_dir(&world_dir).await {
        while let Ok(Some(entry)) = root_read.next_entry().await {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("DIM") && name != "DIM-1" && name != "DIM1" {
                if entry.file_type().await.map(|t| t.is_dir()).unwrap_or(false) {
                    let p = entry.path();
                    let (r_count, e_count, size) = scan_dimension_stats(&p, "region").await;
                    let friendly_name = match name.as_str() {
                        "DIM7" => "暮色森林 (Twilight Forest 1.12)".to_string(),
                        "DIM-28" => "月球 (Moon / Galacticraft)".to_string(),
                        "DIM-29" => "火星 (Mars / Galacticraft)".to_string(),
                        other => format!("旧版数字维度 ({})", other),
                    };

                    dims.push(DimensionInfo {
                        id: format!("legacy:{}", name),
                        name: friendly_name,
                        relative_path: format!("{}/{}", level_name, name),
                        is_modded: true,
                        region_files_count: r_count,
                        entity_files_count: e_count,
                        total_size_bytes: size,
                    });
                }
            }
        }
    }

    dims
}

/// 格式化模组维度友好展示名称 (专门支持暮色森林、天境等经典模组)
fn format_modded_dimension_name(namespace: &str, dim_name: &str) -> String {
    match (namespace, dim_name) {
        ("twilightforest", "twilight_forest") => "暮色森林 (The Twilight Forest)".to_string(),
        ("aether", "the_aether") => "天境 (The Aether)".to_string(),
        ("undergarden", "undergarden") => "深园 (The Undergarden)".to_string(),
        ("blue_skies", "everbright") => "永昼之地 (Everbright)".to_string(),
        ("blue_skies", "everdawn") => "永夜之地 (Everdawn)".to_string(),
        ("deep_dark", "otherside") => "深暗之域 (The Otherside)".to_string(),
        (ns, d) => format!("模组维度 ({}:{})", ns, d),
    }
}

/// 扫描维度下的区块统计 (region/*.mca 与 entities/*.mca)
async fn scan_dimension_stats(dim_root: &Path, region_sub: &str) -> (usize, usize, u64) {
    let region_dir = dim_root.join(region_sub);
    let mut region_count = 0;
    let mut total_size = 0;

    if region_dir.exists() {
        if let Ok(mut read) = tokio::fs::read_dir(&region_dir).await {
            while let Ok(Some(entry)) = read.next_entry().await {
                if entry.path().extension().and_then(|s| s.to_str()) == Some("mca") {
                    region_count += 1;
                    if let Ok(m) = entry.metadata().await {
                        total_size += m.len();
                    }
                }
            }
        }
    }

    let entities_dir = dim_root.join("entities");
    let mut entity_count = 0;
    if entities_dir.exists() {
        if let Ok(mut read) = tokio::fs::read_dir(&entities_dir).await {
            while let Ok(Some(entry)) = read.next_entry().await {
                if entry.path().extension().and_then(|s| s.to_str()) == Some("mca") {
                    entity_count += 1;
                    if let Ok(m) = entry.metadata().await {
                        total_size += m.len();
                    }
                }
            }
        }
    }

    (region_count, entity_count, total_size)
}

/// 递归清理指定文件夹下的所有 .mca 文件
async fn remove_chunk_files(dir: &Path) -> Result<usize, InstanceError> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut deleted = 0;
    let mut read = tokio::fs::read_dir(dir).await.map_err(InstanceError::Io)?;
    while let Some(entry) = read.next_entry().await.map_err(InstanceError::Io)? {
        let p = entry.path();
        if p.is_file() {
            tokio::fs::remove_file(&p).await.map_err(InstanceError::Io)?;
            deleted += 1;
        }
    }
    Ok(deleted)
}

fn calculate_dir_size(dir: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut stack = vec![dir.to_path_buf()];

    while let Some(current) = stack.pop() {
        if let Ok(entries) = std::fs::read_dir(&current) {
            for entry in entries.flatten() {
                if let Ok(m) = entry.metadata() {
                    if m.is_dir() {
                        stack.push(entry.path());
                    } else {
                        total += m.len();
                    }
                }
            }
        }
    }
    total
}

/// 解析 level.dat (读取种子与 DayTime)
fn parse_level_dat(path: &Path) -> (Option<i64>, Option<i64>, Option<i64>) {
    if !path.exists() {
        return (None, None, None);
    }

    let file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return (None, None, None),
    };

    let mut gz = GzDecoder::new(file);
    let mut bytes = Vec::new();
    if gz.read_to_end(&mut bytes).is_err() {
        return (None, None, None);
    }

    let seed = find_nbt_long(&bytes, "RandomSeed");
    let day_time = find_nbt_long(&bytes, "DayTime");
    let game_days = day_time.map(|t| t / 24000);

    (seed, day_time, game_days)
}

fn find_nbt_long(bytes: &[u8], key: &str) -> Option<i64> {
    let key_bytes = key.as_bytes();
    let mut i = 0;
    while i + 3 + key_bytes.len() + 8 <= bytes.len() {
        if bytes[i] == 0x04 {
            let name_len = u16::from_be_bytes([bytes[i + 1], bytes[i + 2]]) as usize;
            if name_len == key_bytes.len() && &bytes[i + 3..i + 3 + name_len] == key_bytes {
                let val_start = i + 3 + name_len;
                let val_bytes: [u8; 8] = bytes[val_start..val_start + 8].try_into().ok()?;
                return Some(i64::from_be_bytes(val_bytes));
            }
        }
        i += 1;
    }
    None
}

async fn parse_level_name_from_properties(instance_dir: &Path) -> Option<String> {
    let props = instance_dir.join("server.properties");
    if let Ok(content) = tokio::fs::read_to_string(props).await {
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('#') || trimmed.starts_with('!') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim() == "level-name" {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_world_manager_all_formats_and_dimensions() {
        let temp = tempdir().unwrap();
        let inst_dir = temp.path().join("world_all_test_inst");
        let world_dir = inst_dir.join("world");
        tokio::fs::create_dir_all(&world_dir).await.unwrap();

        // 1. 模拟生成原版主世界
        tokio::fs::create_dir_all(world_dir.join("region")).await.unwrap();
        tokio::fs::write(world_dir.join("region/r.0.0.mca"), b"FAKE_REGION_DATA_OVERWORLD").await.unwrap();

        // 2. 模拟生成现代模组维度 (暮色森林 + 天境)
        let twilight_region = world_dir.join("dimensions/twilightforest/twilight_forest/region");
        tokio::fs::create_dir_all(&twilight_region).await.unwrap();
        tokio::fs::write(twilight_region.join("r.0.0.mca"), b"FAKE_TWILIGHT_CHUNK").await.unwrap();

        let aether_region = world_dir.join("dimensions/aether/the_aether/region");
        tokio::fs::create_dir_all(&aether_region).await.unwrap();
        tokio::fs::write(aether_region.join("r.0.0.mca"), b"FAKE_AETHER_CHUNK").await.unwrap();

        // 3. 模拟生成经典旧版数字维度 (DIM7)
        let legacy_dim_region = world_dir.join("DIM7/region");
        tokio::fs::create_dir_all(&legacy_dim_region).await.unwrap();
        tokio::fs::write(legacy_dim_region.join("r.0.0.mca"), b"FAKE_LEGACY_DIM7_CHUNK").await.unwrap();

        // 4. 模拟 Paper/Spigot 分离世界 (world_nether, world_the_end)
        let nether_split = inst_dir.join("world_nether/DIM-1/region");
        tokio::fs::create_dir_all(&nether_split).await.unwrap();
        tokio::fs::write(nether_split.join("r.0.0.mca"), b"FAKE_PAPER_NETHER").await.unwrap();

        let end_split = inst_dir.join("world_the_end/DIM1/region");
        tokio::fs::create_dir_all(&end_split).await.unwrap();
        tokio::fs::write(end_split.join("r.0.0.mca"), b"FAKE_PAPER_END").await.unwrap();

        // 5. 扫描全维度视图
        let overview = WorldManager::get_world_overview(&inst_dir).await.unwrap();
        assert_eq!(overview.format_type, WorldFormatType::BukkitMultiWorld);
        assert_eq!(overview.dimensions.len(), 6); // Overworld, Paper Nether, Paper End, Twilight Forest, Aether, Legacy DIM7

        assert!(overview.dimensions.iter().any(|d| d.id == "twilightforest:twilight_forest" && d.is_modded));
        assert!(overview.dimensions.iter().any(|d| d.id == "aether:the_aether" && d.is_modded));
        assert!(overview.dimensions.iter().any(|d| d.id == "legacy:DIM7" && d.is_modded));
        assert!(overview.dimensions.iter().any(|d| d.id == "minecraft:the_nether"));
        assert!(overview.dimensions.iter().any(|d| d.id == "minecraft:the_end"));

        // 6. 测试多世界完整归档与备份
        let backup = WorldManager::create_backup(&inst_dir, false, Some("Full Multi-World Backup")).await.unwrap();
        assert_eq!(backup.format_type, WorldFormatType::BukkitMultiWorld);

        // 7. 测试重置现代暮色维度
        let deleted = WorldManager::reset_dimension(&inst_dir, "world/dimensions/twilightforest/twilight_forest").await.unwrap();
        assert_eq!(deleted, 1);

        let overview_after = WorldManager::get_world_overview(&inst_dir).await.unwrap();
        let twilight_after = overview_after.dimensions.iter().find(|d| d.id == "twilightforest:twilight_forest").unwrap();
        assert_eq!(twilight_after.region_files_count, 0);

        // 8. 测试回滚后所有维度 (包含暮色森林) 完整复原
        WorldManager::restore_backup(&inst_dir, &backup.backup_id).await.unwrap();
        let overview_restored = WorldManager::get_world_overview(&inst_dir).await.unwrap();
        let twilight_restored = overview_restored.dimensions.iter().find(|d| d.id == "twilightforest:twilight_forest").unwrap();
        assert_eq!(twilight_restored.region_files_count, 1, "Twilight Forest dimension restored");
    }
}
