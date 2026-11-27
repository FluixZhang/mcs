use super::codec::unescape_property_value;
use super::storage::display_version;
use super::types::{ApiError, InvalidEntry};
use super::MAX_PROPERTIES_BYTES;
use crate::application::{AppError, StoredInstance};
use crate::instance::InstanceState;
use crate::properties_schema::{
    find_spec, key_removed, key_removed_in, key_supported, validate_enum_value, PropertySpec,
    PropertyType,
};
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------
// Lifecycle guard
// ---------------------------------------------------------------------------

/// Writes are refused only for states that are *transitioning* the instance:
/// `Starting` and `Stopping`. `Stopped`, `Running` and a genuinely dead
/// `Crashed` instance are all editable — the server reads `server.properties`
/// only at startup, so a change made while `Running` takes effect on the next
/// restart. Every schema key already reports `requires_restart: true`, so the
/// UI can tell the user the change waits for a restart.
///
/// An instance left `Crashed` by an interrupted supervisor
/// (`recovery_required`) is refused too: the platform never adopts or kills a
/// stored PID, so an unknown JVM may still be reading the instance directory
/// until the operator confirms it stopped. That refinement is checked first and
/// applies regardless of the recorded state.
pub(super) fn ensure_editable(instance: &StoredInstance) -> Result<(), ApiError> {
    if instance.recovery_required {
        return Err(ApiError::App(AppError::Conflict(
            "实例崩溃后进程归属未知，无法确认旧进程是否仍在运行。请先执行恢复操作（确认实例已停止）后再修改配置。"
                .into(),
        )));
    }
    match instance.metadata.state {
        InstanceState::Stopped | InstanceState::Running | InstanceState::Crashed => Ok(()),
        InstanceState::Starting => Err(ApiError::App(AppError::Conflict(
            "实例正在启动中，暂时无法修改配置，请稍后重试。".into(),
        ))),
        InstanceState::Stopping => Err(ApiError::App(AppError::Conflict(
            "实例正在停止中，暂时无法修改配置，请稍后重试。".into(),
        ))),
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Validate every requested key. On success returns the `(key, normalized
/// value)` pairs to write; on failure returns every offending key at once.
pub(super) fn validate_updates(
    updates: &BTreeMap<String, String>,
    version: Option<(u32, u32, u32)>,
    mc_version: &str,
) -> Result<Vec<(String, String)>, ApiError> {
    let mut errors = Vec::new();
    let mut normalized = Vec::new();
    for (key, raw_value) in updates {
        if key == "level-name" {
            errors.push(InvalidEntry {
                key: key.clone(),
                reason: "level-name 固定为 world，不允许通过配置控件修改".into(),
            });
            continue;
        }
        let Some(spec) = find_spec(key) else {
            errors.push(InvalidEntry {
                key: key.clone(),
                reason: format!("未知的配置项：{key}（平台未收录，请使用原始文本编辑）"),
            });
            continue;
        };
        let Some(version) = version else {
            errors.push(InvalidEntry {
                key: key.clone(),
                reason: "无法识别该实例的 Minecraft 版本，无法校验此配置项".into(),
            });
            continue;
        };
        if !key_supported(spec, version) {
            let reason = if key_removed(spec, version) {
                format!(
                    "该配置项自 Minecraft {} 起已被移除（当前版本 {}）",
                    key_removed_in(spec).unwrap_or("未知"),
                    display_version(mc_version)
                )
            } else {
                format!(
                    "该配置项自 Minecraft {} 起才可用（当前版本 {}）",
                    spec.since,
                    display_version(mc_version)
                )
            };
            errors.push(InvalidEntry {
                key: key.clone(),
                reason,
            });
            continue;
        }
        // The API contract is logical values, so validate the value as-is
        // first. Only if that fails do we tolerate an already-escaped input
        // (the raw file form, e.g. `minecraft\:normal`) by unescaping it and
        // retrying, so a client that echoes the file back is not rejected. This
        // order matters: unconditionally unescaping would corrupt a legitimate
        // logical backslash (a value read from `a\\b` is the logical `a\b`).
        match validate_value(spec, version, raw_value) {
            Ok(value) => normalized.push((key.clone(), value)),
            Err(reason) => {
                let unescaped = unescape_property_value(raw_value);
                if unescaped != *raw_value {
                    if let Ok(value) = validate_value(spec, version, &unescaped) {
                        normalized.push((key.clone(), value));
                        continue;
                    }
                }
                errors.push(InvalidEntry {
                    key: key.clone(),
                    reason,
                });
            }
        }
    }
    if errors.is_empty() {
        Ok(normalized)
    } else {
        Err(ApiError::invalid_entries(errors))
    }
}

pub(super) fn validate_value(
    spec: &PropertySpec,
    version: (u32, u32, u32),
    raw: &str,
) -> Result<String, String> {
    if raw.contains('\n') || raw.contains('\r') || raw.contains('\0') {
        return Err("值不能包含换行符或 NUL 字节".into());
    }
    match spec.ty {
        PropertyType::Bool => match raw.trim().to_ascii_lowercase().as_str() {
            "true" => Ok("true".into()),
            "false" => Ok("false".into()),
            _ => Err("必须是 true 或 false".into()),
        },
        PropertyType::Int => {
            let trimmed = raw.trim();
            let number: i64 = trimmed
                .parse()
                .map_err(|_| "必须是整数".to_string())?;
            if let Some(min) = spec.min {
                if number < min {
                    return Err(format!("不能小于 {min}"));
                }
            }
            if let Some(max) = spec.max {
                if number > max {
                    return Err(format!("不能大于 {max}"));
                }
            }
            Ok(trimmed.to_string())
        }
        // Enum validation is version-aware: the accepted token set changed
        // between releases (`gamemode`/`difficulty`/`level-type`).
        PropertyType::Enum => validate_enum_value(spec, version, raw),
        PropertyType::String => Ok(raw.trim().to_string()),
    }
}

/// Validate a raw file before writing it. Rejects empty content, oversize
/// content, NUL bytes and any non-comment/non-blank line that is not
/// `key=value`.
pub(super) fn validate_raw_content(content: &str) -> Result<(), ApiError> {
    if content.is_empty() {
        return Err(ApiError::invalid("内容不能为空"));
    }
    if content.len() > MAX_PROPERTIES_BYTES {
        return Err(ApiError::invalid(format!(
            "内容过大（{}，超过上限 {}）",
            crate::foundation_cache::format_bytes(content.len() as u64),
            crate::foundation_cache::format_bytes(MAX_PROPERTIES_BYTES as u64)
        )));
    }
    if content.contains('\0') {
        return Err(ApiError::invalid("内容不能包含 NUL（\\0）字节"));
    }
    if let Some((line_no, _line)) = first_invalid_line(content) {
        return Err(ApiError::invalid(format!(
            "第 {line_no} 行不是合法的 key=value 形式"
        )));
    }
    crate::properties_validation::world_is_default(content).map_err(ApiError::invalid)?;
    Ok(())
}

fn first_invalid_line(content: &str) -> Option<(usize, &str)> {
    for (index, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        match line.split_once('=') {
            Some((key, _)) if !key.trim().is_empty() => {}
            _ => return Some((index + 1, line)),
        }
    }
    None
}
