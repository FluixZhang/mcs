//! Portable export and import of bridge artifacts together with their
//! verification/compatibility evidence (`compatibility.sqlite3`).
//!
//! Exporting produces a self-contained ZIP archive containing:
//! - `bundle.json`: format metadata, all artifact manifests, and all evidence rows
//! - `objects/<sha256>.jar`: the immutable JAR bytes for every exported artifact
//!
//! Importing validates every manifest, verifies SHA-256 and JAR mod identity,
//! skips duplicate artifacts and duplicate/lower-priority evidence, and writes
//! all objects and manifests atomically under `StoreGuard`.

use super::*;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;
use std::io::{Cursor, Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub const BUNDLE_FORMAT_VERSION: u32 = 1;
const BUNDLE_MANIFEST_ENTRY: &str = "bundle.json";
const MAX_BUNDLE_JSON_BYTES: u64 = 32 * 1024 * 1024;
const MAX_BUNDLE_ENTRIES: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleEvidence {
    pub artifact_id: String,
    pub sha256: String,
    pub mc_version: String,
    pub loader: String,
    pub loader_version: String,
    pub criteria: String,
    pub passed: bool,
    #[serde(default)]
    pub kind: EvidenceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_low: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_high: Option<String>,
    #[serde(default)]
    pub recorded_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BridgeBundleManifest {
    pub format_version: u32,
    pub exported_at_ms: u64,
    pub artifacts: Vec<BridgeArtifactManifest>,
    pub evidence: Vec<BundleEvidence>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BundleImportMode {
    #[default]
    Merge,
    Overwrite,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BundleImportReport {
    pub artifacts_imported: usize,
    pub artifacts_skipped: usize,
    #[serde(default)]
    pub artifacts_removed: usize,
    pub evidence_imported: usize,
    pub evidence_skipped: usize,
    #[serde(default)]
    pub evidence_removed: usize,
    pub targets_registered: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct BundleImportOutcome {
    pub report: BundleImportReport,
    pub verified_targets: Vec<(String, String, String)>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn open_relations_db(store_dir: &Path, create: bool) -> Result<Option<Connection>> {
    let db_path = store_dir.join("compatibility.sqlite3");
    reject_symlink_components(&db_path)?;
    if !create && !db_path.try_exists()? {
        return Ok(None);
    }
    let con = Connection::open(&db_path).map_err(|e| invalid(format!("relations db error: {e}")))?;
    con.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| invalid(format!("relations db timeout error: {e}")))?;
    if create {
        con.execute_batch(
            "CREATE TABLE IF NOT EXISTS evidence(
                id TEXT NOT NULL,
                sha TEXT NOT NULL,
                mc TEXT NOT NULL,
                loader TEXT NOT NULL,
                build TEXT NOT NULL,
                criteria TEXT NOT NULL,
                passed INTEGER NOT NULL,
                kind TEXT NOT NULL DEFAULT 'direct',
                source_low TEXT,
                source_high TEXT,
                recorded_at_ms INTEGER NOT NULL,
                PRIMARY KEY(id,sha,mc,loader,build)
             );
             CREATE INDEX IF NOT EXISTS evidence_target ON evidence(mc,loader,build,passed);",
        )
        .map_err(|e| invalid(format!("relations schema error: {e}")))?;
        let mut has_kind = false;
        let mut has_low = false;
        let mut has_high = false;
        {
            let mut stmt = con
                .prepare("PRAGMA table_info(evidence)")
                .map_err(|e| invalid(format!("relations pragma error: {e}")))?;
            let cols = stmt
                .query_map([], |r| r.get::<_, String>(1))
                .map_err(|e| invalid(format!("relations pragma query error: {e}")))?;
            for c in cols.flatten() {
                match c.as_str() {
                    "kind" => has_kind = true,
                    "source_low" => has_low = true,
                    "source_high" => has_high = true,
                    _ => {}
                }
            }
        }
        if !has_kind {
            con.execute(
                "ALTER TABLE evidence ADD COLUMN kind TEXT NOT NULL DEFAULT 'direct'",
                [],
            )
            .map_err(|e| invalid(format!("relations migrate kind error: {e}")))?;
        }
        if !has_low {
            con.execute("ALTER TABLE evidence ADD COLUMN source_low TEXT", [])
                .map_err(|e| invalid(format!("relations migrate source_low error: {e}")))?;
        }
        if !has_high {
            con.execute("ALTER TABLE evidence ADD COLUMN source_high TEXT", [])
                .map_err(|e| invalid(format!("relations migrate source_high error: {e}")))?;
        }
    }
    Ok(Some(con))
}

fn kind_as_str(kind: EvidenceKind) -> &'static str {
    match kind {
        EvidenceKind::Direct => "direct",
        EvidenceKind::Optimistic => "optimistic",
    }
}

fn kind_from_str(raw: Option<&str>) -> EvidenceKind {
    match raw {
        Some("optimistic") => EvidenceKind::Optimistic,
        _ => EvidenceKind::Direct,
    }
}

fn read_zip_entry_bounded(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    name: &str,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    let file = archive
        .by_name(name)
        .map_err(|_| invalid(format!("missing archive entry: {name}")))?;
    if file.size() > max_bytes {
        return Err(invalid(format!("archive entry exceeds size limit: {name}")));
    }
    let mut limited = file.take(max_bytes.saturating_add(1));
    let mut buf = Vec::new();
    limited.read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(invalid(format!("archive entry exceeds size limit: {name}")));
    }
    Ok(buf)
}

impl BridgeArtifactManager {
    /// Export all stored artifacts (manifests + verified JAR bytes) and all
    /// compatibility evidence rows into a single portable ZIP archive.
    pub fn export_bundle(&self) -> Result<Vec<u8>> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _store_guard = StoreGuard::acquire(&self.config.store_dir)?;

        let mut artifacts = self.list_locked()?;
        artifacts.sort_by(|a, b| a.artifact_id.cmp(&b.artifact_id));

        let mut evidence = Vec::new();
        if let Some(con) = open_relations_db(&self.config.store_dir, false)? {
            let mut stmt = con
                .prepare(
                    "SELECT id, sha, mc, loader, build, criteria, passed, kind, source_low, source_high, recorded_at_ms
                     FROM evidence
                     ORDER BY id, mc, loader, build",
                )
                .map_err(|e| invalid(format!("failed to read compatibility evidence: {e}")))?;
            let rows = stmt
                .query_map([], |r| {
                    let kind_raw: Option<String> = r.get(7)?;
                    Ok(BundleEvidence {
                        artifact_id: r.get(0)?,
                        sha256: r.get(1)?,
                        mc_version: r.get(2)?,
                        loader: r.get(3)?,
                        loader_version: r.get(4)?,
                        criteria: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                        passed: r.get::<_, i64>(6)? != 0,
                        kind: kind_from_str(kind_raw.as_deref()),
                        source_low: r.get(8)?,
                        source_high: r.get(9)?,
                        recorded_at_ms: r.get::<_, Option<i64>>(10)?.unwrap_or(0),
                    })
                })
                .map_err(|e| invalid(format!("failed to query compatibility evidence: {e}")))?;
            for row in rows {
                evidence.push(
                    row.map_err(|e| invalid(format!("failed to decode evidence row: {e}")))?,
                );
            }
        }

        let bundle = BridgeBundleManifest {
            format_version: BUNDLE_FORMAT_VERSION,
            exported_at_ms: now_ms(),
            artifacts: artifacts.clone(),
            evidence,
        };
        let manifest_bytes =
            serde_json::to_vec_pretty(&bundle).map_err(|e| invalid(e.to_string()))?;

        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let json_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.start_file(BUNDLE_MANIFEST_ENTRY, json_opts)
            .map_err(|e| invalid(format!("zip write error: {e}")))?;
        zip.write_all(&manifest_bytes)?;

        let jar_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let mut written_shas = HashSet::new();
        for manifest in &artifacts {
            if !written_shas.insert(manifest.sha256.clone()) {
                continue;
            }
            let obj_path = self.object_path(&manifest.sha256);
            let jar_bytes = bounded_read(&obj_path, self.config.max_jar_bytes)?;
            verify(&jar_bytes, manifest)?;
            let entry_name = format!("objects/{}.jar", manifest.sha256);
            zip.start_file(entry_name, jar_opts)
                .map_err(|e| invalid(format!("zip write error: {e}")))?;
            zip.write_all(&jar_bytes)?;
        }

        let cursor = zip
            .finish()
            .map_err(|e| invalid(format!("zip finish error: {e}")))?;
        Ok(cursor.into_inner())
    }

    /// Import a portable ZIP bundle produced by `export_bundle`.
    /// Duplicate artifacts and duplicate/lower-priority evidence rows are skipped.
    pub fn import_bundle(&self, zip_bytes: &[u8]) -> Result<BundleImportOutcome> {
        self.import_bundle_with_mode(zip_bytes, BundleImportMode::Merge)
    }

    /// Import a portable ZIP bundle using either `Merge` (dedup/upgrade) or `Overwrite`
    /// (validate the incoming bundle completely first, then clear all existing artifacts,
    /// objects, and compatibility evidence before importing the new bundle).
    pub fn import_bundle_with_mode(
        &self,
        zip_bytes: &[u8],
        mode: BundleImportMode,
    ) -> Result<BundleImportOutcome> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _store_guard = StoreGuard::acquire(&self.config.store_dir)?;

        let mut archive = ZipArchive::new(Cursor::new(zip_bytes))
            .map_err(|e| invalid(format!("invalid zip archive: {e}")))?;
        if archive.len() > MAX_BUNDLE_ENTRIES {
            return Err(invalid("archive contains too many entries"));
        }

        let manifest_raw =
            read_zip_entry_bounded(&mut archive, BUNDLE_MANIFEST_ENTRY, MAX_BUNDLE_JSON_BYTES)?;
        let bundle: BridgeBundleManifest = serde_json::from_slice(&manifest_raw)
            .map_err(|e| invalid(format!("invalid bundle.json: {e}")))?;
        if bundle.format_version != BUNDLE_FORMAT_VERSION {
            return Err(invalid(format!(
                "unsupported bundle format_version: {}",
                bundle.format_version
            )));
        }

        let mut report = BundleImportReport::default();

        if mode == BundleImportMode::Overwrite {
            // Validate every manifest and JAR before clearing any existing data.
            let mut staged: Vec<(&BridgeArtifactManifest, Vec<u8>)> =
                Vec::with_capacity(bundle.artifacts.len());
            let mut seen_ids = HashSet::new();
            for manifest in &bundle.artifacts {
                manifest.validate(self.config.max_jar_bytes)?;
                if !seen_ids.insert(manifest.artifact_id.as_str()) {
                    return Err(invalid(format!(
                        "duplicate artifact_id in bundle: {}",
                        manifest.artifact_id
                    )));
                }
                let entry_name = format!("objects/{}.jar", manifest.sha256);
                let jar_bytes =
                    read_zip_entry_bounded(&mut archive, &entry_name, self.config.max_jar_bytes)?;
                manifest.verify_release(&jar_bytes)?;
                staged.push((manifest, jar_bytes));
            }

            // Clear all existing manifests and objects.
            let existing_manifests = self.list_locked()?;
            for m in &existing_manifests {
                if let Ok(p) = self.manifest_path(&m.artifact_id) {
                    if p.exists() {
                        let _ = fs::remove_file(&p);
                        report.artifacts_removed += 1;
                    }
                }
            }
            let objects_dir = self.config.store_dir.join("objects");
            if let Ok(entries) = fs::read_dir(&objects_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file() {
                        let _ = fs::remove_file(&path);
                    }
                }
            }
            if let Some(con) = open_relations_db(&self.config.store_dir, false)? {
                let removed = con
                    .execute("DELETE FROM evidence", [])
                    .map_err(|e| invalid(format!("relations clear error: {e}")))?;
                report.evidence_removed = removed;
            }

            let mut available_pins: HashSet<(String, String)> = HashSet::new();
            for (manifest, jar_bytes) in staged {
                let object_path = self.object_path(&manifest.sha256);
                if !object_path.exists() {
                    publish_new(&object_path, &jar_bytes, true)?;
                }
                let mpath = self.manifest_path(&manifest.artifact_id)?;
                publish_new(
                    &mpath,
                    &serde_json::to_vec(manifest).map_err(|e| invalid(e.to_string()))?,
                    true,
                )?;
                available_pins.insert((manifest.artifact_id.clone(), manifest.sha256.clone()));
                report.artifacts_imported += 1;
            }

            let mut verified_targets_set: HashSet<(String, String, String)> = HashSet::new();
            if !bundle.evidence.is_empty() {
                let mut con = open_relations_db(&self.config.store_dir, true)?
                    .ok_or_else(|| invalid("failed to open compatibility database"))?;
                let tx = con
                    .transaction()
                    .map_err(|e| invalid(format!("relations transaction error: {e}")))?;
                for ev in &bundle.evidence {
                    if !safe_artifact_id(&ev.artifact_id)
                        || !digest_string(&ev.sha256)
                        || ev.mc_version.trim().is_empty()
                        || ev.loader.trim().is_empty()
                        || ev.loader_version.trim().is_empty()
                        || ev.criteria.trim().is_empty()
                        || !available_pins.contains(&(ev.artifact_id.clone(), ev.sha256.clone()))
                    {
                        report.evidence_skipped += 1;
                        continue;
                    }
                    let recorded_ms = if ev.recorded_at_ms > 0 {
                        ev.recorded_at_ms
                    } else {
                        now_ms() as i64
                    };
                    tx.execute(
                        "INSERT OR REPLACE INTO evidence(id, sha, mc, loader, build, criteria, passed, kind, source_low, source_high, recorded_at_ms)
                         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                        params![
                            ev.artifact_id,
                            ev.sha256,
                            ev.mc_version,
                            ev.loader,
                            ev.loader_version,
                            ev.criteria,
                            if ev.passed { 1i64 } else { 0i64 },
                            kind_as_str(ev.kind),
                            ev.source_low,
                            ev.source_high,
                            recorded_ms,
                        ],
                    )
                    .map_err(|e| invalid(format!("relations insert error: {e}")))?;
                    report.evidence_imported += 1;
                    if ev.passed {
                        verified_targets_set.insert((
                            ev.mc_version.clone(),
                            ev.loader.clone(),
                            ev.loader_version.clone(),
                        ));
                    }
                }
                tx.commit()
                    .map_err(|e| invalid(format!("relations commit error: {e}")))?;
            }

            let mut verified_targets: Vec<(String, String, String)> =
                verified_targets_set.into_iter().collect();
            verified_targets.sort();
            return Ok(BundleImportOutcome {
                report,
                verified_targets,
            });
        }

        let existing_manifests = self.list_locked()?;
        let mut available_pins: HashSet<(String, String)> = existing_manifests
            .iter()
            .map(|m| (m.artifact_id.clone(), m.sha256.clone()))
            .collect();

        for manifest in &bundle.artifacts {
            manifest.validate(self.config.max_jar_bytes)?;
            let mpath = self.manifest_path(&manifest.artifact_id)?;
            if let Some(prev_bytes) = optional_read(&mpath, MAX_MANIFEST)? {
                let prev: BridgeArtifactManifest = json(&prev_bytes)?;
                if prev.sha256 == manifest.sha256 {
                    report.artifacts_skipped += 1;
                    available_pins.insert((prev.artifact_id, prev.sha256));
                } else {
                    report.conflicts.push(format!(
                        "工件 {} 已存在但 SHA-256 不同（本地 {}，导入包 {}），已跳过",
                        manifest.artifact_id,
                        &prev.sha256[..12.min(prev.sha256.len())],
                        &manifest.sha256[..12.min(manifest.sha256.len())]
                    ));
                    report.artifacts_skipped += 1;
                }
                continue;
            }

            let entry_name = format!("objects/{}.jar", manifest.sha256);
            let jar_bytes =
                read_zip_entry_bounded(&mut archive, &entry_name, self.config.max_jar_bytes)?;
            manifest.verify_release(&jar_bytes)?;

            let object_path = self.object_path(&manifest.sha256);
            if let Some(existing_jar) = optional_read(&object_path, self.config.max_jar_bytes)? {
                verify(&existing_jar, manifest)?;
                let policy_conflict = self.list_locked()?.iter().any(|m| {
                    m.sha256 == manifest.sha256
                        && (m.schema != manifest.schema
                            || ((manifest.optimistic() || manifest.wildcard_trial())
                                && m.artifact_id != manifest.artifact_id))
                });
                if policy_conflict {
                    report.conflicts.push(format!(
                        "工件 {} 的字节摘要已绑定到不同安装策略的工件，已跳过",
                        manifest.artifact_id
                    ));
                    report.artifacts_skipped += 1;
                    continue;
                }
            } else {
                publish_new(&object_path, &jar_bytes, true)?;
            }

            publish_new(
                &mpath,
                &serde_json::to_vec(manifest).map_err(|e| invalid(e.to_string()))?,
                true,
            )?;
            available_pins.insert((manifest.artifact_id.clone(), manifest.sha256.clone()));
            report.artifacts_imported += 1;
        }

        let mut verified_targets_set: HashSet<(String, String, String)> = HashSet::new();
        if !bundle.evidence.is_empty() {
            let mut con = open_relations_db(&self.config.store_dir, true)?
                .ok_or_else(|| invalid("failed to open compatibility database"))?;
            let tx = con
                .transaction()
                .map_err(|e| invalid(format!("relations transaction error: {e}")))?;

            for ev in &bundle.evidence {
                if !safe_artifact_id(&ev.artifact_id)
                    || !digest_string(&ev.sha256)
                    || ev.mc_version.trim().is_empty()
                    || ev.loader.trim().is_empty()
                    || ev.loader_version.trim().is_empty()
                    || ev.criteria.trim().is_empty()
                {
                    report.evidence_skipped += 1;
                    continue;
                }
                if !available_pins.contains(&(ev.artifact_id.clone(), ev.sha256.clone())) {
                    report.evidence_skipped += 1;
                    continue;
                }

                let existing: Option<(i64, String)> = tx
                    .query_row(
                        "SELECT passed, kind FROM evidence WHERE id=?1 AND sha=?2 AND mc=?3 AND loader=?4 AND build=?5",
                        params![
                            ev.artifact_id,
                            ev.sha256,
                            ev.mc_version,
                            ev.loader,
                            ev.loader_version
                        ],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(|e| invalid(format!("relations query error: {e}")))?;

                if let Some((existing_passed, existing_kind_raw)) = existing {
                    let existing_kind = kind_from_str(Some(&existing_kind_raw));
                    // Only upgrade optimistic evidence with direct passed evidence; skip all other duplicates.
                    let should_upgrade = existing_kind == EvidenceKind::Optimistic
                        && ev.kind == EvidenceKind::Direct
                        && (ev.passed || existing_passed == 0);
                    if !should_upgrade {
                        report.evidence_skipped += 1;
                        if ev.passed {
                            verified_targets_set.insert((
                                ev.mc_version.clone(),
                                ev.loader.clone(),
                                ev.loader_version.clone(),
                            ));
                        }
                        continue;
                    }
                }

                let recorded_ms = if ev.recorded_at_ms > 0 {
                    ev.recorded_at_ms
                } else {
                    now_ms() as i64
                };
                tx.execute(
                    "INSERT INTO evidence(id, sha, mc, loader, build, criteria, passed, kind, source_low, source_high, recorded_at_ms)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                     ON CONFLICT(id, sha, mc, loader, build) DO UPDATE SET
                        criteria = excluded.criteria,
                        passed = excluded.passed,
                        kind = excluded.kind,
                        source_low = excluded.source_low,
                        source_high = excluded.source_high,
                        recorded_at_ms = excluded.recorded_at_ms",
                    params![
                        ev.artifact_id,
                        ev.sha256,
                        ev.mc_version,
                        ev.loader,
                        ev.loader_version,
                        ev.criteria,
                        if ev.passed { 1i64 } else { 0i64 },
                        kind_as_str(ev.kind),
                        ev.source_low,
                        ev.source_high,
                        recorded_ms,
                    ],
                )
                .map_err(|e| invalid(format!("relations insert error: {e}")))?;

                report.evidence_imported += 1;
                if ev.passed {
                    verified_targets_set.insert((
                        ev.mc_version.clone(),
                        ev.loader.clone(),
                        ev.loader_version.clone(),
                    ));
                }
            }

            tx.commit()
                .map_err(|e| invalid(format!("relations commit error: {e}")))?;
        }

        let mut verified_targets: Vec<(String, String, String)> =
            verified_targets_set.into_iter().collect();
        verified_targets.sort();

        Ok(BundleImportOutcome {
            report,
            verified_targets,
        })
    }
}

/// Format current UTC timestamp as `YYYYMMDD_HHMMSS` for export filenames.
pub fn utc_timestamp_compact() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;
    // Civil date from days since 1970-01-01 (Howard Hinnant algorithm)
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}{m:02}{d:02}_{hour:02}{min:02}{sec:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;
    use zip::write::SimpleFileOptions;

    fn make_test_jar(version: &str) -> Vec<u8> {
        let mut w = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        w.start_file("META-INF/neoforge.mods.toml", opts).unwrap();
        let toml = format!(
            "modLoader=\"javafml\"\nloaderVersion=\"[1,)\"\nlicense=\"MIT\"\n[[mods]]\nmodId=\"{BRIDGE_MOD_ID}\"\nversion=\"{version}\"\n"
        );
        w.write_all(toml.as_bytes()).unwrap();
        w.finish().unwrap().into_inner()
    }

    fn seed_artifact(
        mgr: &BridgeArtifactManager,
        dir: &Path,
        artifact_id: &str,
        bridge_version: &str,
    ) -> BridgeArtifactManifest {
        let jar_bytes = make_test_jar(bridge_version);
        let sha256 = format!("{:x}", Sha256::digest(&jar_bytes));
        let file = format!("mcs-bridge-neoforge-{bridge_version}.jar");
        let manifest = BridgeArtifactManifest {
            schema: 4,
            artifact_id: artifact_id.into(),
            bridge_version: bridge_version.into(),
            protocol: 1,
            loader: "neoforge".into(),
            mc_versions: vec!["1.21.4".into()],
            loader_versions: vec!["*".into()],
            java_major: 21,
            sha256,
            size: jar_bytes.len() as u64,
            file: file.clone(),
        };
        let jar_path = dir.join(&file);
        let manifest_path = dir.join(format!("{artifact_id}.json"));
        fs::write(&jar_path, &jar_bytes).unwrap();
        fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        mgr.import(&manifest_path, &jar_path).unwrap()
    }

    #[test]
    fn export_and_import_bundle_roundtrip_and_dedup() {
        let src_dir = TempDir::new().unwrap();
        let dst_dir = TempDir::new().unwrap();
        let staging = TempDir::new().unwrap();

        let src_cfg = BridgeArtifactConfig {
            store_dir: src_dir.path().join("bridge-artifacts"),
            max_jar_bytes: 16 * 1024 * 1024,
        };
        let dst_cfg = BridgeArtifactConfig {
            store_dir: dst_dir.path().join("bridge-artifacts"),
            max_jar_bytes: 16 * 1024 * 1024,
        };

        let src = BridgeArtifactManager::new(src_cfg).unwrap();
        let m = seed_artifact(&src, staging.path(), "bridge-nf-1214", "1.0.0");

        // Record both direct and optimistic evidence in source store.
        let vt_direct = VerifiedTarget::direct("1.21.4", "neoforge", "21.4.123");
        src.record_evidence(&m.artifact_id, &m.sha256, &vt_direct, true)
            .unwrap();
        let vt_opt = VerifiedTarget::optimistic(
            "1.21.4",
            "neoforge",
            "21.4.122",
            "21.4.120",
            "21.4.123",
        );
        src.record_optimistic_evidence(
            &m.artifact_id,
            &m.sha256,
            &[vt_opt],
            "21.4.120",
            "21.4.123",
        )
        .unwrap();

        let bundle_zip = src.export_bundle().unwrap();
        assert!(!bundle_zip.is_empty());

        // Import into empty destination store.
        let dst = BridgeArtifactManager::new(dst_cfg).unwrap();
        let first = dst.import_bundle(&bundle_zip).unwrap();
        assert_eq!(first.report.artifacts_imported, 1);
        assert_eq!(first.report.artifacts_skipped, 0);
        assert_eq!(first.report.evidence_imported, 2);
        assert_eq!(first.report.evidence_skipped, 0);
        assert!(first.report.conflicts.is_empty());
        assert_eq!(first.verified_targets.len(), 2);

        // Destination can immediately select the artifact without running validation.
        let target_direct = BridgeCompatibility {
            mc_version: "1.21.4".into(),
            loader: crate::modpack::types::ModLoaderType::NeoForge,
            loader_version: "21.4.123".into(),
            java_major: 21,
            protocol: 1,
        };
        let selected = dst.select_preferred(&target_direct).unwrap();
        assert_eq!(selected.artifact_id, m.artifact_id);
        let target_opt = BridgeCompatibility {
            mc_version: "1.21.4".into(),
            loader: crate::modpack::types::ModLoaderType::NeoForge,
            loader_version: "21.4.122".into(),
            java_major: 21,
            protocol: 1,
        };
        let selected_opt = dst.select_preferred(&target_opt).unwrap();
        assert_eq!(selected_opt.artifact_id, m.artifact_id);

        // Re-importing the same bundle skips all duplicates cleanly.
        let second = dst.import_bundle(&bundle_zip).unwrap();
        assert_eq!(second.report.artifacts_imported, 0);
        assert_eq!(second.report.artifacts_skipped, 1);
        assert_eq!(second.report.evidence_imported, 0);
        assert_eq!(second.report.evidence_skipped, 2);
        assert!(second.report.conflicts.is_empty());
    }

    #[test]
    fn import_bundle_overwrite_clears_old_artifacts_and_evidence() {
        let src_dir = TempDir::new().unwrap();
        let dst_dir = TempDir::new().unwrap();
        let src = BridgeArtifactManager::new(BridgeArtifactConfig {
            store_dir: src_dir.path().join("store"),
            max_jar_bytes: 1024 * 1024,
        })
        .unwrap();
        let dst = BridgeArtifactManager::new(BridgeArtifactConfig {
            store_dir: dst_dir.path().join("store"),
            max_jar_bytes: 1024 * 1024,
        })
        .unwrap();

        let old_m = seed_artifact(&dst, dst_dir.path(), "mc-bridge-neoforge-1.21.4-0.3.1", "0.3.1");
        dst.record_evidence(
            &old_m.artifact_id,
            &old_m.sha256,
            &VerifiedTarget::direct("1.21.4", "neoforge", "21.4.123"),
            true,
        )
        .unwrap();

        let new_m = seed_artifact(&src, src_dir.path(), "mc-bridge-neoforge-1.21.4-0.3.2", "0.3.2");
        src.record_evidence(
            &new_m.artifact_id,
            &new_m.sha256,
            &VerifiedTarget::direct("1.21.4", "neoforge", "21.4.123"),
            true,
        )
        .unwrap();
        let bundle_zip = src.export_bundle().unwrap();

        let res = dst
            .import_bundle_with_mode(&bundle_zip, BundleImportMode::Overwrite)
            .unwrap();
        assert_eq!(res.report.artifacts_removed, 1);
        assert_eq!(res.report.evidence_removed, 1);
        assert_eq!(res.report.artifacts_imported, 1);
        assert_eq!(res.report.evidence_imported, 1);

        let listed = dst.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].artifact_id, new_m.artifact_id);
    }

    #[test]
    fn replace_passed_with_optimistic_replaces_only_prior_passed_targets() {
        let dir = TempDir::new().unwrap();
        let mgr = BridgeArtifactManager::new(BridgeArtifactConfig {
            store_dir: dir.path().join("store"),
            max_jar_bytes: 1024 * 1024,
        })
        .unwrap();

        let old_m = seed_artifact(&mgr, dir.path(), "mc-bridge-neoforge-1.21.4-0.3.1", "0.3.1");
        let new_m = seed_artifact(&mgr, dir.path(), "mc-bridge-neoforge-1.21.4-0.3.2", "0.3.2");

        mgr.record_evidence(
            &old_m.artifact_id,
            &old_m.sha256,
            &VerifiedTarget::direct("1.21.4", "neoforge", "21.4.120"),
            true,
        )
        .unwrap();
        mgr.record_optimistic_evidence(
            &old_m.artifact_id,
            &old_m.sha256,
            &[VerifiedTarget::optimistic(
                "1.21.4",
                "neoforge",
                "21.4.115",
                "21.4.100",
                "21.4.123",
            )],
            "21.4.100",
            "21.4.123",
        )
        .unwrap();
        mgr.record_evidence(
            &old_m.artifact_id,
            &old_m.sha256,
            &VerifiedTarget::direct("1.21.4", "neoforge", "21.4.110"),
            false,
        )
        .unwrap();

        let intermediates = vec![
            VerifiedTarget::optimistic("1.21.4", "neoforge", "21.4.120", "21.4.100", "21.4.123"),
            VerifiedTarget::optimistic("1.21.4", "neoforge", "21.4.115", "21.4.100", "21.4.123"),
            VerifiedTarget::optimistic("1.21.4", "neoforge", "21.4.110", "21.4.100", "21.4.123"),
            VerifiedTarget::optimistic("1.21.4", "neoforge", "21.4.105", "21.4.100", "21.4.123"),
        ];
        let replaced = mgr
            .replace_passed_with_optimistic_evidence(
                &new_m.artifact_id,
                &new_m.sha256,
                &intermediates,
                "21.4.100",
                "21.4.123",
            )
            .unwrap();
        assert_eq!(replaced, 2);

        let pins: HashSet<(String, String)> = [
            (old_m.artifact_id.clone(), old_m.sha256.clone()),
            (new_m.artifact_id.clone(), new_m.sha256.clone()),
        ]
        .into_iter()
        .collect();
        let links = mgr.catalog_links_with_kind(&pins).unwrap();
        let l120 = links.get(&("1.21.4".into(), "neoforge".into(), "21.4.120".into())).unwrap();
        assert_eq!(l120.len(), 1);
        assert_eq!(l120[0].artifact_id, new_m.artifact_id);
        assert_eq!(l120[0].kind, EvidenceKind::Optimistic);

        let l115 = links.get(&("1.21.4".into(), "neoforge".into(), "21.4.115".into())).unwrap();
        assert_eq!(l115.len(), 1);
        assert_eq!(l115[0].artifact_id, new_m.artifact_id);
        assert_eq!(l115[0].kind, EvidenceKind::Optimistic);

        assert!(!links.contains_key(&("1.21.4".into(), "neoforge".into(), "21.4.110".into())));
        assert!(!links.contains_key(&("1.21.4".into(), "neoforge".into(), "21.4.105".into())));
    }
}
