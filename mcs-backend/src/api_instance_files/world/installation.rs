//! Evidence about top-level mod-management artifacts, not successful loading.
//! Nested dependencies are not separate manageable installations. Their presence
//! does not prevent proving that no top-level squaremap artifact is installed.
use super::*;
use crate::modpack::ModLoaderType;
use std::{
    fs::{File, Metadata},
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    time::{Duration, Instant},
};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Installation {
    pub installed: Option<bool>,
    pub enabled: Option<bool>,
    pub state: &'static str,
}
impl Installation {
    fn unknown(installed: Option<bool>) -> Self {
        Self { installed, enabled: None, state: "unknown" }
    }
    fn known(installed: bool, enabled: bool) -> Self {
        Self {
            installed: Some(installed),
            enabled: Some(enabled),
            state: if enabled { "enabled" } else if installed { "disabled" } else { "absent" },
        }
    }
}

// Charge bytes actually read, not unrelated textures/classes or nested JARs.
// Seek-only archive payloads can be large without consuming the scan budget.
struct MetadataReader<'a> {
    file: &'a mut File,
    remaining: &'a mut u64,
    local: u64,
    started: Instant,
}
impl Read for MetadataReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() { return Ok(0); }
        let limit = self.local.min(*self.remaining).min(buf.len() as u64) as usize;
        if limit == 0 || self.started.elapsed() > Duration::from_secs(5) {
            return Err(io::Error::other("mod metadata scan budget exhausted"));
        }
        let count = self.file.read(&mut buf[..limit])?;
        self.local -= count as u64;
        *self.remaining -= count as u64;
        Ok(count)
    }
}
impl Seek for MetadataReader<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

// Prefer NeoForge's own descriptor; early NeoForge versions used mods.toml.
// A malformed preferred descriptor must not fall back to a more favorable one.
fn identity(mut input: impl Read + Seek, loader: ModLoaderType) -> Option<bool> {
    crate::api_mods::additions::validation::preflight_directory(&mut input, 32768).ok()?;
    let mut zip = zip::ZipArchive::new(input).ok()?;
    let descriptors: &[&str] = match loader {
        ModLoaderType::Fabric => &["fabric.mod.json"],
        ModLoaderType::NeoForge => &["META-INF/neoforge.mods.toml", "META-INF/mods.toml"],
        _ => return None,
    };
    for name in descriptors {
        let descriptor = match zip.by_name(name) {
            Ok(d) => d,
            Err(zip::result::ZipError::FileNotFound) => continue,
            Err(_) => return None,
        };
        if descriptor.size() > 65536 { return None; }
        let mut data = Vec::new();
        descriptor.take(65537).read_to_end(&mut data).ok()?;
        if data.len() > 65536 { return None; }
        return if loader == ModLoaderType::Fabric {
            let value = serde_json::from_slice::<Value>(&data).ok()?;
            let id = value["id"].as_str().filter(|id| !id.is_empty())?;
            Some(id == "squaremap")
        } else {
            let value = std::str::from_utf8(&data).ok()?.parse::<toml::Value>().ok()?;
            let mods = value.get("mods")?.as_array()?;
            if mods.is_empty() { return None; }
            let ids: Option<Vec<_>> = mods.iter().map(|m| m.get("modId")?.as_str()).collect();
            let ids = ids?;
            if ids.iter().any(|id| id.is_empty()) { return None; }
            Some(ids.contains(&"squaremap"))
        };
    }
    Some(false)
}

fn stamp(m: &Metadata) -> (u64, u64, u64, u64, i64, i64, i64, i64) {
    (m.dev(), m.ino(), m.len(), m.nlink(), m.ctime(), m.ctime_nsec(), m.mtime(), m.mtime_nsec())
}
fn unchanged(r: &Root, path: &str, file: &File, before: &Metadata) -> Option<()> {
    let current = r.open(path).ok()?.metadata().ok()?;
    (stamp(before) == stamp(&file.metadata().ok()?) && stamp(before) == stamp(&current))
        .then_some(())
}
fn inspect(r: &Root, path: &str, loader: ModLoaderType, remaining: &mut u64, started: Instant) -> Option<bool> {
    let mut file = r.open(path).ok()?;
    let before = file.metadata().ok()?;
    if !before.is_file() { return None; }
    let found = identity(MetadataReader {
        file: &mut file, remaining, local: 8 * 1024 * 1024, started,
    }, loader);
    // Detect in-place writes, unlink/replacement, and changed link safety. Keep
    // the original descriptor pinned while reopening the same confined path.
    unchanged(r, path, &file, &before)?;
    found
}

pub(super) fn scan(r: &Root, loader: Option<ModLoaderType>) -> Installation {
    let Some(loader @ (ModLoaderType::Fabric | ModLoaderType::NeoForge)) = loader else {
        return Installation::unknown(None);
    };
    let started = Instant::now();
    let directory = match r.open("mods").and_then(|f| Ok(f.metadata()?)) {
        Ok(m) if m.is_dir() => m,
        Err(Error(404, _)) => return Installation::known(false, false),
        _ => return Installation::unknown(None),
    };
    let (mut names, truncated) = match r.names("mods", 1024) {
        Ok(x) => x,
        Err(_) => return Installation::unknown(None),
    };
    names.retain(|n| !n.starts_with('.') && crate::api_mods::additions::validation::base_jar_name(n).is_some());
    // Names are scheduling hints only. Inspect enabled candidates first so a
    // disabled copy cannot consume the entire budget before an enabled copy.
    names.sort_by_key(|n| (!n.ends_with(".jar"), !n.to_ascii_lowercase().contains("squaremap")));
    let mut remaining = 64 * 1024 * 1024u64;
    let mut uncertain = truncated;
    let mut installed = false;
    for n in names {
        match inspect(r, &format!("mods/{n}"), loader, &mut remaining, started) {
            Some(true) if n.ends_with(".jar") => return Installation::known(true, true),
            Some(true) => installed = true,
            None => uncertain = true,
            Some(false) => (),
        }
    }
    uncertain |= !r.open("mods").and_then(|f| Ok(f.metadata()?))
        .is_ok_and(|current| stamp(&directory) == stamp(&current));
    if uncertain {
        // A disabled match proves presence, but an unread candidate might be an
        // enabled copy. Preserve the positive fact without guessing enablement.
        Installation::unknown(installed.then_some(true))
    } else {
        Installation::known(installed, false)
    }
}

#[cfg(test)]
mod tests;
