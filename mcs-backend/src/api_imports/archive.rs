//! Bounded archive inspection: identification, safe extraction and manifest parsing.
//!
//! Only the two standard provider manifests are accepted (`manifest.json` for
//! CurseForge, `modrinth.index.json` for Modrinth). A generic server ZIP has no
//! trustworthy version/loader identity, so it is rejected honestly instead of
//! guessing a Minecraft version. Uploaded scripts are never executed: archives are
//! treated as inert data.
use crate::modpack::ModLoaderType;
use serde_json::{json, Value};
use std::path::Path;

/// Manifests larger than this are rejected before parsing (DoS bound).
pub const MAX_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;
/// Extraction bounds: entry count, per-file size and total actual bytes.
pub const MAX_ENTRIES: usize = 20_000;
pub const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShaAlgo {
    Sha1,
    Sha512,
}

#[derive(Debug, Clone)]
pub struct Parsed {
    /// Provider/format label: `curseforge`, `modrinth` or `server`.
    pub format: &'static str,
    /// Detected archive layout: `curseforge_manifest`, `modrinth_index` or
    /// `prism_instance`.
    pub layout: &'static str,
    pub name: Option<String>,
    pub pack_version: Option<String>,
    pub mc_version: String,
    pub loader: Option<ModLoaderType>,
    pub loader_version: Option<String>,
    pub mod_count: usize,
    pub dependencies: Vec<Value>,
    pub warnings: Vec<String>,
}

/// Extract the archive into a fresh, private directory with bounded streaming
/// (2 GiB / 20 000 entries / 512 MiB per file, actual bytes counted) and
/// traversal/symlink/duplicate rejection. `cancel` is polled between entries and
/// chunks; `progress` is invoked after each entry with (entries, actual bytes,
/// total entries). Returns the final (entries, actual bytes) so callers can log
/// one accurate completion line.
pub fn extract_with_progress(
    archive: &Path,
    dest: &Path,
    cancel: &dyn Fn() -> bool,
    mut progress: impl FnMut(usize, u64, usize),
) -> Result<(usize, u64), String> {
    use std::io::{Read, Write};
    if archive.symlink_metadata().is_err() {
        return Err("Uploaded archive is missing".into());
    }
    if let Ok(meta) = std::fs::symlink_metadata(dest) {
        if meta.file_type().is_symlink() {
            return Err("Inspection directory must not be a symlink".into());
        }
        std::fs::remove_dir_all(dest).map_err(|_| "Cannot reset inspection directory")?;
    }
    std::fs::create_dir_all(dest).map_err(|_| "Cannot create inspection directory")?;
    let mut archive = zip::ZipArchive::new(
        std::fs::File::open(archive).map_err(|_| "Invalid ZIP: cannot open archive".to_string())?,
    )
    .map_err(|error| format!("Invalid ZIP: {error}"))?;
    if archive.len() > MAX_ENTRIES {
        return Err("ZIP entry count limit exceeded".into());
    }
    let total_entries = archive.len();
    let mut seen = std::collections::HashMap::<String, bool>::new();
    let mut total = 0u64;
    let mut count = 0usize;
    for index in 0..archive.len() {
        if cancel() {
            return Err("Extraction cancelled".into());
        }
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("Invalid ZIP entry: {error}"))?;
        let name = entry.name().strip_suffix('/').unwrap_or(entry.name()).to_string();
        crate::installer::staging::validate_relative_path(&name).map_err(|error| error.to_string())?;
        let directory = entry.is_dir();
        if let Some(mode) = entry.unix_mode() {
            let kind = mode & 0o170000;
            if kind != 0 && kind != if directory { 0o040000 } else { 0o100000 } {
                return Err("ZIP symlinks and special files are forbidden".into());
            }
        }
        // Case-folding also prevents aliases/conflicts on case-insensitive filesystems.
        let key = name.to_lowercase();
        if seen.insert(key.clone(), directory).is_some() {
            return Err("Duplicate ZIP entry".into());
        }
        let mut ancestor = Path::new(&key).parent();
        while let Some(parent) = ancestor {
            if seen.get(&parent.to_string_lossy().to_string()) == Some(&false) {
                return Err("ZIP file/directory conflict".into());
            }
            ancestor = parent.parent();
        }
        if !directory && seen.keys().any(|p| p.starts_with(&(key.clone() + "/"))) {
            return Err("ZIP file/directory conflict".into());
        }
        let out = dest.join(&name);
        if directory {
            if std::fs::symlink_metadata(&out).is_ok_and(|meta| !meta.is_dir() || meta.file_type().is_symlink()) {
                return Err("ZIP path conflict".into());
            }
            std::fs::create_dir_all(&out).map_err(|_| "Cannot create extracted directory".to_string())?;
        } else {
            if entry.size() > MAX_FILE_BYTES {
                return Err("ZIP file size limit exceeded".into());
            }
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent).map_err(|_| "Cannot create extracted directory".to_string())?;
            }
            // create_new prevents clobbering archive entries or pre-existing symlinks.
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&out)
                .map_err(|_| "ZIP path conflict".to_string())?;
            let mut size = 0u64;
            let mut buffer = [0u8; 64 * 1024];
            loop {
                if cancel() {
                    return Err("Extraction cancelled".into());
                }
                let read = entry.read(&mut buffer).map_err(|_| "ZIP read failed".to_string())?;
                if read == 0 {
                    break;
                }
                size += read as u64;
                total += read as u64;
                if size > MAX_FILE_BYTES || total > MAX_TOTAL_BYTES {
                    return Err("ZIP actual extracted byte limit exceeded".into());
                }
                output
                    .write_all(&buffer[..read])
                    .map_err(|_| "Cannot write extracted file".to_string())?;
            }
            // Never restore archive permissions (in particular setuid/setgid/executable).
        }
        count += 1;
        progress(count, total, total_entries);
    }
    Ok((count, total))
}

/// Convenience wrapper without progress or cancellation, used by tests.
#[cfg(test)]
fn extract(archive: &Path, dest: &Path) -> Result<(), String> {
    extract_with_progress(archive, dest, &|| false, |_, _, _| {}).map(|_| ())
}

/// Detect the manifest/layout present in an already extracted directory.
#[allow(dead_code)]
pub fn identify(dir: &Path) -> Option<&'static str> {
    if dir.join("manifest.json").is_file() {
        Some("curseforge")
    } else if dir.join("modrinth.index.json").is_file() {
        Some("modrinth")
    } else if dir.join("mmc-pack.json").is_file() {
        Some("prism")
    } else {
        None
    }
}

pub fn parse(dir: &Path) -> Result<Parsed, String> {
    if dir.join("manifest.json").is_file() {
        parse_curseforge(&dir.join("manifest.json"))
    } else if dir.join("modrinth.index.json").is_file() {
        parse_modrinth(&dir.join("modrinth.index.json"))
    } else if dir.join("mmc-pack.json").is_file() {
        parse_prism(dir)
    } else {
        Err(
            "Unsupported archive: expected a CurseForge manifest.json, a Modrinth modrinth.index.json, \
             or a PrismLauncher mmc-pack.json. Generic server ZIPs carry no trustworthy version/loader identity."
                .into(),
        )
    }
}

/// Detect whether an extracted server layout has a runnable entrypoint. Used to
/// warn that a provider "server pack" (for example a PrismLauncher instance) is
/// not yet an out-of-the-box server and still needs construction.
pub fn server_entrypoint_ready(dir: &Path) -> bool {
    const FILES: &[&str] = &[
        "server.jar",
        "start.sh",
        "start.bat",
        "run.sh",
        "run.bat",
        "fabric-server-launch.jar",
    ];
    for name in FILES {
        if dir.join(name).is_file() {
            return true;
        }
    }
    if scan_for_args(&dir.join("libraries"), 0) {
        return true;
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if (name.starts_with("forge-") || name.starts_with("neoforge-")) && name.ends_with(".jar") {
                return true;
            }
        }
    }
    false
}

fn scan_for_args(dir: &Path, depth: usize) -> bool {
    if depth > 6 {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if scan_for_args(&path, depth + 1) {
                return true;
            }
        } else if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with("_args.txt"))
        {
            return true;
        }
    }
    false
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|_| "Manifest file is unreadable".to_string())?;
    if meta.len() > MAX_MANIFEST_BYTES {
        return Err(format!(
            "Manifest exceeds the {} MiB inspection limit",
            MAX_MANIFEST_BYTES / 1024 / 1024
        ));
    }
    std::fs::read(path).map_err(|_| "Manifest file is unreadable".to_string())
}

fn parse_curseforge(path: &Path) -> Result<Parsed, String> {
    let value: Value = serde_json::from_slice(&read_bounded(path)?)
        .map_err(|error| format!("Invalid CurseForge manifest.json: {error}"))?;
    let mc_version = value
        .pointer("/minecraft/version")
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
        .ok_or("CurseForge manifest is missing minecraft.version")?
        .to_string();
    let name = non_empty(value.get("name").and_then(Value::as_str));
    let pack_version = non_empty(value.get("version").and_then(Value::as_str));
    let mod_count = value
        .get("files")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);

    let mut loader = None;
    let mut loader_version = None;
    let mut dependencies = Vec::new();
    if let Some(loaders) = value.pointer("/minecraft/modLoaders").and_then(Value::as_array) {
        for (index, entry) in loaders.iter().enumerate() {
            let Some(id) = entry.get("id").and_then(Value::as_str) else {
                continue;
            };
            let (parsed_loader, parsed_version) = split_loader_id(id);
            dependencies.push(json!({
                "name": loader_slug(id),
                "version": parsed_version,
                "primary": entry.get("primary").and_then(Value::as_bool).unwrap_or(index == 0),
            }));
            if index == 0 {
                loader = parsed_loader;
                loader_version = parsed_version;
            }
        }
    }

    let mut warnings = Vec::new();
    if mod_count == 0 {
        warnings.push("CurseForge manifest lists no files".into());
    }
    Ok(Parsed {
        format: "curseforge",
        layout: "curseforge_manifest",
        name,
        pack_version,
        mc_version,
        loader,
        loader_version,
        mod_count,
        dependencies,
        warnings,
    })
}

fn parse_modrinth(path: &Path) -> Result<Parsed, String> {
    let value: Value = serde_json::from_slice(&read_bounded(path)?)
        .map_err(|error| format!("Invalid modrinth.index.json: {error}"))?;
    let mc_version = value
        .pointer("/dependencies/minecraft")
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
        .ok_or("Modrinth index is missing dependencies.minecraft")?
        .to_string();
    let name = non_empty(value.get("name").and_then(Value::as_str));
    let pack_version = non_empty(value.get("versionId").and_then(Value::as_str));
    let mod_count = value
        .get("files")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);

    let mut loader = None;
    let mut loader_version = None;
    let mut dependencies = Vec::new();
    if let Some(map) = value.get("dependencies").and_then(Value::as_object) {
        for (key, entry) in map {
            if key == "minecraft" {
                continue;
            }
            let version = entry.as_str().map(str::to_string);
            dependencies.push(json!({ "name": key, "version": version }));
            if loader.is_none() {
                if let Some(kind) = loader_from_key(key) {
                    loader = Some(kind);
                    loader_version = version;
                }
            }
        }
    }

    let mut warnings = Vec::new();
    if value
        .get("formatVersion")
        .and_then(Value::as_u64)
        .is_some_and(|v| v != 1)
    {
        warnings.push("Unrecognized Modrinth index formatVersion".into());
    }
    if mod_count == 0 {
        warnings.push("Modrinth index lists no files".into());
    }
    Ok(Parsed {
        format: "modrinth",
        layout: "modrinth_index",
        name,
        pack_version,
        mc_version,
        loader,
        loader_version,
        mod_count,
        dependencies,
        warnings,
    })
}

/// Parse a PrismLauncher/MultiMC instance export (`mmc-pack.json`). The
/// components declare the exact Minecraft and loader versions, which is the
/// only trustworthy metadata available for such an archive.
fn parse_prism(dir: &Path) -> Result<Parsed, String> {
    let value: Value = serde_json::from_slice(&read_bounded(&dir.join("mmc-pack.json"))?)
        .map_err(|error| format!("Invalid mmc-pack.json: {error}"))?;
    let components = value
        .get("components")
        .and_then(Value::as_array)
        .ok_or("mmc-pack.json is missing components")?;
    let mut mc_version = None;
    let mut loader = None;
    let mut loader_version = None;
    let mut dependencies = Vec::new();
    for component in components {
        let uid = component.get("uid").and_then(Value::as_str).unwrap_or("");
        let version = component.get("version").and_then(Value::as_str);
        match uid {
            "net.minecraft" => mc_version = version.map(str::to_string),
            "net.fabricmc.fabric-loader" => {
                loader = Some(ModLoaderType::Fabric);
                loader_version = version.map(str::to_string);
            }
            "net.minecraftforge" => {
                loader = Some(ModLoaderType::Forge);
                loader_version = version.map(str::to_string);
            }
            "net.neoforged" => {
                loader = Some(ModLoaderType::NeoForge);
                loader_version = version.map(str::to_string);
            }
            "org.quiltmc.quilt-loader" => {
                loader = Some(ModLoaderType::Quilt);
                loader_version = version.map(str::to_string);
            }
            _ => {}
        }
    }
    let mc_version = mc_version.ok_or("mmc-pack.json does not declare net.minecraft")?;
    let (name, pack_version) = read_instance_cfg(dir);
    if let Some(version) = &loader_version {
        dependencies.push(json!({ "name": "loader", "version": version }));
    }
    Ok(Parsed {
        format: "server",
        layout: "prism_instance",
        name,
        pack_version,
        mc_version,
        loader,
        loader_version,
        mod_count: 0,
        dependencies,
        warnings: Vec::new(),
    })
}

/// Best-effort pack name/version from a Prism `instance.cfg` (INI).
fn read_instance_cfg(dir: &Path) -> (Option<String>, Option<String>) {
    let Ok(bytes) = std::fs::read(dir.join("instance.cfg")) else {
        return (None, None);
    };
    if bytes.len() > 256 * 1024 {
        return (None, None);
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut name = None;
    let mut version = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "ManagedPackName" | "name" => name = Some(value.to_string()),
            "ManagedPackVersionName" | "ManagedPackVersionID" => {
                version.get_or_insert_with(|| value.to_string());
            }
            _ => {}
        }
    }
    (name, version)
}

/// Streaming whole-file hash, used for strict provider source matching.
pub fn sha_hex(path: &Path, algo: ShaAlgo) -> Result<String, String> {
    use sha1::Digest as _;
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|_| "Archive is unreadable".to_string())?;
    let mut buffer = [0u8; 128 * 1024];
    match algo {
        ShaAlgo::Sha1 => {
            let mut hasher = sha1::Sha1::new();
            loop {
                let read = file.read(&mut buffer).map_err(|_| "Archive read failed")?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
            Ok(hex(&hasher.finalize()))
        }
        ShaAlgo::Sha512 => {
            let mut hasher = sha2::Sha512::new();
            loop {
                let read = file.read(&mut buffer).map_err(|_| "Archive read failed")?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
            Ok(hex(&hasher.finalize()))
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from_digit((byte >> 4) as u32, 16).unwrap());
        out.push(char::from_digit((byte & 0x0f) as u32, 16).unwrap());
    }
    out
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// Split a CurseForge loader id such as `forge-47.3.0` / `fabric-0.15.11`.
fn split_loader_id(id: &str) -> (Option<ModLoaderType>, Option<String>) {
    let lower = id.to_ascii_lowercase();
    let (loader, rest) = if let Some(rest) = lower.strip_prefix("neoforge-") {
        (Some(ModLoaderType::NeoForge), rest)
    } else if let Some(rest) = lower.strip_prefix("forge-") {
        (Some(ModLoaderType::Forge), rest)
    } else if let Some(rest) = lower.strip_prefix("fabric-") {
        (Some(ModLoaderType::Fabric), rest)
    } else if let Some(rest) = lower.strip_prefix("quilt-") {
        (Some(ModLoaderType::Quilt), rest)
    } else if lower == "neoforge" {
        (Some(ModLoaderType::NeoForge), "")
    } else if lower == "forge" {
        (Some(ModLoaderType::Forge), "")
    } else {
        (None, "")
    };
    let version = non_empty(Some(rest));
    (loader, version)
}

fn loader_slug(id: &str) -> String {
    id.split('-').next().unwrap_or(id).to_ascii_lowercase()
}

fn loader_from_key(key: &str) -> Option<ModLoaderType> {
    match key {
        "neoforge" => Some(ModLoaderType::NeoForge),
        "forge" => Some(ModLoaderType::Forge),
        "fabric-loader" | "fabric" => Some(ModLoaderType::Fabric),
        "quilt-loader" | "quilt" => Some(ModLoaderType::Quilt),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_zip(path: &Path, build: impl FnOnce(&mut zip::write::ZipWriter<std::fs::File>)) {
        let file = std::fs::File::create(path).unwrap();
        let mut writer = zip::write::ZipWriter::new(file);
        build(&mut writer);
        writer.finish().unwrap();
    }

    fn write_file(
        writer: &mut zip::write::ZipWriter<std::fs::File>,
        name: &str,
        bytes: &[u8],
    ) {
        writer
            .start_file(name, zip::write::FileOptions::<()>::default())
            .unwrap();
        writer.write_all(bytes).unwrap();
    }

    #[test]
    fn parses_standard_curseforge_manifest() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("manifest.json"),
            br#"{
                "minecraft": {"version": "1.20.1", "modLoaders": [{"id": "forge-47.3.0", "primary": true}]},
                "name": "A Test Pack", "version": "2.1.0",
                "files": [{"projectID": 1, "fileID": 2, "required": true}]
            }"#,
        )
        .unwrap();
        let parsed = parse(dir.path()).unwrap();
        assert_eq!(parsed.format, "curseforge");
        assert_eq!(parsed.mc_version, "1.20.1");
        assert_eq!(parsed.loader, Some(ModLoaderType::Forge));
        assert_eq!(parsed.loader_version.as_deref(), Some("47.3.0"));
        assert_eq!(parsed.name.as_deref(), Some("A Test Pack"));
        assert_eq!(parsed.pack_version.as_deref(), Some("2.1.0"));
        assert_eq!(parsed.mod_count, 1);
        assert_eq!(parsed.dependencies.len(), 1);
    }

    #[test]
    fn parses_standard_modrinth_index() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("modrinth.index.json"),
            br#"{
                "formatVersion": 1, "game": "minecraft", "versionId": "v3", "name": "MR Pack",
                "dependencies": {"minecraft": "1.20.4", "neoforge": "20.4.237"},
                "files": [{"path": "mods/a.jar", "hashes": {"sha1": "x"}, "downloads": [], "fileSize": 1}]
            }"#,
        )
        .unwrap();
        let parsed = parse(dir.path()).unwrap();
        assert_eq!(parsed.format, "modrinth");
        assert_eq!(parsed.mc_version, "1.20.4");
        assert_eq!(parsed.loader, Some(ModLoaderType::NeoForge));
        assert_eq!(parsed.loader_version.as_deref(), Some("20.4.237"));
        assert_eq!(parsed.name.as_deref(), Some("MR Pack"));
        assert_eq!(parsed.mod_count, 1);
    }

    #[test]
    fn rejects_generic_server_zip_honestly() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("server.jar"), b"not a manifest").unwrap();
        std::fs::write(dir.path().join("eula.txt"), b"eula=true").unwrap();
        let error = parse(dir.path()).unwrap_err();
        assert!(error.contains("Generic server ZIPs"), "{error}");
        assert!(!error.contains("1.20.1"), "must not guess a version: {error}");
    }

    #[test]
    fn extraction_counts_actual_bytes_and_rejects_traversal_and_symlinks() {
        let temp = tempfile::tempdir().unwrap();

        // Path traversal is rejected.
        let traversal = temp.path().join("traversal.zip");
        write_zip(&traversal, |writer| write_file(writer, "../escape.txt", b"x"));
        let dest = temp.path().join("out1");
        assert!(extract(&traversal, &dest).is_err());

        // Duplicate entries are rejected.
        let duplicate = temp.path().join("duplicate.zip");
        write_zip(&duplicate, |writer| {
            write_file(writer, "mods/a.jar", b"one");
            write_file(writer, "mods/A.jar", b"two");
        });
        assert!(extract(&duplicate, &temp.path().join("out2")).is_err());

        // Symlink entries are rejected.
        let symlink = temp.path().join("symlink.zip");
        write_zip(&symlink, |writer| {
            writer
                .add_symlink("link", "../target", zip::write::FileOptions::<()>::default())
                .unwrap();
        });
        assert!(extract(&symlink, &temp.path().join("out3")).is_err());

        // A well-formed archive extracts within limits.
        let good = temp.path().join("good.zip");
        write_zip(&good, |writer| {
            write_file(writer, "manifest.json", b"{}");
            write_file(writer, "overrides/config.txt", b"ok");
        });
        let good_dest = temp.path().join("out4");
        extract(&good, &good_dest).unwrap();
        assert!(good_dest.join("overrides/config.txt").is_file());
    }

    #[test]
    fn whole_file_hashes_match_known_vectors() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("blob.bin");
        std::fs::write(&file, b"abc").unwrap();
        assert_eq!(
            sha_hex(&file, ShaAlgo::Sha1).unwrap(),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            sha_hex(&file, ShaAlgo::Sha512).unwrap(),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
    }

    #[test]
    fn parses_prism_instance_export() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("mmc-pack.json"),
            br#"{"formatVersion":1,"components":[
                {"uid":"org.lwjgl3","version":"3.3.3"},
                {"uid":"net.minecraft","version":"1.20.6"},
                {"uid":"net.fabricmc.fabric-loader","version":"0.19.3"}]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("instance.cfg"),
            "ManagedPackName=Fabulously Optimized\nManagedPackVersionName=5.13.0\n",
        )
        .unwrap();
        let parsed = parse(dir.path()).unwrap();
        assert_eq!(parsed.layout, "prism_instance");
        assert_eq!(parsed.format, "server");
        assert_eq!(parsed.mc_version, "1.20.6");
        assert_eq!(parsed.loader, Some(ModLoaderType::Fabric));
        assert_eq!(parsed.loader_version.as_deref(), Some("0.19.3"));
        assert_eq!(parsed.name.as_deref(), Some("Fabulously Optimized"));
        assert_eq!(parsed.pack_version.as_deref(), Some("5.13.0"));
        // A Prism export is not an out-of-the-box server.
        assert!(!server_entrypoint_ready(dir.path()));
    }

    #[test]
    fn server_entrypoint_detection() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!server_entrypoint_ready(dir.path()));
        std::fs::write(dir.path().join("start.sh"), b"#!/bin/sh").unwrap();
        assert!(server_entrypoint_ready(dir.path()));
    }

    /// Manual cross-check against a real provider archive. Set `MCS_SAMPLE_ZIP`
    /// and/or `MCS_SAMPLE_SERVER_ZIP` to downloaded CurseForge/Modrinth packs to
    /// inspect their parsed identity and whole-file hashes; a no-op otherwise.
    #[test]
    fn manual_sample_archive_check() {
        for key in ["MCS_SAMPLE_ZIP", "MCS_SAMPLE_SERVER_ZIP"] {
            let Ok(path) = std::env::var(key) else {
                continue;
            };
            let path = Path::new(&path);
            let dir = tempfile::tempdir().unwrap();
            extract(path, dir.path()).unwrap();
            let parsed = parse(dir.path()).unwrap();
            eprintln!("{key} parsed={parsed:?} ready={}", server_entrypoint_ready(dir.path()));
            eprintln!("{key} sha1={}", sha_hex(path, ShaAlgo::Sha1).unwrap());
            eprintln!("{key} sha512={}", sha_hex(path, ShaAlgo::Sha512).unwrap());
        }
    }
}
