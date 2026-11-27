use super::codec::ParsedFile;
use super::types::{
    ApiError, Bounds, FileView, OptionView, PropertiesView, PropertyEntry, WidgetSupport,
};
use super::{MAX_PROPERTIES_BYTES, PROPERTIES_FILE};
use crate::application::StoredInstance;
use crate::instance::{InstanceVfs, VfsError};
use crate::properties_schema::{
    default_for, description_for, enum_options_for, find_spec, key_removed, key_removed_in,
    key_supported, parse_version, PropertySpec, PropertyType, SCHEMA,
};
use std::collections::HashSet;
use std::path::Path as FsPath;
use std::time::UNIX_EPOCH;

// ---------------------------------------------------------------------------
// File IO (through the existing VFS)
// ---------------------------------------------------------------------------

pub(super) struct FileSnapshot {
    pub(super) content: String,
    pub(super) exists: bool,
    pub(super) size: u64,
    pub(super) modified_ms: u64,
}

impl FileSnapshot {
    pub(super) fn missing() -> Self {
        Self {
            content: String::new(),
            exists: false,
            size: 0,
            modified_ms: 0,
        }
    }
}

/// Read `server.properties` through the instance VFS. A missing directory or
/// file is a normal "no file yet" state, not an error.
pub(super) async fn read_properties(dir: &FsPath, limit: u64) -> Result<FileSnapshot, ApiError> {
    let vfs = match InstanceVfs::new(dir) {
        Ok(vfs) => vfs,
        Err(_) => return Ok(FileSnapshot::missing()),
    };
    match vfs.read_text(PROPERTIES_FILE, Some(limit)).await {
        Ok(content) => {
            let path = vfs
                .resolve_path(PROPERTIES_FILE)
                .map_err(|_| ApiError::unavailable())?;
            let (size, modified_ms) = stat(&path).unwrap_or((content.len() as u64, 0));
            Ok(FileSnapshot {
                content,
                exists: true,
                size,
                modified_ms,
            })
        }
        Err(VfsError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            Ok(FileSnapshot::missing())
        }
        Err(VfsError::FileTooLarge { size, limit }) => Err(ApiError::invalid(format!(
            "server.properties 过大（{}，超过上限 {}），请使用原始文本编辑",
            crate::foundation_cache::format_bytes(size),
            crate::foundation_cache::format_bytes(limit)
        ))),
        Err(_) => Err(ApiError::unavailable()),
    }
}

pub(super) async fn write_properties(dir: &FsPath, content: &str) -> Result<(), ApiError> {
    let vfs = InstanceVfs::new(dir).map_err(|_| ApiError::unavailable())?;
    vfs.write_text(PROPERTIES_FILE, content)
        .await
        .map_err(|_| ApiError::unavailable())
}

fn stat(path: &FsPath) -> Option<(u64, u64)> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    Some((metadata.len(), modified_ms))
}

// ---------------------------------------------------------------------------
// View building
// ---------------------------------------------------------------------------

pub(super) async fn build_view(instance: &StoredInstance) -> Result<PropertiesView, ApiError> {
    let mc_version = instance.metadata.mc_version.clone();
    let version = parse_version(&mc_version);
    let (supported, reason) = widget_support(version, &mc_version);
    let snapshot =
        read_properties(&instance.metadata.instance_dir, MAX_PROPERTIES_BYTES as u64).await?;
    let parsed = ParsedFile::parse(&snapshot.content);
    let entries = SCHEMA
        .iter()
        .map(|spec| build_entry(spec, &parsed, version, &mc_version))
        .collect();
    Ok(PropertiesView {
        instance_id: instance.metadata.id.clone(),
        mc_version,
        widget_support: WidgetSupport { supported, reason },
        file: FileView {
            exists: snapshot.exists,
            size: snapshot.size,
            modified_ms: snapshot.modified_ms,
        },
        entries,
        unknown_keys: collect_unknown_keys(&parsed),
    })
}

/// `widget_support.supported` is true only for a parseable version >= 1.7.10.
fn widget_support(version: Option<(u32, u32, u32)>, raw: &str) -> (bool, Option<String>) {
    match version {
        Some(version) if version >= crate::properties_schema::BASELINE_VERSION => (true, None),
        Some(_) => (
            false,
            Some(format!(
                "当前实例的 Minecraft 版本为 {}，低于可视化配置所需的最低版本 1.7.10",
                display_version(raw)
            )),
        ),
        None => (
            false,
            Some(format!(
                "无法识别该实例的 Minecraft 版本（{}），请使用原始文本编辑",
                display_version(raw)
            )),
        ),
    }
}

fn build_entry(
    spec: &PropertySpec,
    parsed: &ParsedFile,
    version: Option<(u32, u32, u32)>,
    mc_version: &str,
) -> PropertyEntry {
    let raw = parsed.values.get(spec.key);
    let present = raw.is_some();
    let (supported, unsupported_reason) = match version {
        None => (
            false,
            Some("无法识别该实例的 Minecraft 版本，无法判断此配置项是否受支持".to_string()),
        ),
        Some(version) if key_supported(spec, version) => (true, None),
        Some(version) if key_removed(spec, version) => (
            false,
            Some(format!(
                "该配置项自 Minecraft {} 起已被移除（当前版本 {}）",
                key_removed_in(spec).unwrap_or("未知"),
                display_version(mc_version)
            )),
        ),
        Some(_) => (
            false,
            Some(format!(
                "该配置项自 Minecraft {} 起才可用（当前版本 {}）",
                spec.since,
                display_version(mc_version)
            )),
        ),
    };
    let has_value = spec.sensitive && present && raw.map(|value| !value.is_empty()).unwrap_or(false);
    let value = if spec.sensitive { None } else { raw.cloned() };
    let bounds = (spec.ty == PropertyType::Int).then(|| Bounds {
        min: spec.min.unwrap_or(i64::MIN),
        max: spec.max.unwrap_or(i64::MAX),
    });
    // Version-aware description / default / enum options (see
    // `properties_schema`: `gamemode`, `difficulty` and `level-type` changed
    // their accepted value format between releases).
    let description = match version {
        Some(version) => description_for(spec, version),
        None => spec.description,
    };
    let default = match version {
        Some(version) => default_for(spec, version),
        None => spec.default,
    };
    let options = (spec.ty == PropertyType::Enum).then(|| {
        let options = match version {
            Some(version) => enum_options_for(spec, version),
            None => spec.options,
        };
        options
            .iter()
            .map(|option| OptionView {
                value: option.value,
                label: option.label,
            })
            .collect()
    });
    PropertyEntry {
        key: spec.key,
        label: spec.label,
        description,
        group: spec.group,
        ty: spec.ty,
        value,
        default,
        present,
        important: spec.important,
        sensitive: spec.sensitive,
        has_value,
        supported,
        read_only: spec.key == "level-name",
        unsupported_reason,
        requires_restart: spec.requires_restart,
        bounds,
        options,
    }
}

/// Keys present in the file that the schema does not document, in first-seen
/// order. They stay editable only through the raw endpoint.
fn collect_unknown_keys(parsed: &ParsedFile) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut unknown = Vec::new();
    for line in &parsed.lines {
        if let Some(key) = &line.key {
            if find_spec(key).is_none() && seen.insert(key.clone()) {
                unknown.push(key.clone());
            }
        }
    }
    unknown
}

pub(super) fn display_version(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "未知".to_string()
    } else {
        trimmed.to_string()
    }
}
