use super::*;

/// Recognise a mod file by its exact suffix. Returns the *enabled* file name
/// and its state, or `None` when the name is not a mod file.
pub(crate) fn split_state(name: &str) -> Option<(String, FileState)> {
    if let Some(base) = name.strip_suffix(PLATFORM_SUFFIX) {
        if base.ends_with(".jar") {
            return Some((base.to_string(), FileState::DisabledPlatform));
        }
        return None;
    }
    if let Some(base) = name.strip_suffix(USER_SUFFIX) {
        if base.ends_with(".jar") {
            return Some((base.to_string(), FileState::DisabledUser));
        }
        return None;
    }
    if name.ends_with(".jar") {
        return Some((name.to_string(), FileState::Enabled));
    }
    None
}

/// Reject unsafe `:file` parameters before they can reach the filesystem.
pub(super) fn sanitize_file(file: &str) -> Result<(), ModsError> {
    if file.is_empty() || file.len() > 255 {
        return Err(ModsError::Invalid("模组文件名不合法".into()));
    }
    if file.contains('/')
        || file.contains('\\')
        || file.contains('\0')
        || file.contains("..")
        || file.starts_with('.')
    {
        return Err(ModsError::Invalid("模组文件名包含非法字符或路径片段".into()));
    }
    if file.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(ModsError::Invalid("模组文件名包含控制字符".into()));
    }
    match split_state(file) {
        Some((base, _)) if !base.is_empty() => Ok(()),
        _ => Err(ModsError::Invalid(
            "仅支持 .jar / .jar.disabled / .jar.client-only-disabled 文件".into(),
        )),
    }
}

/// Canonicalise `mods/` and refuse a symlinked (or non-directory) mods folder.
pub(super) fn resolved_mods_dir(ctx: &ModsContext) -> Result<PathBuf, ModsError> {
    let mods = ctx.mods_dir();
    let meta = std::fs::symlink_metadata(&mods).map_err(|_| ModsError::NotFound)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(ModsError::Invalid("mods 目录不存在或为符号链接".into()));
    }
    std::fs::canonicalize(&mods).map_err(|error| ModsError::Io(error.to_string()))
}

/// Resolve one sanitised file name strictly inside `mods/`, rejecting symlinks.
pub(super) fn resolve_mod_file(ctx: &ModsContext, file: &str) -> Result<PathBuf, ModsError> {
    sanitize_file(file)?;
    let mods = resolved_mods_dir(ctx)?;
    let path = mods.join(file);
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() {
            return Err(ModsError::Invalid("拒绝操作符号链接文件".into()));
        }
    }
    // Defensive: `file` has no separators, so this always holds, but pin it.
    if path.parent() != Some(mods.as_path()) {
        return Err(ModsError::Invalid("模组路径越界".into()));
    }
    Ok(path)
}

// ---------------------------------------------------------------------------
// State file
// ---------------------------------------------------------------------------

pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

pub(super) fn load_state(dir: &FsPath) -> ModsStateFile {
    let path = dir.join(MCS_META_DIR).join(MOD_STATE);
    let Ok(meta) = std::fs::metadata(&path) else {
        return ModsStateFile::new();
    };
    if !meta.is_file() || meta.len() > MAX_STATE_BYTES {
        return ModsStateFile::new();
    }
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            tracing::warn!(%error, path = %path.display(), "Ignoring unreadable mods-state.json");
            ModsStateFile::new()
        }),
        Err(_) => ModsStateFile::new(),
    }
}

pub(super) fn write_state(dir: &FsPath, state: &ModsStateFile) -> Result<(), ModsError> {
    let mcs = dir.join(MCS_META_DIR);
    std::fs::create_dir_all(&mcs).map_err(|error| ModsError::Io(error.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&mcs, std::fs::Permissions::from_mode(0o700));
    }
    let path = mcs.join(MOD_STATE);
    let bytes = serde_json::to_vec_pretty(state).map_err(|error| ModsError::Io(error.to_string()))?;
    let tmp = mcs.join(format!("{MOD_STATE}.tmp.{}", std::process::id()));
    std::fs::write(&tmp, &bytes).map_err(|error| ModsError::Io(error.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, &path).map_err(|error| ModsError::Io(error.to_string()))?;
    Ok(())
}
