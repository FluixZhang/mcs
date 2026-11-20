//! CRC-read every member of root and declared nested JARs within shared budgets.
//! Undeclared embedded archives are opaque payloads, not recursively interpreted.
use super::*;
use crate::modmeta::{self, ModEnvironment};
use sha2::{Digest, Sha512};
use std::collections::HashSet;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use super::super::staging::QuotaReservation;
use crate::instance::manager::{open_directory_nofollow, open_relative, require_single_link_regular};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

/// The parent descriptor outlives both unlink and quota release. Every on-disk
/// inspection copy, including nested JARs, owns its own peak-byte reservation.
struct Snapshot {
    file: Option<tempfile::NamedTempFile>,
    reservation: Option<QuotaReservation>,
    _parent: File,
}

impl Snapshot {
    fn new_in(parent: &File, bytes: u64) -> Result<Self, String> {
        let reservation = QuotaReservation::try_reserve(bytes)?;
        let parent = parent.try_clone().map_err(|e| e.to_string())?;
        let directory = format!("/proc/self/fd/{}", parent.as_raw_fd());
        let file = tempfile::NamedTempFile::new_in(directory).map_err(|e| e.to_string())?;
        let snapshot = Self { file: Some(file), reservation: Some(reservation), _parent: parent };
        require_single_link_regular(snapshot.file.as_ref().expect("live snapshot").as_file()).map_err(|e| e.to_string())?;
        Ok(snapshot)
    }

    fn path(&self) -> &Path { self.file.as_ref().expect("live snapshot").path() }
    fn as_file_mut(&mut self) -> &mut File { self.file.as_mut().expect("live snapshot").as_file_mut() }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            // An unexpected additional hardlink can retain bytes even if our
            // own directory entry unlinks successfully. Do not release on doubt.
            let identity = require_single_link_regular(file.as_file());
            let cleanup = file.close();
            if let Err(error) = cleanup.and(identity) {
                if let Some(reservation) = self.reservation.take() {
                    let retained_bytes = reservation.take();
                    tracing::warn!(%error, retained_bytes, "validation snapshot cleanup unverified; retaining staging quota until restart reconciliation");
                }
            }
        }
        // Only a successful close/unlink drops the live reservation normally.
        // _parent is still open here, so /proc/self/fd/... cannot expire early.
    }
}

/// Only the explicit /proc/self/fd/N staging capability may traverse a symlink.
/// Ordinary test/staging paths are opened component-by-component without links.
fn pin_source_parent(path: &Path) -> Result<File, String> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let is_pinned = parent.strip_prefix("/proc/self/fd").ok().is_some_and(|rest| {
        let text = rest.as_os_str().to_str().unwrap_or("");
        !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) && text.parse::<i32>().is_ok()
    });
    let file = if is_pinned {
        OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(parent)
    } else {
        open_directory_nofollow(parent)
    }.map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
        return Err("校验快照需要当前用户拥有的私有 staging 父目录".into());
    }
    Ok(file)
}

const MAX_EXPANDED_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_METADATA_TOTAL: u64 = 64 * 1024 * 1024;
const MAX_NESTED_BYTES: u64 = 32 * 1024 * 1024;
const MAX_MEMBERS: usize = 100_000;
const MAX_NESTED: usize = 256;

pub(super) struct InspectionBudget {
    input: u64,
    expanded: u64,
    metadata: u64,
    members: usize,
    nested: usize,
}
impl Default for InspectionBudget {
    fn default() -> Self {
        Self { input: 0, expanded: 0, metadata: 0, members: 0, nested: 0 }
    }
}

fn charge(used: &mut u64, count: u64, limit: u64, label: &str) -> Result<(), String> {
    *used = used.checked_add(count).ok_or_else(|| format!("{label}字节数溢出"))?;
    if *used > limit { return Err(format!("{label}超过预算 {limit} 字节")); }
    Ok(())
}

fn same_file(before: &Metadata, after: &Metadata) -> bool {
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() { return false; }
    #[cfg(unix)] {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != after.dev() || before.ino() != after.ino()
            || before.ctime() != after.ctime() || before.ctime_nsec() != after.ctime_nsec() { return false; }
    }
    true
}

/// Streams to a private snapshot while hashing; bounds are charged on actual
/// bytes, and growth/truncation or a changed file identity invalidates the result.
fn snapshot(path: &Path, budget: &mut InspectionBudget) -> Result<(Snapshot, u64, String, String), String> {
    let parent = pin_source_parent(path)?;
    let name = path.file_name().ok_or("暂存源文件名缺失")?;
    let mut input = open_relative(&parent, name, libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .map_err(|e| e.to_string())?;
    require_single_link_regular(&input).map_err(|e| e.to_string())?;
    let before = input.metadata().map_err(|e| e.to_string())?;
    if before.len() > MAX_SINGLE_FILE_BYTES { return Err("文件超过 256 MiB".into()); }
    let source_path = std::path::PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd())).join(name);
    let mut output = Snapshot::new_in(&parent, before.len())?;
    let mut sha1 = sha1::Sha1::new();
    let mut sha512 = Sha512::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let remaining = MAX_SINGLE_FILE_BYTES.saturating_sub(size)
            .min(MAX_PLAN_TOTAL_BYTES.saturating_sub(budget.input)).min(before.len().saturating_sub(size));
        let want = buffer.len().min(remaining.saturating_add(1) as usize);
        let n = match input.read(&mut buffer[..want]) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            other => other.map_err(|e| e.to_string())?,
        };
        if n == 0 { break; }
        charge(&mut size, n as u64, MAX_SINGLE_FILE_BYTES, "单文件")?;
        charge(&mut budget.input, n as u64, MAX_PLAN_TOTAL_BYTES, "计划")?;
        if size > before.len() { return Err("校验期间文件增长".into()); }
        sha1.update(&buffer[..n]); sha512.update(&buffer[..n]);
        output.as_file_mut().write_all(&buffer[..n]).map_err(|e| e.to_string())?;
    }
    require_single_link_regular(&input).map_err(|e| e.to_string())?;
    let after = input.metadata().map_err(|e| e.to_string())?;
    let path_after = std::fs::symlink_metadata(&source_path).map_err(|e| e.to_string())?;
    if size != before.len() || !same_file(&before, &after) || !same_file(&after, &path_after) || !path_after.is_file() || path_after.nlink() != 1 {
        return Err("校验期间文件发生变化".into());
    }
    output.as_file_mut().flush().map_err(|e| e.to_string())?;
    Ok((output, size, format!("{:x}", sha1.finalize()), format!("{:x}", sha512.finalize())))
}

fn metadata_entry(name: &str) -> bool {
    matches!(name, "fabric.mod.json" | "quilt.mod.json" | "META-INF/mods.toml"
        | "META-INF/neoforge.mods.toml" | "mcmod.info" | "META-INF/MANIFEST.MF"
        | "META-INF/jarjar/metadata.json")
}

/// An EOF-probe read is deliberately performed after the expected last byte:
/// zip checks CRC at EOF; checking only the central directory is insufficient.
fn crc_members<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, budget: &mut InspectionBudget) -> Result<(), String> {
    if archive.len() > MAX_MEMBERS.saturating_sub(budget.members) { return Err("ZIP 成员数量超过预算".into()); }
    let mut names = HashSet::new();
    let mut buffer = [0u8; 64 * 1024];
    for index in 0..archive.len() {
        budget.members += 1;
        let mut member = archive.by_index(index).map_err(|e| format!("ZIP 成员无效: {e}"))?;
        if !names.insert(member.name().to_owned()) { return Err(format!("ZIP 成员重名: {}", member.name())); }
        let is_metadata = metadata_entry(member.name());
        let declared = member.size();
        if declared > MAX_EXPANDED_BYTES.saturating_sub(budget.expanded) { return Err("ZIP 解压字节数超过预算".into()); }
        if is_metadata && (declared > modmeta::MAX_MOD_METADATA_BYTES || declared > MAX_METADATA_TOTAL.saturating_sub(budget.metadata)) {
            return Err(format!("元数据 {} 超过读取预算", member.name()));
        }
        let mut read = 0u64;
        loop {
            // At most remaining declared bytes + one probe; no unbounded inflate.
            let want = buffer.len().min(declared.saturating_sub(read).saturating_add(1) as usize);
            let count = match member.read(&mut buffer[..want]) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    // Conservatively charge the requested output on decoder failure.
                    budget.expanded = budget.expanded.saturating_add(want as u64);
                    if is_metadata { budget.metadata = budget.metadata.saturating_add(want as u64); }
                    return Err(format!("ZIP CRC/解压校验失败: {e}"));
                }
                Ok(count) => count,
            };
            charge(&mut budget.expanded, count as u64, MAX_EXPANDED_BYTES, "ZIP 解压")?;
            if is_metadata { charge(&mut budget.metadata, count as u64, MAX_METADATA_TOTAL, "元数据")?; }
            read += count as u64;
            if read > declared { return Err("ZIP 成员实际大小超过声明".into()); }
            if count == 0 { break; }
        }
        if read != declared { return Err("ZIP 成员被截断".into()); }
    }
    Ok(())
}

// The shared display parser tolerates malformed relation shapes. Validation
// must not turn a numeric/object predicate into an unconstrained dependency.
fn check_relation_shapes<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, metadata: &ModMetadata, languages: &mut Vec<(String, String)>) -> Result<(), String> {
    if metadata.descriptor.as_deref() == Some("fabric.mod.json") {
        let bytes = modmeta::read_bounded_entry(archive, "fabric.mod.json").ok_or("Fabric 描述文件读取失败")?;
        let value = modmeta::parse_fabric_mod_json(&bytes).ok_or("Fabric 描述文件无效")?;
        for key in ["depends", "breaks", "conflicts"] {
            if let Some(relations) = value.get(key) {
                let map = relations.as_object().ok_or_else(|| format!("Fabric {key} 必须为对象"))?;
                if map.len() > 2048 { return Err(format!("Fabric {key} 声明超过预算")); }
                for (id, predicate) in map {
                    let valid = predicate.as_str().is_some_and(|s| !s.trim().is_empty())
                        || predicate.as_array().is_some_and(|parts| !parts.is_empty() && parts.iter().all(|p| p.as_str().is_some_and(|s| !s.trim().is_empty())));
                    if id.is_empty() || !valid { return Err(format!("Fabric {key}.{id} 约束格式无效")); }
                }
            }
        }
        if let Some(provides) = value.get("provides") {
            if !provides.as_array().is_some_and(|ids| ids.len() <= 2048 && ids.iter().all(|id| id.as_str().is_some_and(|s| !s.trim().is_empty()))) {
                return Err("Fabric provides 声明无效或超过预算".into());
            }
        }
        if let Some(jars) = value.get("jars") {
            if !jars.as_array().is_some_and(|jars| jars.len() <= MAX_NESTED && jars.iter().all(|j| j.get("file").and_then(serde_json::Value::as_str).is_some_and(|s| !s.is_empty()))) {
                return Err("Fabric jars 声明无效或超过预算".into());
            }
        }
    }
    if let Some(descriptor) = metadata.descriptor.as_deref().filter(|s| s.ends_with(".toml")) {
        let bytes = modmeta::read_bounded_entry(archive, descriptor).ok_or("Forge 描述文件读取失败")?;
        let text = std::str::from_utf8(&bytes).map_err(|_| "Forge 描述文件不是 UTF-8")?;
        let value: toml::Value = toml::from_str(text).map_err(|e| format!("Forge 描述文件无效: {e}"))?;
        if let Some(loader) = value.get("modLoader") {
            let loader = loader.as_str().filter(|s| !s.is_empty()).ok_or("modLoader 格式无效")?;
            let range = value.get("loaderVersion").and_then(toml::Value::as_str).filter(|s| !s.is_empty()).ok_or("loaderVersion 缺失或格式无效")?;
            let requirement = (loader.to_owned(), range.to_owned());
            if !languages.contains(&requirement) { languages.push(requirement); }
        }
        if let Some(deps) = value.get("dependencies") {
            let table = deps.as_table().ok_or("Forge dependencies 必须为表")?;
            let mut count = 0;
            for entries in table.values() {
                let entries = entries.as_array().ok_or("Forge dependencies 子项必须为数组")?;
                count += entries.len();
                if count > 2048 { return Err("Forge 依赖声明超过预算".into()); }
                for dep in entries {
                    if dep.get("modId").and_then(toml::Value::as_str).is_none_or(|s| s.is_empty()) {
                        return Err("Forge 依赖缺少 modId".into());
                    }
                    for key in ["versionRange", "side", "type"] {
                        if dep.get(key).is_some_and(|v| v.as_str().is_none_or(|s| s.is_empty())) {
                            return Err(format!("Forge 依赖 {key} 格式无效"));
                        }
                    }
                    if dep.get("mandatory").is_some_and(|v| v.as_bool().is_none()) { return Err("Forge mandatory 格式无效".into()); }
                    if let Some(kind) = dep.get("type").and_then(toml::Value::as_str) {
                        if !matches!(kind.to_ascii_lowercase().as_str(), "required" | "optional" | "incompatible" | "discouraged") { return Err("Forge 依赖类型不受支持".into()); }
                    } else if dep.get("mandatory").is_none() { return Err("Forge 依赖缺少 required/mandatory 事实".into()); }
                    if dep.get("side").and_then(toml::Value::as_str).is_some_and(|s| !matches!(s.to_ascii_uppercase().as_str(), "BOTH" | "CLIENT" | "SERVER")) {
                        return Err("Forge 依赖 side 无效".into());
                    }
                }
            }
        }
    }
    Ok(())
}
// Bound the central directory before ZipArchive allocates its index. Some ZIP
// readers collapse duplicate names in that index; reject duplicates beforehand.
// ZIP64 and multi-disk layouts are deliberately unsupported here.
pub(crate) fn preflight_directory(file: &mut (impl Read + Seek), remaining_members: usize) -> Result<(), String> {
    let length = file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    let tail_len = length.min(65_557) as usize;
    if tail_len < 22 { return Err("ZIP 缺少目录结束记录".into()); }
    file.seek(SeekFrom::End(-(tail_len as i64))).map_err(|e| e.to_string())?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail).map_err(|e| e.to_string())?;
    let u16_at = |bytes: &[u8], offset: usize| u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
    let u32_at = |bytes: &[u8], offset: usize| u32::from_le_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]]);
    let end = (0..=tail.len() - 22).rev().find(|offset| {
        tail[*offset..*offset + 4] == *b"PK\x05\x06"
            && *offset + 22 + u16_at(&tail, *offset + 20) as usize == tail.len()
    }).ok_or("ZIP 结束记录无效或含尾随数据")?;
    let eocd = &tail[end..];
    let count = u16_at(eocd, 10) as usize;
    let size = u32_at(eocd, 12) as u64;
    let offset = u32_at(eocd, 16) as u64;
    if u16_at(eocd, 4) != 0 || u16_at(eocd, 6) != 0 || u16_at(eocd, 8) as usize != count
        || count == u16::MAX as usize || size == u32::MAX as u64 || offset == u32::MAX as u64 {
        return Err("不支持 ZIP64 或分卷 ZIP".into());
    }
    if count > remaining_members || size > 16 * 1024 * 1024 { return Err("ZIP 目录数量/字节数超过预算".into()); }
    let directory_end = offset.checked_add(size).ok_or("ZIP 目录偏移溢出")?;
    if directory_end != length - tail_len as u64 + end as u64 { return Err("ZIP 目录范围不一致".into()); }
    file.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
    let mut position = offset;
    let mut names = HashSet::new();
    for _ in 0..count {
        if directory_end.saturating_sub(position) < 46 { return Err("ZIP 目录条目被截断".into()); }
        let mut header = [0u8; 46];
        file.read_exact(&mut header).map_err(|e| e.to_string())?;
        if header[..4] != *b"PK\x01\x02" { return Err("ZIP 目录签名无效".into()); }
        let name_len = u16_at(&header, 28) as u64;
        let extra_len = u16_at(&header, 30) as u64;
        let comment_len = u16_at(&header, 32) as u64;
        if name_len == 0 || name_len > 4096 || position + 46 + name_len + extra_len + comment_len > directory_end {
            return Err("ZIP 成员名称/目录范围无效".into());
        }
        if u16_at(&header, 34) != 0 || u32_at(&header, 20) == u32::MAX || u32_at(&header, 24) == u32::MAX || u32_at(&header, 42) == u32::MAX {
            return Err("不支持 ZIP64 或分卷 ZIP 成员".into());
        }
        let mut name = vec![0; name_len as usize];
        file.read_exact(&mut name).map_err(|e| e.to_string())?;
        if !names.insert(name) { return Err("ZIP 成员重名".into()); }
        file.seek(SeekFrom::Current((extra_len + comment_len) as i64)).map_err(|e| e.to_string())?;
        position += 46 + name_len + extra_len + comment_len;
    }
    if position != directory_end { return Err("ZIP 目录条目数量不一致".into()); }
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    Ok(())
}
fn walk(path: &Path, loader: Option<ModLoaderType>, depth: usize, budget: &mut InspectionBudget,
    breaks: &mut Vec<crate::modmeta::ModDependencyRef>, dependencies: &mut Vec<crate::modmeta::ModDependencyRef>, languages: &mut Vec<(String, String)>, server_visible: bool,
) -> Result<(), String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    preflight_directory(&mut file, MAX_MEMBERS.saturating_sub(budget.members))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("不是有效 ZIP/JAR: {e}"))?;
    crc_members(&mut archive, budget)?;
    let metadata = modmeta::read_mod_info_for_loader(path, loader);
    let mut declared_languages = Vec::new();
    check_relation_shapes(&mut archive, &metadata, &mut declared_languages)?;
    let visible = server_visible && metadata.environment != Some(ModEnvironment::Client)
        && (modmeta::descriptor_matches_loader(&metadata, loader) || declared_library(&metadata, loader));
    if visible {
        for requirement in declared_languages { if !languages.contains(&requirement) { languages.push(requirement); } }
        for declaration in super::resolution::declarations(&metadata, loader) {
            if !dependencies.contains(&declaration) { dependencies.push(declaration); }
        }
        for declaration in &metadata.breaks {
            if !breaks.contains(declaration) { breaks.push(declaration.clone()); }
        }
    }
    for name in metadata.nested_jars.iter().collect::<std::collections::BTreeSet<_>>() {
        if depth >= 8 || budget.nested >= MAX_NESTED { return Err("嵌套 JAR 深度/数量超过预算".into()); }
        budget.nested += 1;
        let mut member = archive.by_name(name).map_err(|e| format!("声明的嵌套 JAR 缺失: {e}"))?;
        let size = member.size();
        if size > MAX_NESTED_BYTES { return Err("嵌套 JAR 超过 32 MiB".into()); }
        // Parent CRC was already checked. This second bounded pass is also
        // charged, including errors; nested files are never extracted by name.
        let parent = pin_source_parent(path)?;
        let mut nested = Snapshot::new_in(&parent, size)?;
        let mut buffer = [0u8; 64 * 1024];
        let mut read = 0;
        loop {
            let want = buffer.len().min(size.saturating_sub(read).saturating_add(1) as usize);
            let n = match member.read(&mut buffer[..want]) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => { budget.expanded = budget.expanded.saturating_add(want as u64); return Err(e.to_string()); }
                Ok(n) => n,
            };
            charge(&mut budget.expanded, n as u64, MAX_EXPANDED_BYTES, "嵌套读取")?;
            read += n as u64;
            if read > size { return Err("嵌套 JAR 实际大小超过声明".into()); }
            if n == 0 { break; }
            nested.as_file_mut().write_all(&buffer[..n]).map_err(|e| e.to_string())?;
        }
        if read != size { return Err("嵌套 JAR 被截断".into()); }
        nested.as_file_mut().flush().map_err(|e| e.to_string())?;
        walk(nested.path(), loader, depth + 1, budget, breaks, dependencies, languages, visible)?;
    }
    Ok(())
}

pub(super) fn declared_library(metadata: &ModMetadata, loader: Option<ModLoaderType>) -> bool {
    matches!(loader, Some(ModLoaderType::Forge | ModLoaderType::NeoForge))
        && metadata.parse_error.is_none() && modmeta::is_declared_library(metadata)
}

pub(super) fn inspect(artifact: JarArtifact<'_>, loader: Option<ModLoaderType>, budget: &mut InspectionBudget,
    output: &mut ArtifactValidation,
) -> Result<(), String> {
    let (mut snapshot, size, sha1, sha512) = snapshot(artifact.path, budget)?;
    output.size_bytes = size; output.sha1 = sha1; output.sha512 = sha512;
    snapshot.as_file_mut().seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    walk(snapshot.path(), loader, 0, budget, &mut output.breaks, &mut output.declared_dependencies, &mut output.language_requirements, true)?;
    output.metadata = modmeta::read_mod_metadata_for_loader(snapshot.path(), loader);
    if let Some(error) = &output.metadata.parse_error { return Err(format!("元数据解析失败: {error}")); }
    if !modmeta::descriptor_matches_loader(&output.metadata, loader) && !declared_library(&output.metadata, loader) {
        return Err(format!("元数据描述符与实例 Loader ({}) 不匹配", loader.map(loader_str).unwrap_or("无 Loader")));
    }
    if !output.metadata.server_facts_complete || output.metadata.server_provided.is_none() || output.metadata.server_dependencies.is_none() {
        return Err(format!("服务端/嵌套声明不完整: {}", output.metadata.server_fact_issues.join("; ")));
    }
    output.provided = output.metadata.server_provided.clone().unwrap_or_default();
    Ok(())
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn make_private(directory: &tempfile::TempDir) {
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn snapshot_uses_and_retains_pinned_private_parent_then_unlinks() {
        let holder = tempfile::tempdir().unwrap();
        let directory = tempfile::tempdir_in(holder.path()).unwrap();
        make_private(&directory);
        let source = directory.path().join("source.jar");
        std::fs::write(&source, b"snapshot payload").unwrap();
        let caller_parent = open_directory_nofollow(directory.path()).unwrap();
        let pinned_source = std::path::PathBuf::from(format!("/proc/self/fd/{}/source.jar", caller_parent.as_raw_fd()));
        let (copy, size, _, _) = snapshot(&pinned_source, &mut InspectionBudget::default()).unwrap();
        assert_eq!(size, 16);
        assert!(copy.reservation.is_some());
        let copy_name = copy.path().file_name().unwrap().to_owned();
        let original_parent = caller_parent.metadata().unwrap();
        let snapshot_parent = std::fs::metadata(copy.path().parent().unwrap()).unwrap();
        assert_eq!((original_parent.dev(), original_parent.ino()), (snapshot_parent.dev(), snapshot_parent.ino()));
        let moved = holder.path().join("renamed-staging");
        std::fs::rename(directory.path(), &moved).unwrap();
        drop(caller_parent);
        assert_eq!(std::fs::read(copy.path()).unwrap(), b"snapshot payload");
        assert!(moved.join(&copy_name).exists());
        drop(copy);
        assert!(!moved.join(copy_name).exists());
        assert!(moved.join("source.jar").exists());
    }

    #[test]
    fn hardlinked_source_is_rejected_before_a_snapshot_is_created() {
        let directory = tempfile::tempdir().unwrap();
        make_private(&directory);
        let source = directory.path().join("source.jar");
        std::fs::write(&source, b"source").unwrap();
        std::fs::hard_link(&source, directory.path().join("alias.jar")).unwrap();
        let result = snapshot(&source, &mut InspectionBudget::default());
        assert!(matches!(result, Err(error) if error.contains("single-link")));
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
    }

    #[test]
    fn failed_inspection_cleans_the_snapshot_before_returning() {
        let directory = tempfile::tempdir().unwrap();
        make_private(&directory);
        let source = directory.path().join("source.jar");
        std::fs::write(&source, b"not a zip").unwrap();
        let mut output = ArtifactValidation::default();
        assert!(inspect(JarArtifact { path: &source, file_name: "source.jar" }, Some(ModLoaderType::Fabric),
            &mut InspectionBudget::default(), &mut output).is_err());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn quota_failure_does_not_create_a_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let parent = open_directory_nofollow(directory.path()).unwrap();
        let oversized = super::super::super::types::MAX_GLOBAL_STAGING_BYTES + 1;
        assert!(Snapshot::new_in(&parent, oversized).is_err());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }
}
