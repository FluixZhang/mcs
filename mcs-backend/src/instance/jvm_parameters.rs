//! Managed JVM arguments: provenance, bounded argfile import and flag safety.
use serde::{Deserialize, Serialize};
use std::path::Path;
use crate::installer::types::{InstallerError, LaunchSpec};
use super::launch_args::{parse_memory_to_mb, InstanceJvmOptions};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArgumentOrigin {
    pub value: String,
    pub source: String,
    pub file: Option<String>,
    pub line: Option<usize>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ArgumentManifest {
    pub entries: Vec<ArgumentOrigin>,
    #[serde(default)]
    pub warnings: Vec<String>,
}
pub fn entrypoint(args: &[String]) -> Option<usize> {
    args.iter().position(|v| v == "-jar" || (v.starts_with('@') && v != "@user_jvm_args.txt"))
}
pub fn flag_key(value: &str) -> &str {
    if value.starts_with("-Xms") { "-Xms" }
    else if value.starts_with("-Xmx") { "-Xmx" }
    else if let Some(v) = value.strip_prefix("-XX:+").or_else(|| value.strip_prefix("-XX:-")) {
        if ["UseG1GC", "UseZGC", "UseParallelGC", "UseSerialGC"].contains(&v) { "gc_collector" } else { v }
    }
    else { value.split('=').next().unwrap_or(value) }
}
/// Check only constraints that can be established without allocating the target
/// heap. Do not infer G1's ergonomic region size when it was not specified.
pub fn validate_heap_constraints(max_mb: u32, flags: &[String]) -> Result<(), String> {
    if !flags.iter().any(|v| v == "-XX:+UseG1GC") { return Ok(()) }
    let region = flags.iter().find_map(|v| v.strip_prefix("-XX:G1HeapRegionSize=")).and_then(parse_memory_to_mb);
    let ratio = flags.iter().find_map(|v| v.strip_prefix("-XX:SurvivorRatio=")).and_then(|v| v.parse::<u32>().ok());
    if let Some(region) = region {
        if region == 0 || region > max_mb { return Err("G1 区域大小不能超过最大堆内存".into()) }
        if ratio.is_some_and(|ratio| ratio > max_mb / region) { return Err("SurvivorRatio 超过目标最大堆可容纳的 G1 区域数量，请调整最大内存、区域大小或该参数".into()) }
    }
    Ok(())
}

/// Deliberately disallow agents, @files, launch targets, heap overrides, native
/// libraries and executable error hooks. Never pass untrusted arbitrary flags
/// to Java merely to discover whether they are legal.
pub fn validate_flag(value: &str) -> Result<(), String> {
    if value.len() > 512 || value.chars().any(|c| c.is_control() || c.is_whitespace()) { return Err("参数过长或含空白/控制字符".into()) }
    const BOOL: &[&str] = &["UseG1GC", "UseZGC", "UseParallelGC", "UseSerialGC", "ParallelRefProcEnabled", "UnlockExperimentalVMOptions", "UnlockDiagnosticVMOptions", "DisableExplicitGC", "AlwaysPreTouch", "PerfDisableSharedMem", "UseStringDeduplication", "UseNUMA", "UseTransparentHugePages", "UseCompressedOops", "UseCompressedClassPointers", "ZGenerational", "OptimizeStringConcat", "UseAES", "UseAESIntrinsics", "OmitStackTraceInFastThrow"];
    const NUMBER: &[&str] = &["MaxGCPauseMillis", "G1NewSizePercent", "G1MaxNewSizePercent", "G1HeapRegionSize", "G1ReservePercent", "G1HeapWastePercent", "G1MixedGCCountTarget", "InitiatingHeapOccupancyPercent", "G1MixedGCLiveThresholdPercent", "G1RSetUpdatingPauseTimePercent", "SurvivorRatio", "MaxTenuringThreshold", "ParallelGCThreads", "ConcGCThreads"];
    if let Some(flag) = value.strip_prefix("-XX:+").or_else(|| value.strip_prefix("-XX:-")) {
        if BOOL.contains(&flag) { return Ok(()) }
    }
    if let Some(pair) = value.strip_prefix("-XX:") {
        if let Some((key, number)) = pair.split_once('=') {
            let digits = number.trim_end_matches(['K', 'M', 'G', 'k', 'm', 'g']);
            if NUMBER.contains(&key) && !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
                let n = digits.parse::<u64>().ok();
                let max = if key.ends_with("Threads") { 64 } else if key.ends_with("Percent") { 100 } else if key == "MaxTenuringThreshold" { 15 } else { 65536 };
                if key == "G1HeapRegionSize" {
                    if ["1M", "2M", "4M", "8M", "16M", "32M"].contains(&number.to_ascii_uppercase().as_str()) { return Ok(()) }
                } else if number == digits && n.is_some_and(|n| n <= max && (!(key.ends_with("Threads") || key == "SurvivorRatio") || n > 0)) { return Ok(()) }
            }
        }
    }
    if let Some(pair) = value.strip_prefix("-D") {
        if let Some((key, val)) = pair.split_once('=') {
            if ["file.encoding", "user.timezone", "java.awt.headless", "terminal.jline", "terminal.ansi"].contains(&key)
                && !val.is_empty() && val.len() <= 80 && val.chars().all(|c| c.is_ascii_alphanumeric() || "_+-/:.".contains(c)) { return Ok(()) }
        }
    }
    Err("不允许的参数；内存请使用控件，加载器入口/nogui 由平台托管，代理/类路径/执行钩子及未支持的选项不可输入".into())
}

/// Java-style whitespace/quotes/comments, never a shell or environment evaluator.
pub fn tokenize_argfile(text: &str) -> Result<Vec<(String, usize)>, String> {
    if text.len() > 65536 { return Err("user_jvm_args.txt 超过 64 KB".into()) }
    let mut out = Vec::new();
    let (mut token, mut quote, mut escaped, mut comment) = (String::new(), None, false, false);
    let (mut line, mut start) = (1, 1);
    for ch in text.trim_start_matches('\u{feff}').chars().chain(std::iter::once('\n')) {
        if ch == '\n' { line += 1 }
        if comment { if ch == '\n' { comment = false } else { continue } }
        if escaped { if ch != '\n' { token.push(ch) } escaped = false; continue }
        if ch == '\\' { escaped = true; if token.is_empty() { start = line } continue }
        if let Some(q) = quote { if ch == q { quote = None } else { token.push(ch) } continue }
        if ch == '\'' || ch == '"' { quote = Some(ch); if token.is_empty() { start = line } continue }
        if ch == '#' { comment = true }
        if ch.is_whitespace() || comment {
            if !token.is_empty() { out.push((std::mem::take(&mut token), start)) }
        } else { if token.is_empty() { start = line } token.push(ch) }
        if out.len() > 256 || token.len() > 512 { return Err("参数文件条目过多或单条过长".into()) }
    }
    if quote.is_some() || escaped { return Err("参数文件含未闭合引号或转义".into()) }
    Ok(out)
}
fn read_internal(dir: &Path, internal: bool, name: &str, max: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    use super::manager::{open_directory_nofollow, open_relative, require_single_link_regular};
    let root = open_directory_nofollow(dir)?;
    let folder = if internal { open_relative(&root, std::ffi::OsStr::new(".mcs"), libc::O_RDONLY | libc::O_DIRECTORY)? } else { root };
    let mut file = open_relative(&folder, std::ffi::OsStr::new(name), libc::O_RDONLY)?;
    require_single_link_regular(&file)?;
    if file.metadata()?.len() > max { return Err(std::io::Error::other("参数文件大小超过限制")) }
    let mut bytes = Vec::new();
    file.by_ref().take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max { return Err(std::io::Error::other("参数文件大小超过限制")) }
    Ok(bytes)
}
pub fn read_manifest(dir: &Path) -> ArgumentManifest {
    read_internal(dir, true, "jvm-parameters.json", 256 * 1024).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}
pub async fn save_manifest(dir: &Path, manifest: &ArgumentManifest) -> Result<(), InstallerError> {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use super::manager::{open_directory_nofollow, open_relative, require_single_link_regular};
    let root = open_directory_nofollow(dir)?;
    if unsafe { libc::mkdirat(root.as_raw_fd(), c".mcs".as_ptr(), 0o700) } < 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::AlreadyExists { return Err(e.into()) }
    }
    let folder = open_relative(&root, std::ffi::OsStr::new(".mcs"), libc::O_RDONLY | libc::O_DIRECTORY)?;
    let name = format!("jvm-parameters-{}.tmp", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    let mut file = open_relative(&folder, std::ffi::OsStr::new(&name), libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
    require_single_link_regular(&file)?;
    let data = serde_json::to_vec_pretty(manifest).map_err(|e| InstallerError::ExecutionFailed(e.to_string()))?;
    if data.len() > 256 * 1024 { return Err(InstallerError::ExecutionFailed("参数元信息超过限制".into())) }
    file.write_all(&data)?;
    file.sync_all()?;
    let source = std::ffi::CString::new(name).unwrap();
    if unsafe { libc::renameat(folder.as_raw_fd(), source.as_ptr(), folder.as_raw_fd(), c"jvm-parameters.json".as_ptr()) } < 0 { return Err(std::io::Error::last_os_error().into()) }
    folder.sync_all()?;
    Ok(())
}
pub async fn import_pack_arguments(dir: &Path, spec: &mut LaunchSpec) -> Result<Vec<String>, InstallerError> {
    let Some((updated, manifest)) = plan_pack_arguments_with_source(dir, spec, "platform_default")? else { return Ok(Vec::new()) };
    save_manifest(dir, &manifest).await?;
    *spec = updated;
    Ok(manifest.warnings)
}
pub fn plan_pack_arguments(dir: &Path, spec: &LaunchSpec) -> Result<Option<(LaunchSpec, ArgumentManifest)>, InstallerError> {
    plan_pack_arguments_with_source(dir, spec, "legacy")
}
fn plan_pack_arguments_with_source(dir: &Path, spec: &LaunchSpec, default_source: &str) -> Result<Option<(LaunchSpec, ArgumentManifest)>, InstallerError> {
    let bytes = match read_internal(dir, false, "user_jvm_args.txt", 65536) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let text = std::str::from_utf8(&bytes).map_err(|_| InstallerError::ExecutionFailed("参数文件必须是 UTF-8".into()))?;
    let tokens = tokenize_argfile(text).map_err(InstallerError::ExecutionFailed)?;
    let mut manifest = ArgumentManifest::default();
    let mut args: Vec<String> = spec.jvm_args.iter().filter(|a| a.as_str() != "@user_jvm_args.txt").cloned().collect();
    let mut end = entrypoint(&args).ok_or_else(|| InstallerError::ExecutionFailed("无法识别托管启动入口".into()))?;
    let previous = read_manifest(dir);
    manifest.entries = args.iter().map(|value| previous.entries.iter().find(|e| e.value == *value).cloned().unwrap_or(ArgumentOrigin { value: value.clone(), source: default_source.into(), file: None, line: None })).collect();
    for (mut value, line) in tokens {
        let memory = value.strip_prefix("-Xms").or_else(|| value.strip_prefix("-Xmx"));
        let allowed = if let Some(memory) = memory { parse_memory_to_mb(memory).filter(|m| *m > 0).map(|_| ()).ok_or_else(|| "内存格式不合法".to_string()) } else { validate_flag(&value) };
        if let Err(reason) = allowed {
            manifest.warnings.push(format!("user_jvm_args.txt 第 {line} 行参数未导入（{}）：{reason}", flag_key(&value)));
            continue;
        }
        if let Some(m) = value.strip_prefix("-Xms").or_else(|| value.strip_prefix("-Xmx")) {
            let normalized = super::launch_args::canonical_memory(m).unwrap();
            value = format!("{}{normalized}", &value[..4]);
        }
        let key = flag_key(&value).to_string();
        while let Some(index) = args[..end].iter().position(|a| flag_key(a) == key) { args.remove(index); end -= 1; }
        args.insert(end, value.clone()); end += 1;
        manifest.entries.retain(|e| flag_key(&e.value) != key);
        manifest.entries.push(ArgumentOrigin { value, source: "user_jvm_args.txt".into(), file: Some("user_jvm_args.txt".into()), line: Some(line) });
    }
    if !args.iter().any(|a| a == "nogui" || a == "--nogui") {
        args.push("nogui".into());
        manifest.entries.push(ArgumentOrigin { value: "nogui".into(), source: "platform_managed".into(), file: None, line: None });
    }
    let xms = args[..end].iter().find_map(|a| a.strip_prefix("-Xms"));
    let xmx = args[..end].iter().find_map(|a| a.strip_prefix("-Xmx"));
    if let (Some(xms), Some(xmx)) = (xms, xmx) {
        InstanceJvmOptions { xms: xms.into(), xmx: xmx.into(), custom_flags: Vec::new(), ..Default::default() }.validate(false).map_err(|e| InstallerError::ExecutionFailed(e.to_string()))?;
    }
    if let Some(max_mb) = xmx.and_then(parse_memory_to_mb) {
        validate_heap_constraints(max_mb, &args[..end]).map_err(InstallerError::ExecutionFailed)?;
    }
    let mut updated = spec.clone();
    updated.jvm_args = args;
    Ok(Some((updated, manifest)))
}

#[derive(Debug, Clone, Serialize)]
pub struct ParameterRow {
    pub index: usize, pub value: String, pub kind: String, pub editable: bool,
    pub source: String, pub file: Option<String>, pub line: Option<usize>, pub lock_reason: Option<String>,
}
#[derive(Debug, Clone, Serialize)]
pub struct ParameterView {
    pub revision: String, pub java_path: String, pub xms: Option<String>, pub xmx: Option<String>,
    pub rows: Vec<ParameterRow>, pub warnings: Vec<String>, pub editable: bool, pub has_argfile: bool,
}
pub enum ParameterChange { Edit(ParameterUpdate), Import { revision: String } }
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParameterUpdate {
    pub revision: String, pub xms: String, pub xmx: String, pub flags: Vec<String>,
}
pub fn revision(spec: &LaunchSpec) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(serde_json::to_vec(&serde_json::to_value(spec).unwrap_or_default()).unwrap_or_default()))
}
pub fn view(metadata: &super::types::InstanceMetadata) -> ParameterView {
    let spec = &metadata.launch_spec;
    let manifest = read_manifest(&metadata.instance_dir);
    let end = entrypoint(&spec.jvm_args).unwrap_or(0);
    let rows = spec.jvm_args.iter().enumerate().map(|(index, value)| {
        let memory = value.starts_with("-Xms") || value.starts_with("-Xmx");
        let origin = manifest.entries.iter().find(|e| e.value == *value);
        let (kind, editable, reason) = if index >= end { ("managed", false, Some("加载器入口和 nogui 由平台托管")) }
            else if memory { ("memory", false, Some("内存请通过上方控件修改")) } else { ("jvm_flag", true, None) };
        ParameterRow { index, value: value.clone(), kind: kind.into(), editable,
            source: origin.map(|e| e.source.as_str()).unwrap_or(if index >= end { "platform_managed" } else { "legacy" }).into(),
            file: origin.and_then(|e| e.file.clone()), line: origin.and_then(|e| e.line), lock_reason: reason.map(str::to_owned) }
    }).collect();
    ParameterView { revision: revision(spec), java_path: spec.java_path.display().to_string(),
        xms: spec.jvm_args[..end].iter().find_map(|v| v.strip_prefix("-Xms").map(str::to_owned)),
        xmx: spec.jvm_args[..end].iter().find_map(|v| v.strip_prefix("-Xmx").map(str::to_owned)), rows, warnings: manifest.warnings,
        editable: metadata.pid.is_none() && matches!(metadata.state, super::types::InstanceState::Stopped | super::types::InstanceState::Crashed),
        has_argfile: std::fs::symlink_metadata(metadata.instance_dir.join("user_jvm_args.txt")).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink()),
    }
}
pub fn prepare_update(spec: &LaunchSpec, input: &ParameterUpdate, previous: &ArgumentManifest) -> Result<(LaunchSpec, InstanceJvmOptions, ArgumentManifest), String> {
    if input.revision != revision(spec) { return Err("参数已被其它操作更新，请刷新后重试".into()) }
    let end = entrypoint(&spec.jvm_args).ok_or("无法识别托管启动入口，拒绝改写")?;
    let xms = super::launch_args::canonical_memory(&input.xms).ok_or("初始内存格式错误，示例 2048MB / 4GB")?;
    let xmx = super::launch_args::canonical_memory(&input.xmx).ok_or("最大内存格式错误，示例 2048MB / 4GB")?;
    let flags: Vec<_> = input.flags.iter().map(|v| v.trim().to_string()).collect();
    let mut options = InstanceJvmOptions { java_path: spec.java_path.clone(), xms: xms.clone(), xmx: xmx.clone(), custom_flags: flags.clone(), game_args: Vec::new(), env: spec.env.clone() };
    options.validate(false).map_err(|e| e.to_string())?;
    let mut updated = spec.clone();
    updated.jvm_args = vec![format!("-Xms{xms}"), format!("-Xmx{xmx}")];
    updated.jvm_args.extend(flags);
    updated.jvm_args.extend_from_slice(&spec.jvm_args[end..]);
    if !updated.jvm_args.iter().any(|v| v == "nogui" || v == "--nogui") { updated.jvm_args.push("nogui".into()); }
    let width = if spec.jvm_args[end] == "-jar" { 2 } else { 1 };
    let game_start = 2 + options.custom_flags.len() + width;
    if game_start > updated.jvm_args.len() { return Err("启动入口不完整".into()) }
    options.game_args = updated.jvm_args[game_start..].to_vec();
    let entries = updated.jvm_args.iter().map(|value| previous.entries.iter().find(|e| e.value == *value).cloned().unwrap_or(ArgumentOrigin {
        value: value.clone(), source: if value == "nogui" { "platform_managed" } else if spec.jvm_args.contains(value) { "legacy" } else { "user" }.into(), file: None, line: None,
    })).collect();
    Ok((updated, options, ArgumentManifest { entries, warnings: previous.warnings.clone() }))
}

/// Only pre-approved tuning flags reach Java. Never pass agents/@files/targets,
/// user-sized heaps or AlwaysPreTouch to a validation subprocess.
pub async fn validate_with_java(java: &Path, flags: &[String]) -> Result<(), String> {
    for flag in flags { validate_flag(flag)? }
    let mut command = tokio::process::Command::new(java);
    command.env_clear().kill_on_drop(true);
    // SurvivorRatio is bounded by the number of G1 regions. Passing the
    // original value to our artificial 64M heap would falsely reject ATM10's
    // valid 8G / 8M / ratio=32 configuration. Preserve the option name to check
    // runtime support, but use a safe probe value; target constraints are static.
    command.args(flags.iter().filter(|v| !v.ends_with("AlwaysPreTouch")).map(|v| if v.starts_with("-XX:SurvivorRatio=") { "-XX:SurvivorRatio=1" } else { v.as_str() }));
    command.args(["-Xms16M", "-Xmx64M", "-XX:ParallelGCThreads=1", "-XX:ConcGCThreads=1", "-version"]);
    let output = tokio::time::timeout(std::time::Duration::from_secs(5), command.output()).await
        .map_err(|_| "JVM 参数兼容性校验超时（未启动游戏）".to_string())?.map_err(|e| format!("无法执行已选 Java 的版本校验：{e}"))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).chars().take(2048).collect::<String>();
        return Err(format!("当前 Java 不接受这些参数：{detail}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn unsafe_flags_never_reach_java_and_probe_uses_small_heap() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let java = temp.path().join("java");
        let marker = temp.path().join("args");
        std::fs::write(&java, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", marker.display())).unwrap();
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(validate_with_java(&java, &["-javaagent:evil".into()]).await.is_err());
        assert!(!marker.exists());
        validate_with_java(&java, &["-XX:+AlwaysPreTouch".into(), "-XX:+UseG1GC".into(), "-XX:SurvivorRatio=32".into()]).await.unwrap();
        let args = std::fs::read_to_string(marker).unwrap();
        assert!(args.contains("-Xmx64M"));
        assert!(args.contains("-XX:SurvivorRatio=1\n"));
        assert!(!args.contains("-XX:SurvivorRatio=32\n"));
        assert!(!args.contains("AlwaysPreTouch"));
        assert!(args.contains("-version"));
    }

    #[tokio::test]
    async fn metadata_io_rejects_symlink_parents_and_hard_linked_input() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), temp.path().join(".mcs")).unwrap();
        assert!(save_manifest(temp.path(), &ArgumentManifest::default()).await.is_err());
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
        let source = outside.path().join("args.txt");
        std::fs::write(&source, "-Xmx4G").unwrap();
        std::fs::hard_link(&source, temp.path().join("user_jvm_args.txt")).unwrap();
        assert!(read_internal(temp.path(), false, "user_jvm_args.txt", 65536).is_err());
    }

    #[test]
    fn target_heap_constraints_are_not_evaluated_against_the_probe_heap() {
        let flags = vec!["-XX:+UseG1GC".into(), "-XX:G1HeapRegionSize=8M".into(), "-XX:SurvivorRatio=32".into()];
        assert!(validate_heap_constraints(8192, &flags).is_ok());
        assert!(validate_heap_constraints(64, &flags).is_err());
        assert!(validate_flag("-XX:SurvivorRatio=0").is_err());
    }

    #[test]
    fn garbage_collector_and_boolean_duplicates_share_keys() {
        assert_eq!(flag_key("-XX:+UseG1GC"), flag_key("-XX:+UseZGC"));
        assert_eq!(flag_key("-XX:+UseStringDeduplication"), flag_key("-XX:-UseStringDeduplication"));
        assert!(validate_flag("-XX:ParallelGCThreads=64G").is_err());
        assert!(validate_flag("-XX:ParallelGCThreads=0").is_err());
        assert!(validate_flag("-XX:G1HeapRegionSize=65536G").is_err());
        assert!(validate_flag("-XX:G1HeapRegionSize=8M").is_ok());
    }

    #[test]
    fn tokenizes_comments_quotes_and_continuation_without_shell_evaluation() {
        let values = tokenize_argfile("# comment\n-Xms4G -Xmx8G\n\"-XX:+UseG1GC\" \\\n -XX:MaxGCPauseMillis=200 # tail\n").unwrap();
        assert_eq!(values.iter().map(|v| v.0.as_str()).collect::<Vec<_>>(), ["-Xms4G", "-Xmx8G", "-XX:+UseG1GC", "-XX:MaxGCPauseMillis=200"]);
        assert_eq!(values[0].1, 2);
        assert!(tokenize_argfile("\"unclosed").is_err());
    }
    #[tokio::test]
    async fn imports_pack_flags_with_sources_but_never_expands_loader_argfiles() {
        let temp = tempfile::tempdir().unwrap();
        tokio::fs::write(temp.path().join("user_jvm_args.txt"), "# RAM\n-Xms4G\n-Xmx8G\n-XX:+UseG1GC\n-javaagent:evil.jar\n@other.txt\n").await.unwrap();
        let mut spec = LaunchSpec { java_path: "/java".into(), working_dir: temp.path().into(), jvm_args: vec!["-Xms1G".into(), "-Xmx2G".into(), "@libraries/neoforge/unix_args.txt".into(), "nogui".into()], env: Default::default() };
        let warnings = import_pack_arguments(temp.path(), &mut spec).await.unwrap();
        assert_eq!(warnings.len(), 2);
        assert_eq!(spec.jvm_args, ["-Xms4G", "-Xmx8G", "-XX:+UseG1GC", "@libraries/neoforge/unix_args.txt", "nogui"]);
        let manifest = read_manifest(temp.path());
        assert!(manifest.entries.iter().any(|e| e.value == "-Xmx8G" && e.file.as_deref() == Some("user_jvm_args.txt") && e.line == Some(3)));
    }
    #[test]
    fn rejects_heap_bypasses_and_executable_flags() {
        for v in ["-Xmx4G", "-XX:MaxHeapSize=999M", "-XX:OnError=evil", "-agentlib:jdwp", "-javaagent:evil", "-Djava.system.class.loader=evil", "--module-path=evil", "@evil", "nogui"] { assert!(validate_flag(v).is_err(), "{v}"); }
        for v in ["-XX:+UseG1GC", "-XX:G1HeapRegionSize=8M", "-Dfile.encoding=UTF-8"] { assert!(validate_flag(v).is_ok(), "{v}"); }
    }
}
