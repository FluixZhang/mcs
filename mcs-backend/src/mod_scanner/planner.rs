use super::*;

/// The human-readable summary appended to every scan/refresh log.
pub(super) async fn load_hints(dir: &Path) -> Option<crate::installer::staging::ModProviderHints> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || crate::installer::staging::read_mod_provider_hints(&dir))
        .await.ok().flatten().filter(|hints| hints.v == 1)
}

pub(super) fn platform_hint(hints: Option<&crate::installer::staging::ModProviderHints>, hashes: &ModHashes) -> Option<crate::mod_enrichment::PlatformHint> {
    let hint = hints?.lookup(&hashes.sha1, &hashes.sha512)?;
    crate::mod_enrichment::PlatformHint::from_record(&hint.provider, Some(&hint.project_id), hint.version_id.as_deref(), Some(&hint.file_id), None)
}

pub(super) fn refresh_scan_request(req: &RefreshRequest) -> ScanRequest {
    ScanRequest { loader: req.loader, instance_id: req.instance_id.clone(), mods_dir: req.mods_dir.clone(), instance_dir: req.instance_dir.clone(),
        mode: ScanMode::Incremental, trigger: ScanTrigger::Refresh }
}

pub(super) fn summary_log_lines(file_lines: &[String], summary: &ScanSummary) -> Vec<String> {
    let mut lines = file_lines.to_vec();
    lines.push(String::new());
    lines.push(format!(
        "汇总: 状态={} 总数={} 未变={} 触碰={} 移动={} 新增={} 更新={} 解析={} 解析错误={} 富化={} 图标={} 缺失={} 不稳定={}",
        summary.status,
        summary.counts.total,
        summary.counts.unchanged,
        summary.counts.hash_same,
        summary.counts.moved,
        summary.counts.new,
        summary.counts.changed,
        summary.counts.parsed,
        summary.counts.parse_errors,
        summary.counts.enriched,
        summary.counts.assets,
        summary.counts.missing,
        summary.counts.unstable,
    ));
    if let Some(error) = &summary.error {
        lines.push(format!("错误: {error}"));
    }
    lines
}

/// Extract a validated PNG/JPEG/WebP/GIF icon embedded in a jar (fallback when
/// no provider icon was found). Bounded to `max_bytes` and `64 KiB` for manifest reads.
pub(super) fn extract_embedded_icon(jar_path: &Path, max_bytes: u64) -> Option<(Vec<u8>, &'static str)> {
    use std::io::Read;
    let file = std::fs::File::open(jar_path).ok()?;
    let mut zip = zip::ZipArchive::new(file).ok()?;
    let mut candidates: Vec<String> = Vec::new();
    let read_entry = |zip: &mut zip::ZipArchive<std::fs::File>, name: &str, cap: u64| -> Option<Vec<u8>> {
        let mut entry = zip.by_name(name).ok()?;
        if entry.size() == 0 || entry.size() > cap {
            return None;
        }
        let mut buf = Vec::with_capacity(entry.size() as usize);
        std::io::Read::take(&mut entry, cap + 1).read_to_end(&mut buf).ok()?;
        (buf.len() as u64 <= cap).then_some(buf)
    };
    if let Some(bytes) = read_entry(&mut zip, "fabric.mod.json", 512 * 1024) {
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            match val.get("icon") {
                Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
                    candidates.push(s.trim().trim_start_matches('/').to_string());
                }
                Some(serde_json::Value::Object(map)) => {
                    let mut pairs: Vec<(u32, String)> = map
                        .iter()
                        .filter_map(|(k, v)| Some((k.parse::<u32>().unwrap_or(0), v.as_str()?.trim().trim_start_matches('/').to_string())))
                        .collect();
                    pairs.sort_by(|a, b| b.0.cmp(&a.0));
                    candidates.extend(pairs.into_iter().map(|(_, p)| p));
                }
                _ => {}
            }
        }
    }
    for toml_name in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        if let Some(bytes) = read_entry(&mut zip, toml_name, 512 * 1024) {
            if let Ok(text) = std::str::from_utf8(&bytes) {
                if let Ok(val) = toml::from_str::<toml::Value>(text) {
                    if let Some(logo) = val.get("logoFile").and_then(|v| v.as_str()) {
                        candidates.push(logo.trim().trim_start_matches('/').to_string());
                    }
                    if let Some(mods) = val.get("mods").and_then(|v| v.as_array()) {
                        for m in mods {
                            if let Some(logo) = m.get("logoFile").and_then(|v| v.as_str()) {
                                candidates.push(logo.trim().trim_start_matches('/').to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(bytes) = read_entry(&mut zip, "mcmod.info", 512 * 1024) {
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            let items = val
                .as_array()
                .cloned()
                .or_else(|| val.get("modList").and_then(|v| v.as_array()).cloned())
                .unwrap_or_default();
            for item in items {
                if let Some(logo) = item.get("logoFile").and_then(|v| v.as_str()) {
                    candidates.push(logo.trim().trim_start_matches('/').to_string());
                }
            }
        }
    }
    candidates.push("icon.png".into());
    candidates.push("logo.png".into());
    for candidate in candidates {
        if candidate.is_empty() || candidate.contains("..") {
            continue;
        }
        if let Some(bytes) = read_entry(&mut zip, &candidate, max_bytes) {
            if let Some(mime) = crate::mod_enrichment::sniff_image_mime(&bytes) {
                return Some((bytes, mime));
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Planning helpers (pure filesystem, run on the blocking pool)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RawStat {
    pub(super) size: u64,
    pub(super) mtime_ns: i64,
    pub(super) ctime_ns: Option<i64>,
    pub(super) inode: Option<u64>,
}

#[derive(Debug, Clone)]
pub(super) struct DiskEntry {
    pub(super) file: String,
    pub(super) enabled_name: String,
    pub(super) state: FileState,
    pub(super) path: PathBuf,
    pub(super) stat: RawStat,
}

pub(super) struct HashedFile {
    pub(super) disk: DiskEntry,
    pub(super) hashes: ModHashes,
    pub(super) old_same_path: Option<CachedFile>,
    pub(super) stable: bool,
}

pub(super) struct InspectJob {
    pub(super) disk: DiskEntry,
    pub(super) old_same_path: Option<CachedFile>,
    pub(super) force: bool,
}

pub(super) struct ParseJob {
    pub(super) disk: DiskEntry,
    pub(super) hashes: ModHashes,
    pub(super) old_same_path: Option<CachedFile>,
}

// The short-lived per-row scan plan. Boxing the Reuse payload would add an
// allocation per scanned row on the hot path; the enum never outlives a scan.
#[allow(clippy::large_enum_variant)]
pub(super) enum PreparedKind {
    /// Leave the row's parsed content untouched; optionally refresh the stat.
    Touch { update_stat: bool },
    /// Replace the row (parsed anew, reused, or moved).
    Reuse {
        hashes: ModHashes,
        metadata: ModMetadata,
        provided: Vec<ProvidedId>,
        enrichment: Enrichment,
        moved_from: Option<String>,
        enrich_needed: bool,
    },
}

pub(super) struct Prepared {
    pub(super) disk: DiskEntry,
    pub(super) kind: PreparedKind,
    pub(super) log: String,
}

pub(super) struct ScanPlan {
    pub(super) counts: ScanCounts,
    pub(super) touches: Vec<Prepared>,
    pub(super) renames: Vec<Prepared>,
    pub(super) inspect: Vec<InspectJob>,
    pub(super) hashed: Vec<HashedFile>,
}

pub(super) fn plan_scan(
    mods_dir: &Path,
    cached: &[CachedFile],
    mode: ScanMode,
    parser_version: i64,
) -> Result<ScanPlan, ScanError> {
    let entries = enumerate_dir(mods_dir)?;
    let mut plan = ScanPlan {
        counts: ScanCounts::default(),
        touches: Vec::new(),
        renames: Vec::new(),
        inspect: Vec::new(),
        hashed: Vec::new(),
    };
    plan.counts.total = entries.len();

    let by_path: HashMap<&str, &CachedFile> =
        cached.iter().map(|file| (file.file.as_str(), file)).collect();
    // Rename detection keyed by (size, mtime, inode) — inode survives a rename,
    // and ctime does not, so ctime is deliberately excluded here.
    let mut by_rename: HashMap<(u64, i64, Option<u64>), Vec<&CachedFile>> = HashMap::new();
    for file in cached {
        if file.hashes.is_valid() && file.parser_version == parser_version {
            by_rename
                .entry((file.size, file.mtime_ns, file.inode))
                .or_default()
                .push(file);
        }
    }
    let disk_names: std::collections::HashSet<String> =
        entries.iter().map(|entry| entry.file.clone()).collect();
    let mut claimed: std::collections::HashSet<String> = std::collections::HashSet::new();

    for disk in entries {
        let old_same_path = by_path.get(disk.file.as_str()).map(|file| (*file).clone());
        if matches!(mode, ScanMode::Full | ScanMode::Sync) {
            plan.inspect.push(InspectJob {
                disk,
                old_same_path,
                force: true,
            });
            continue;
        }
        if let Some(old) = &old_same_path {
            if old.parser_version == parser_version && stat_key(old) == (disk.stat.size, disk.stat.mtime_ns, disk.stat.ctime_ns, disk.stat.inode) {
                plan.counts.unchanged += 1;
                plan.touches.push(Prepared {
                    disk: disk.clone(),
                    kind: PreparedKind::Touch { update_stat: false },
                    log: format!("{}: 未变化（L0 stat 命中）", disk.file),
                });
                continue;
            }
            plan.inspect.push(InspectJob {
                disk,
                old_same_path,
                force: false,
            });
            continue;
        }
        // No row at this path: try to recognise a rename by the stat signature.
        let key = (disk.stat.size, disk.stat.mtime_ns, disk.stat.inode);
        if disk.stat.size > 0 {
            if let Some(candidates) = by_rename.get(&key) {
                let viable: Vec<&&CachedFile> = candidates
                    .iter()
                    .filter(|candidate| {
                        !disk_names.contains(candidate.file.as_str())
                            && !claimed.contains(&candidate.file)
                    })
                    .collect();
                if viable.len() == 1 {
                    let old = viable[0];
                    claimed.insert(old.file.clone());
                    plan.counts.moved += 1;
                    plan.renames.push(Prepared {
                        disk: disk.clone(),
                        kind: PreparedKind::Reuse {
                            hashes: old.hashes.clone(),
                            metadata: old.metadata.clone(),
                            provided: old.provided.clone(),
                            enrichment: old.enrichment.clone(),
                            moved_from: Some(old.file.clone()),
                            enrich_needed: false,
                        },
                        log: format!("{}: 由 {} 重命名（复用缓存哈希）", disk.file, old.file),
                    });
                    continue;
                }
            }
        }
        plan.inspect.push(InspectJob {
            disk,
            old_same_path: None,
            force: false,
        });
    }
    Ok(plan)
}

pub(super) fn stat_key(file: &CachedFile) -> (u64, i64, Option<i64>, Option<u64>) {
    (file.size, file.mtime_ns, file.ctime_ns, file.inode)
}

pub(super) fn inspect_file(path: &Path, _force: bool, old: Option<CachedFile>) -> HashedFile {
    let before = match read_stat(path) {
        Ok(stat) => stat,
        Err(_) => {
            return HashedFile {
                disk: placeholder_disk(path),
                hashes: ModHashes::default(),
                old_same_path: old,
                stable: false,
            };
        }
    };
    let hashes = match old.as_ref().filter(|c| {
        c.hashes.is_valid() && !c.hashes.sha1.is_empty() && !c.hashes.sha256.is_empty()
    }) {
        Some(cached) => match hash_file_sha512(path) {
            Ok(sha512) if sha512 == cached.hashes.sha512 => cached.hashes.clone(),
            Ok(_) => hash_file(path).unwrap_or_default(),
            Err(_) => ModHashes::default(),
        },
        None => hash_file(path).unwrap_or_default(),
    };
    let after = read_stat(path).ok();
    let stable = after.as_ref() == Some(&before) && hashes.is_valid();
    HashedFile {
        disk: DiskEntry {
            file: file_name(path),
            enabled_name: split_state(&file_name(path))
                .map(|(name, _)| name)
                .unwrap_or_else(|| file_name(path)),
            state: split_state(&file_name(path))
                .map(|(_, state)| state)
                .unwrap_or(FileState::Enabled),
            path: path.to_path_buf(),
            stat: after.unwrap_or(before),
        },
        hashes,
        old_same_path: old,
        stable,
    }
}


fn placeholder_disk(path: &Path) -> DiskEntry {
    let file = file_name(path);
    DiskEntry {
        enabled_name: split_state(&file).map(|(name, _)| name).unwrap_or_else(|| file.clone()),
        state: split_state(&file).map(|(_, state)| state).unwrap_or(FileState::Enabled),
        file,
        path: path.to_path_buf(),
        stat: RawStat {
            size: 0,
            mtime_ns: 0,
            ctime_ns: None,
            inode: None,
        },
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Enumerate the mods directory. Any error (including a per-entry error) aborts
/// the whole plan so a failed enumeration can never be mistaken for an empty
/// directory and erase the cache.
pub(super) fn enumerate_dir(mods_dir: &Path) -> Result<Vec<DiskEntry>, ScanError> {
    let meta = std::fs::symlink_metadata(mods_dir).map_err(|error| ScanError::Enumerate(error.to_string()))?;
    if !meta.is_dir() || meta.file_type().is_symlink() { return Err(ScanError::Enumerate("mods must be a real directory".into())); }
    let read_dir = std::fs::read_dir(mods_dir)
        .map_err(|error| ScanError::Enumerate(format!("{}: {error}", mods_dir.display())))?;
    let mut out = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|error| ScanError::Enumerate(error.to_string()))?;
        let file_type = entry.file_type().map_err(|error| ScanError::Enumerate(error.to_string()))?;
        if file_type.is_symlink() || !file_type.is_file() {
            continue;
        }
        let file = entry.file_name().to_string_lossy().to_string();
        if file.starts_with('.') {
            continue;
        }
        let Some((enabled_name, state)) = split_state(&file) else {
            continue;
        };
        let stat = read_stat(&entry.path()).map_err(|error| ScanError::Enumerate(error.to_string()))?;
        out.push(DiskEntry {
            file,
            enabled_name,
            state,
            path: entry.path(),
            stat,
        });
    }
    out.sort_by(|a, b| a.file.cmp(&b.file));
    Ok(out)
}

pub(super) fn read_stat(path: &Path) -> std::io::Result<RawStat> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.file_type().is_symlink() { return Err(std::io::Error::other("not a regular mod file")); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mtime_ns = meta
            .mtime()
            .saturating_mul(1_000_000_000)
            .saturating_add(meta.mtime_nsec());
        let ctime_ns = meta
            .ctime()
            .saturating_mul(1_000_000_000)
            .saturating_add(meta.ctime_nsec());
        Ok(RawStat {
            size: meta.len(),
            mtime_ns,
            ctime_ns: Some(ctime_ns),
            inode: Some(meta.ino()),
        })
    }
    #[cfg(not(unix))]
    {
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos() as i64)
            .unwrap_or(0);
        Ok(RawStat {
            size: meta.len(),
            mtime_ns,
            ctime_ns: None,
            inode: None,
        })
    }
}

