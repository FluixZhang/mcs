//! Read-only evidence for the standard NeoForge FML 3 server launch contract.
//!
//! BuiltInLanguageLoader.version -> JarVersionLookupHandler -> module rawVersion.
//! SecureJarHandler 3's automatic module uses the Maven coordinate version, NOT
//! Implementation-Version (3.0 in FML 3.0.45), nor the NeoForge release version.
//! Only the selected legacyClassPath is authority. Never search installed libraries.
//! Unsupported/custom launch shapes remain unknown; this is declared-runtime
//! compatibility evidence, not a signature check or a bytecode/malware verifier.
use crate::application::StoredInstance;
use crate::instance::manager::{open_directory_nofollow, open_relative, require_single_link_regular};
use crate::modpack::ModLoaderType;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Cursor, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

#[cfg(test)]
mod audit;
fn audit_reason(_reason: &'static str) {
    #[cfg(test)]
    audit::reason(_reason);
}
#[derive(Default)]
pub(super) struct Evidence {
    pub versions: Vec<(String, String)>,
    pub fingerprint: String,
}

fn read_at(root: &File, path: &str, cap: u64) -> Result<Vec<u8>, String> {
    #[cfg(test)]
    audit::attempt(cap);
    let parts: Vec<_> = Path::new(path).components().collect();
    if parts.is_empty() || !parts.iter().all(|p| matches!(p, Component::Normal(_))) {
        return Err("unsafe runtime path".into());
    }
    let mut dir = root.try_clone().map_err(|e| e.to_string())?;
    for part in &parts[..parts.len()-1] {
        dir = open_relative(&dir, part.as_os_str(), libc::O_RDONLY | libc::O_DIRECTORY).map_err(|e| e.to_string())?;
    }
    // The helper also adds NONBLOCK; spell it out so fstat-before-read remains obvious.
    let file = open_relative(&dir, parts.last().unwrap().as_os_str(), libc::O_RDONLY | libc::O_NONBLOCK).map_err(|e| e.to_string())?;
    require_single_link_regular(&file).map_err(|e| e.to_string())?;
    let before = file.metadata().map_err(|e| e.to_string())?;
    if before.len() > cap { return Err("runtime evidence exceeds budget".into()); }
    let mut bytes = Vec::new();
    let read = (&file).take(cap + 1).read_to_end(&mut bytes);
    #[cfg(test)]
    audit::bytes(bytes.len());
    read.map_err(|e| e.to_string())?;
    let after = file.metadata().map_err(|e| e.to_string())?;
    let identity = |m: &std::fs::Metadata| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec(), m.nlink());
    if bytes.len() as u64 != before.len() || identity(&before) != identity(&after) { return Err("runtime evidence changed while reading".into()); }
    Ok(bytes)
}

fn coordinate<'a>(path: &'a str, prefix: &str, artifact: &str, major: &str) -> Option<&'a str> {
    let tail = path.strip_prefix(prefix)?;
    let (version, name) = tail.split_once('/')?;
    if version.len() > 64 || !version.starts_with(major) || !version.split('.').all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        || name != format!("{artifact}-{version}.jar") { return None; }
    Some(version)
}

fn runtime_archive(bytes: &[u8], max_entries: usize) -> Option<zip::ZipArchive<Cursor<&[u8]>>> {
    // zip's name index can hide duplicate central-directory entries. Require an
    // ordinary, single-volume ZIP whose raw entry count survives indexing; ZIP64
    // and ambiguous/trailing layouts stay unknown instead of guessing selection.
    let start = bytes.len().saturating_sub(65557);
    let end = bytes[start..].windows(4).rposition(|s| s == b"PK\x05\x06")? + start;
    let header = bytes.get(end..end.checked_add(22)?)?;
    let u16_at = |i| u16::from_le_bytes([header[i], header[i + 1]]) as usize;
    let u32_at = |i| u32::from_le_bytes(header[i..i + 4].try_into().unwrap()) as usize;
    let count = u16_at(10);
    if u16_at(4) != 0 || u16_at(6) != 0 || u16_at(8) != count || count == 65535 || count > max_entries
        || end + 22 + u16_at(20) != bytes.len() || u32_at(16).checked_add(u32_at(12))? != end { return None; }
    let archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    (archive.len() == count).then_some(archive)
}
fn entry(archive: &mut zip::ZipArchive<Cursor<&[u8]>>, name: &str) -> Option<String> {
    let file = archive.by_name(name).ok()?;
    if file.size() > 16 * 1024 { return None; }
    let mut bytes = Vec::new();
    file.take(16 * 1024 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 16 * 1024 { return None; }
    String::from_utf8(bytes).ok()
}

// These class contracts were statically inspected (javap, never loaded). Matching
// a Maven path/manifest alone cannot establish an arbitrary provider.version().
// A different implementation stays unknown until its contract is audited.
const FML_CONTRACT: &[(&str, &str)] = &[
    ("net/neoforged/fml/javafmlmod/FMLJavaModLanguageProvider.class", "24f73a2cdbb46df4259b3d3136b23362b4f5dd611b3ad538a7023913b6a40957"),
    ("net/neoforged/fml/lowcodemod/LowCodeModLanguageProvider.class", "c8c8e57224700eaaacffb0b494fab92eedfe923cdf472910dbc97bdf4869335b"),
    ("net/neoforged/fml/loading/BuiltInLanguageLoader.class", "bd2ef8edba24e8ca92f41052a8ec5decc92e011d9674a99f0e4bd2c447f9514d"),
    ("net/neoforged/fml/loading/JarVersionLookupHandler.class", "390c39e31a809a558dc795a9eef3172dd21b3e4af4a645783c9c7a43423df1aa"),
];
const MODULE_CONTRACT: &[(&str, &str)] = &[
    ("cpw/mods/jarhandling/JarMetadata.class", "d0e999cee849c69ab2a94c36cc5cf6eade7f0e854b020603e38576cd2cb50ea4"),
    ("cpw/mods/jarhandling/impl/SimpleJarMetadata.class", "5af4d39dcddf9ce2e7f4d0e6909c5c17e94bba4806ef3cc7c6e63e797e29f123"),
];
fn contract_classes<R: Read + std::io::Seek>(archive: &mut zip::ZipArchive<R>, expected: &[(&str, &str)]) -> bool {
    expected.iter().all(|(name, digest)| {
        let Ok(file) = archive.by_name(name) else { return false };
        if file.size() > 64 * 1024 { return false; }
        let mut bytes = Vec::new();
        file.take(64 * 1024 + 1).read_to_end(&mut bytes).is_ok() && bytes.len() <= 64 * 1024
            && format!("{:x}", Sha256::digest(&bytes)) == *digest
    })
}
fn provider_contract(bytes: &[u8], version: &str) -> bool {
    let Some(mut archive) = runtime_archive(bytes, 4096) else { return false };
    let mut names = std::collections::HashSet::new();
    // Explicit/multi-release modules need a different version contract. Duplicate
    // archive members would make descriptor selection ambiguous as well.
    for name in archive.file_names() {
        if !names.insert(name.to_owned()) || name == "module-info.class" || name.starts_with("META-INF/versions/") { return false; }
    }
    if !contract_classes(&mut archive, FML_CONTRACT) { return false; }
    let Some(manifest) = entry(&mut archive, "META-INF/MANIFEST.MF") else { return false };
    let mut fields = std::collections::HashMap::new();
    for line in manifest.lines().take_while(|line| !line.is_empty()) {
        // Folded/ambiguous fields are not silently reinterpreted.
        let Some((key, value)) = line.split_once(": ") else { return false };
        if fields.insert(key.to_ascii_lowercase(), value).is_some() { return false; }
    }
    if fields.get("automatic-module-name") != Some(&"fml_loader") || fields.get("fmlmodtype") != Some(&"LIBRARY")
        || fields.get("build-number") != Some(&version) { return false; }
    let Some(services) = entry(&mut archive, "META-INF/services/net.neoforged.neoforgespi.language.IModLanguageLoader") else { return false };
    let providers: std::collections::HashSet<_> = services.lines().map(|s| s.split('#').next().unwrap_or("").trim()).filter(|s| !s.is_empty()).collect();
    providers.contains("net.neoforged.fml.javafmlmod.FMLJavaModLanguageProvider")
        && providers.contains("net.neoforged.fml.lowcodemod.LowCodeModLanguageProvider")
        && providers.iter().all(|s| matches!(*s, "net.neoforged.fml.javafmlmod.FMLJavaModLanguageProvider" | "net.neoforged.fml.lowcodemod.LowCodeModLanguageProvider" | "net.neoforged.fml.mclanguageprovider.MinecraftModLanguageProvider"))
}

fn standard_bootstrap(args: &[String]) -> bool {
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if matches!(arg, "-p" | "--module-path" | "--add-modules" | "--add-opens" | "--add-exports" | "--enable-native-access") {
            index += 2;
        } else if arg.starts_with("-D") || arg.starts_with("-X") || arg == "-server" || arg == "-ea" || arg == "-da"
            || arg.starts_with("--add-opens=") || arg.starts_with("--add-exports=") || arg.starts_with("--add-modules=") {
            index += 1;
        } else {
            return arg == "cpw.mods.bootstraplauncher.BootstrapLauncher";
        }
    }
    false
}
// BootstrapLauncher 2.0.2 applies ignoreList as filename startsWith prefixes;
// mergeModules is semicolon-separated groups of exact comma-separated filenames.
// Ordinary ASM ignores / JNA merges are fine, but either selecting the FML JAR
// changes the proven module/provider authority. legacyClassPath.file overrides
// the explicit classpath entirely and is not interpreted by this bounded reader.
fn bootstrap_keeps_fml(args: &[String], fml_path: &str) -> bool {
    let name = Path::new(fml_path).file_name().and_then(|s| s.to_str()).unwrap_or_default();
    if name.is_empty() || args.iter().any(|arg| arg == "-DlegacyClassPath.file" || arg.starts_with("-DlegacyClassPath.file=")) { return false; }
    for key in ["ignoreList", "mergeModules"] {
        let prefix = format!("-D{key}=");
        let bare = format!("-D{key}");
        let values: Vec<_> = args.iter().filter_map(|arg| if arg == &bare { Some("") } else { arg.strip_prefix(&prefix) }).collect();
        if values.len() > 1 { return false; }
        let value = values.first().copied().unwrap_or(if key == "ignoreList" { "asm,securejarhandler" } else { "" });
        if key == "ignoreList" {
            // Java drops trailing empty split elements, but an entirely empty
            // value (or an interior empty prefix) matches every filename.
            if value.is_empty() || value.trim_end_matches(',').split(',').any(|prefix| name.starts_with(prefix)) { return false; }
        } else if value.split(';').flat_map(|group| group.split(',')).any(|member| member == name) { return false; }
    }
    true
}
// Language providers can be added on either selected path. Do not infer their
// name()/version() from arbitrary custom provider classes. Even a distinct custom
// service is conservative unknown because it may override javafml at discovery.
fn other_selected_libraries(root: &File, paths: &[&str], selected_fml: &str, digest: &mut Sha256) -> bool {
    let paths: std::collections::BTreeSet<_> = paths.iter().flat_map(|p| p.split(':')).filter(|p| *p != selected_fml).collect();
    if paths.len() > 128 { return false; }
    let mut remaining = 96 * 1024 * 1024u64;
    let mut unambiguous = true;
    for path in paths {
        digest.update(path.as_bytes());
        let allowance = remaining.min(32 * 1024 * 1024);
        let bytes = match read_at(root, path, allowance) {
            Ok(bytes) => bytes,
            Err(_) => {
                // A race/read failure must not refund bytes already consumed.
                remaining = remaining.saturating_sub(allowance);
                digest.update(b"unreadable selected library"); unambiguous = false; continue;
            }
        };
        remaining -= bytes.len() as u64;
        digest.update(Sha256::digest(&bytes));
        let Some(mut archive) = runtime_archive(&bytes, 32768) else { unambiguous = false; continue };
        if crate::modmeta::module_declares_language_provider(&mut archive) { unambiguous = false; }
        if archive.file_names().any(|name| matches!(name,
            "META-INF/services/net.neoforged.neoforgespi.language.IModLanguageLoader" |
            "META-INF/services/net.minecraftforge.forgespi.language.IModLanguageProvider" |
            "net/neoforged/fml/javafmlmod/FMLJavaModLanguageProvider.class" |
            "net/neoforged/fml/lowcodemod/LowCodeModLanguageProvider.class" |
            "net/neoforged/fml/loading/JarVersionLookupHandler.class" |
            "net/neoforged/fml/loading/BuiltInLanguageLoader.class")) { unambiguous = false; }
        if let Ok(file) = archive.by_name("META-INF/MANIFEST.MF") {
            // Only the manifest main section matters, not signed per-entry sections.
            let mut bytes = Vec::new();
            if file.take(64 * 1024 + 1).read_to_end(&mut bytes).is_err() { unambiguous = false; continue; }
            let Ok(text) = std::str::from_utf8(&bytes) else { unambiguous = false; continue };
            let mut main = String::new();
            let mut ended = false;
            for line in text.lines() {
                if line.is_empty() { ended = true; break; }
                if let Some(rest) = line.strip_prefix(' ') { main.push_str(rest); }
                else { main.push('\n'); main.push_str(line); }
            }
            if !ended && bytes.len() > 64 * 1024 { unambiguous = false; }
            if main.lines().filter_map(|line| line.split_once(':')).any(|(key, value)|
                key.eq_ignore_ascii_case("FMLModType") && value.trim() == "LANGPROVIDER"
                || key.eq_ignore_ascii_case("Automatic-Module-Name") && value.trim() == "fml_loader") { unambiguous = false; }
        };
    }
    unambiguous
}
pub(super) fn collect(instance: &StoredInstance, root: &File) -> Result<Evidence, String> {
    let metadata = &instance.metadata;
    // A replaced path must not redirect reads away from the admission's original root.
    let current = open_directory_nofollow(&metadata.instance_dir).map_err(|e| e.to_string())?.metadata().map_err(|e| e.to_string())?;
    let pinned = root.metadata().map_err(|e| e.to_string())?;
    if (current.dev(), current.ino()) != (pinned.dev(), pinned.ino()) { return Err("运行环境原目录已变化".into()); }
    let spec = &metadata.launch_spec;
    let mut digest = Sha256::new();
    let environment: std::collections::BTreeMap<_, _> = spec.env.iter().collect();
    digest.update(serde_json::to_vec(&(&spec.java_path, &spec.working_dir, &spec.jvm_args, environment, pinned.dev(), pinned.ino())).map_err(|e| e.to_string())?);
    let mut inherited_java_options = false;
    for key in ["JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "_JAVA_OPTIONS", "CLASSPATH"] {
        use std::os::unix::ffi::OsStrExt;
        digest.update(key.as_bytes());
        if let Some(value) = std::env::var_os(key) {
            inherited_java_options |= !value.is_empty();
            digest.update((value.len() as u64).to_le_bytes()); digest.update(value.as_os_str().as_bytes());
        } else { digest.update(0u64.to_le_bytes()); }
    }
    let mut versions = Vec::new();
    if metadata.loader == Some(ModLoaderType::NeoForge) {
        let mut args = Vec::new();
        let mut supported = !inherited_java_options && spec.working_dir == metadata.instance_dir
            && !spec.env.keys().any(|key| matches!(key.as_str(), "JAVA_TOOL_OPTIONS" | "JDK_JAVA_OPTIONS" | "_JAVA_OPTIONS" | "CLASSPATH"));
        if !supported { audit_reason("working_directory_or_java_options_override"); }
        let mut argfiles = 0;
        for arg in &spec.jvm_args {
            if let Some(path) = arg.strip_prefix('@') {
                argfiles += 1;
                if argfiles > 4 { supported = false; audit_reason("too_many_argument_files"); continue; }
                match read_at(root, path, 128 * 1024) {
                    Ok(bytes) => {
                        digest.update(Sha256::digest(&bytes));
                        match std::str::from_utf8(&bytes) {
                            Ok(text) if !text.contains(['\'', '"', '\\']) => {
                                for line in text.lines() { args.extend(line.split('#').next().unwrap_or("").split_whitespace().map(str::to_owned)); }
                            }
                            _ => { supported = false; audit_reason("unsupported_argument_file_syntax"); }
                        }
                    }
                    Err(_) => { digest.update(b"unreadable argfile"); supported = false; audit_reason("argument_file_unreadable_unsafe_or_over_budget"); }
                }
            } else { args.push(arg.clone()); }
        }
        if args.iter().any(|arg| arg.starts_with('@') || arg.starts_with("-javaagent") || arg.starts_with("-agentlib") || arg.starts_with("-agentpath")
            || arg.starts_with("--class-path=") || arg.starts_with("--module-path=") || arg.starts_with("--upgrade-module-path") || arg.starts_with("-Xbootclasspath") || arg.starts_with("--patch-module") || arg.starts_with("-Djava.system.class.loader") || matches!(arg.as_str(), "-cp" | "-classpath" | "--class-path" | "-jar")) { supported = false; audit_reason("unsupported_class_loading_option"); }
        let classpaths: Vec<_> = args.iter().filter_map(|arg| arg.strip_prefix("-DlegacyClassPath=")).collect();
        let modulepaths: Vec<_> = args.windows(2).filter(|pair| matches!(pair[0].as_str(), "-p" | "--module-path")).map(|pair| pair[1].as_str()).collect();
        let fml_versions: Vec<_> = args.windows(2).filter(|pair| pair[0] == "--fml.fmlVersion").map(|pair| pair[1].as_str()).collect();
        supported &= args.windows(2).filter(|pair| pair[0] == "--launchTarget").map(|pair| pair[1].as_str()).collect::<Vec<_>>() == ["forgeserver"]
            && standard_bootstrap(&args)
            && classpaths.len() == 1 && modulepaths.len() == 1 && fml_versions.len() == 1;
        if !standard_bootstrap(&args) { audit_reason("nonstandard_bootstrap_main"); }
        if classpaths.len() != 1 || modulepaths.len() != 1 || fml_versions.len() != 1 { audit_reason("missing_or_duplicate_runtime_selection"); }
        if classpaths.len() == 1 {
            let candidates: Vec<_> = classpaths[0].split(':').filter(|path| path.contains("/fancymodloader/loader/")).collect();
            if candidates.len() != 1 { audit_reason("selected_fml_not_unique"); }
            if candidates.len() == 1 {
                let path = candidates[0];
                if !bootstrap_keeps_fml(&args, path) { supported = false; audit_reason("bootstrap_ignores_merges_or_overrides_selected_fml"); }
                let selected_paths: Vec<_> = classpaths.iter().chain(modulepaths.iter()).copied().collect();
                let unambiguous = other_selected_libraries(root, &selected_paths, path, &mut digest);
                supported &= unambiguous;
                if !unambiguous { audit_reason("other_selected_library_ambiguous_unreadable_or_over_budget"); }
                // Hash selected evidence even if its provider/manifest contract is invalid.
                match read_at(root, path, 16 * 1024 * 1024) {
                    Ok(bytes) => {
                        digest.update(Sha256::digest(&bytes));
                        if let Some(version) = coordinate(path, "libraries/net/neoforged/fancymodloader/loader/", "loader", "3.") {
                            let mut securejar = false;
                            if let Some(paths) = modulepaths.first() {
                                let selected: Vec<_> = paths.split(':').filter(|p| p.contains("/securejarhandler/")).collect();
                                if selected.len() == 1 && coordinate(selected[0], "libraries/cpw/mods/securejarhandler/", "securejarhandler", "3.").is_some() {
                                    match read_at(root, selected[0], 4 * 1024 * 1024) {
                                        Ok(bytes) => {
                                            digest.update(Sha256::digest(&bytes));
                                            if let Some(mut archive) = runtime_archive(&bytes, 4096) {
                                                securejar = contract_classes(&mut archive, MODULE_CONTRACT);
                                            }
                                        }
                                        Err(_) => digest.update(b"unreadable module version provider"),
                                    }
                                }
                            }
                            if !securejar { audit_reason("module_version_implementation_contract_unproved"); }
                            if fml_versions != [version] { audit_reason("selected_fml_version_disagrees"); }
                            let provider_known = provider_contract(&bytes, version);
                            if !provider_known { audit_reason("language_provider_contract_unproved"); }
                            if supported && securejar && fml_versions == [version] && provider_known {
                                versions = vec![("javafml".into(), version.into()), ("lowcodefml".into(), version.into())];
                            }
                        }
                    }
                    Err(_) => { digest.update(b"unreadable provider"); audit_reason("selected_provider_unreadable_unsafe_or_over_budget"); }
                }
            }
        }
    }
    digest.update(serde_json::to_vec(&versions).map_err(|e| e.to_string())?);
    Ok(Evidence { versions, fingerprint: format!("{:x}", digest.finalize()) })
}

#[cfg(test)]
mod readonly_probe;
#[cfg(test)]
mod tests;
