//! Exact and optimistic validation evidence, owned by the same private store as its bytes.
//! One indexed many-to-many relation serves both directions. StoreGuard orders
//! publication and deletion against imports, including the standalone CLI.
use super::*;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    #[default]
    Direct,
    Optimistic,
}

impl EvidenceKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Optimistic => "optimistic",
        }
    }

    fn from_db(raw: Option<&str>) -> Self {
        match raw {
            Some("optimistic") => Self::Optimistic,
            _ => Self::Direct,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptimisticBounds {
    pub low: String,
    pub high: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetRelationLink {
    pub artifact_id: String,
    pub kind: EvidenceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optimistic_bounds: Option<OptimisticBounds>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifiedTarget {
    pub mc_version: String,
    pub loader: String,
    pub loader_version: String,
    #[serde(default)]
    pub verification_kind: EvidenceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optimistic_bounds: Option<OptimisticBounds>,
}

impl VerifiedTarget {
    pub fn direct(
        mc_version: impl Into<String>,
        loader: impl Into<String>,
        loader_version: impl Into<String>,
    ) -> Self {
        Self {
            mc_version: mc_version.into(),
            loader: loader.into(),
            loader_version: loader_version.into(),
            verification_kind: EvidenceKind::Direct,
            optimistic_bounds: None,
        }
    }

    pub fn optimistic(
        mc_version: impl Into<String>,
        loader: impl Into<String>,
        loader_version: impl Into<String>,
        low: impl Into<String>,
        high: impl Into<String>,
    ) -> Self {
        Self {
            mc_version: mc_version.into(),
            loader: loader.into(),
            loader_version: loader_version.into(),
            verification_kind: EvidenceKind::Optimistic,
            optimistic_bounds: Some(OptimisticBounds {
                low: low.into(),
                high: high.into(),
            }),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct RankedArtifact {
    #[serde(flatten)]
    pub manifest: BridgeArtifactManifest,
    pub verified: bool,
    pub optimistic_verified: bool,
    pub verification_kind: Option<EvidenceKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub optimistic_bounds: Option<OptimisticBounds>,
    pub basis: &'static str,
}

impl RankedArtifact {
    pub(super) fn automatic(&self) -> bool {
        self.verified
            || self.optimistic_verified
            || matches!(self.basis, "optimistic_verified" | "declared" | "optimistic")
    }
}

#[derive(Debug, Clone)]
struct EvidenceRow {
    passed: bool,
    kind: EvidenceKind,
    bounds: Option<OptimisticBounds>,
}

fn sql_error(err: rusqlite::Error) -> BridgeArtifactError {
    std::io::Error::other(err).into()
}

fn criteria() -> String {
    crate::bridge::validation_capabilities::catalog()
        .iter()
        .map(|c| format!("{}:{}", c.id, c.revision))
        .collect::<Vec<_>>()
        .join(";")
}

fn has_extended_columns(db: &Connection) -> Result<bool> {
    let mut stmt = db.prepare("PRAGMA table_info(evidence)").map_err(sql_error)?;
    let cols: HashSet<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(sql_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(sql_error)?;
    Ok(cols.contains("kind")
        && cols.contains("source_low")
        && cols.contains("source_high")
        && cols.contains("recorded_at_ms"))
}

fn ensure_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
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
            recorded_at_ms INTEGER,
            PRIMARY KEY(id,sha,mc,loader,build)
        );
        CREATE INDEX IF NOT EXISTS evidence_target ON evidence(mc,build,loader);",
    )
    .map_err(sql_error)?;

    let mut stmt = db.prepare("PRAGMA table_info(evidence)").map_err(sql_error)?;
    let cols: HashSet<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(sql_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(sql_error)?;
    drop(stmt);

    if !cols.contains("kind") {
        db.execute(
            "ALTER TABLE evidence ADD COLUMN kind TEXT NOT NULL DEFAULT 'direct'",
            [],
        )
        .map_err(sql_error)?;
    }
    if !cols.contains("source_low") {
        db.execute("ALTER TABLE evidence ADD COLUMN source_low TEXT", [])
            .map_err(sql_error)?;
    }
    if !cols.contains("source_high") {
        db.execute("ALTER TABLE evidence ADD COLUMN source_high TEXT", [])
            .map_err(sql_error)?;
    }
    if !cols.contains("recorded_at_ms") {
        db.execute("ALTER TABLE evidence ADD COLUMN recorded_at_ms INTEGER", [])
            .map_err(sql_error)?;
    }
    Ok(())
}

fn make_bounds(
    kind: EvidenceKind,
    low: Option<String>,
    high: Option<String>,
) -> Option<OptimisticBounds> {
    if kind == EvidenceKind::Optimistic {
        match (low, high) {
            (Some(low), Some(high)) if !low.is_empty() && !high.is_empty() => {
                Some(OptimisticBounds { low, high })
            }
            _ => None,
        }
    } else {
        None
    }
}

impl BridgeArtifactManager {
    fn relation_db(&self, write: bool) -> Result<Option<Connection>> {
        let path = self.config.store_dir.join("compatibility.sqlite3");
        reject_symlink_components(&path)?;
        if !write && !path.try_exists()? {
            return Ok(None);
        }
        let flags = if write {
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)
            .map_err(sql_error)?;
        if write {
            ensure_schema(&db)?;
        }
        Ok(Some(db))
    }

    pub(super) fn forget_relations(&self, id: &str) -> Result<()> {
        if self
            .config
            .store_dir
            .join("compatibility.sqlite3")
            .try_exists()?
        {
            self.relation_db(true)?
                .unwrap()
                .execute("DELETE FROM evidence WHERE id=?", [id])
                .map_err(sql_error)?;
        }
        Ok(())
    }

    /// Record direct observed verification evidence (supersedes any prior optimistic row).
    pub(crate) fn record_evidence(
        &self,
        id: &str,
        sha: &str,
        target: &VerifiedTarget,
        passed: bool,
    ) -> Result<()> {
        let _lock = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _guard = StoreGuard::acquire(&self.config.store_dir)?;
        // Finishing after deletion/replacement must never reattach an old edge.
        let Some(bytes) = optional_read(&self.manifest_path(id)?, MAX_MANIFEST)? else {
            return Ok(());
        };
        let manifest: BridgeArtifactManifest = json(&bytes)?;
        manifest.validate(self.config.max_jar_bytes)?;
        if manifest.sha256 != sha
            || manifest.loader != target.loader
            || manifest.artifact_id != id
            || (manifest.wildcard_trial()
                && !manifest.trial_target(&target.mc_version, &target.loader_version))
        {
            return Ok(());
        }
        let now = crate::operation_id::now_ms() as i64;
        self.relation_db(true)?
            .unwrap()
            .execute(
                "INSERT OR REPLACE INTO evidence(id,sha,mc,loader,build,criteria,passed,kind,source_low,source_high,recorded_at_ms)
                 VALUES(?,?,?,?,?,?,?,'direct',NULL,NULL,?)",
                params![
                    id,
                    sha,
                    target.mc_version,
                    target.loader,
                    target.loader_version,
                    criteria(),
                    passed,
                    now,
                ],
            )
            .map_err(sql_error)?;
        Ok(())
    }

    /// Record optimistic boundary-inferred compatibility for intermediate patch builds.
    /// NEVER overwrites existing direct evidence (pass OR fail) for the current criteria.
    /// Returns the number of targets newly or refreshed as optimistic.
    pub(crate) fn record_optimistic_evidence(
        &self,
        id: &str,
        sha: &str,
        targets: &[VerifiedTarget],
        low: &str,
        high: &str,
    ) -> Result<usize> {
        if targets.is_empty() {
            return Ok(0);
        }
        let _lock = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _guard = StoreGuard::acquire(&self.config.store_dir)?;
        let Some(bytes) = optional_read(&self.manifest_path(id)?, MAX_MANIFEST)? else {
            return Ok(0);
        };
        let manifest: BridgeArtifactManifest = json(&bytes)?;
        manifest.validate(self.config.max_jar_bytes)?;
        if manifest.sha256 != sha || manifest.artifact_id != id {
            return Ok(0);
        }
        let mut db = self.relation_db(true)?.unwrap();
        let tx = db.transaction().map_err(sql_error)?;
        let crit = criteria();
        let now = crate::operation_id::now_ms() as i64;
        let mut recorded = 0usize;

        for target in targets {
            if manifest.loader != target.loader
                || (manifest.wildcard_trial()
                    && !manifest.trial_target(&target.mc_version, &target.loader_version))
            {
                continue;
            }
            // Known Forge shutdown failure is never optimistically associated.
            if target.loader == "forge"
                && target.mc_version == "1.21.9"
                && target.loader_version == "59.0.5"
            {
                continue;
            }
            // Never overwrite an existing direct observation (pass or fail) under current criteria.
            let existing_direct: bool = tx
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM evidence
                        WHERE id=? AND sha=? AND mc=? AND loader=? AND build=? AND criteria=? AND kind='direct'
                    )",
                    params![
                        id,
                        sha,
                        target.mc_version,
                        target.loader,
                        target.loader_version,
                        crit,
                    ],
                    |r| r.get(0),
                )
                .map_err(sql_error)?;
            if existing_direct {
                continue;
            }
            tx.execute(
                "INSERT OR REPLACE INTO evidence(id,sha,mc,loader,build,criteria,passed,kind,source_low,source_high,recorded_at_ms)
                 VALUES(?,?,?,?,?,?,1,?,?,?,?)",
                params![
                    id,
                    sha,
                    target.mc_version,
                    target.loader,
                    target.loader_version,
                    crit,
                    EvidenceKind::Optimistic.as_str(),
                    low,
                    high,
                    now,
                ],
            )
            .map_err(sql_error)?;
            recorded += 1;
        }
        tx.commit().map_err(sql_error)?;
        Ok(recorded)
    }

    /// Ultra-optimistic replacement: for each intermediate target that ALREADY has at least one
    /// prior passed association (direct or optimistic) under the current criteria — excluding
    /// unverified targets and targets with failed direct evidence — replace all prior passed
    /// associations with an optimistic association to `(id, sha)`.
    pub(crate) fn replace_passed_with_optimistic_evidence(
        &self,
        id: &str,
        sha: &str,
        targets: &[VerifiedTarget],
        low: &str,
        high: &str,
    ) -> Result<usize> {
        if targets.is_empty() {
            return Ok(0);
        }
        let _lock = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _guard = StoreGuard::acquire(&self.config.store_dir)?;
        let Some(bytes) = optional_read(&self.manifest_path(id)?, MAX_MANIFEST)? else {
            return Ok(0);
        };
        let manifest: BridgeArtifactManifest = json(&bytes)?;
        manifest.validate(self.config.max_jar_bytes)?;
        if manifest.sha256 != sha || manifest.artifact_id != id {
            return Ok(0);
        }
        let mut db = self.relation_db(true)?.unwrap();
        let tx = db.transaction().map_err(sql_error)?;
        let crit = criteria();
        let now = crate::operation_id::now_ms() as i64;
        let mut recorded = 0usize;

        for target in targets {
            if manifest.loader != target.loader
                || (manifest.wildcard_trial()
                    && !manifest.trial_target(&target.mc_version, &target.loader_version))
            {
                continue;
            }
            if target.loader == "forge"
                && target.mc_version == "1.21.9"
                && target.loader_version == "59.0.5"
            {
                continue;
            }
            // Must have at least one prior passed association (direct or optimistic).
            // Unverified targets and targets with only failed evidence are excluded.
            let has_prior_passed: bool = tx
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM evidence
                        WHERE mc=? AND loader=? AND build=? AND criteria=? AND passed=1
                    )",
                    params![
                        target.mc_version,
                        target.loader,
                        target.loader_version,
                        crit,
                    ],
                    |r| r.get(0),
                )
                .map_err(sql_error)?;
            if !has_prior_passed {
                continue;
            }
            // Never override a direct failure of this exact artifact.
            let has_this_direct_fail: bool = tx
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM evidence
                        WHERE id=? AND sha=? AND mc=? AND loader=? AND build=? AND criteria=? AND kind='direct' AND passed=0
                    )",
                    params![
                        id,
                        sha,
                        target.mc_version,
                        target.loader,
                        target.loader_version,
                        crit,
                    ],
                    |r| r.get(0),
                )
                .map_err(sql_error)?;
            if has_this_direct_fail {
                continue;
            }
            // If this exact artifact already has a direct pass, keep it and only remove other old passed rows.
            let has_this_direct_pass: bool = tx
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM evidence
                        WHERE id=? AND sha=? AND mc=? AND loader=? AND build=? AND criteria=? AND kind='direct' AND passed=1
                    )",
                    params![
                        id,
                        sha,
                        target.mc_version,
                        target.loader,
                        target.loader_version,
                        crit,
                    ],
                    |r| r.get(0),
                )
                .map_err(sql_error)?;
            if has_this_direct_pass {
                tx.execute(
                    "DELETE FROM evidence
                     WHERE mc=? AND loader=? AND build=? AND criteria=? AND passed=1
                       AND NOT (id=? AND sha=?)",
                    params![
                        target.mc_version,
                        target.loader,
                        target.loader_version,
                        crit,
                        id,
                        sha,
                    ],
                )
                .map_err(sql_error)?;
                continue;
            }
            // Replace all prior passed associations with the latest artifact's optimistic association.
            tx.execute(
                "DELETE FROM evidence
                 WHERE mc=? AND loader=? AND build=? AND criteria=? AND passed=1",
                params![
                    target.mc_version,
                    target.loader,
                    target.loader_version,
                    crit,
                ],
            )
            .map_err(sql_error)?;
            tx.execute(
                "INSERT OR REPLACE INTO evidence(id,sha,mc,loader,build,criteria,passed,kind,source_low,source_high,recorded_at_ms)
                 VALUES(?,?,?,?,?,?,1,?,?,?,?)",
                params![
                    id,
                    sha,
                    target.mc_version,
                    target.loader,
                    target.loader_version,
                    crit,
                    EvidenceKind::Optimistic.as_str(),
                    low,
                    high,
                    now,
                ],
            )
            .map_err(sql_error)?;
            recorded += 1;
        }
        tx.commit().map_err(sql_error)?;
        Ok(recorded)
    }

    /// Remove prior passed associations from other artifacts for `(mc, loader, build)`,
    /// keeping `(keep_id, keep_sha)` as the sole passed association.
    pub(crate) fn remove_other_passed_evidence(
        &self,
        keep_id: &str,
        keep_sha: &str,
        mc: &str,
        loader: &str,
        build: &str,
    ) -> Result<()> {
        let _lock = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _guard = StoreGuard::acquire(&self.config.store_dir)?;
        let Some(db) = self.relation_db(false)? else {
            return Ok(());
        };
        db.execute(
            "DELETE FROM evidence
             WHERE mc=? AND loader=? AND build=? AND criteria=? AND passed=1
               AND NOT (id=? AND sha=?)",
            params![mc, loader, build, criteria(), keep_id, keep_sha],
        )
        .map_err(sql_error)?;
        Ok(())
    }

    /// Check whether `(id, sha, mc, loader, build)` already has a direct observation
    /// (pass or fail) under the current capability criteria.
    pub(crate) fn has_direct_evidence(
        &self,
        id: &str,
        sha: &str,
        mc: &str,
        loader: &str,
        build: &str,
    ) -> Result<bool> {
        let _lock = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _guard = StoreGuard::acquire(&self.config.store_dir)?;
        let Some(db) = self.relation_db(false)? else {
            return Ok(false);
        };
        let extended = has_extended_columns(&db)?;
        let sql = if extended {
            "SELECT EXISTS(
                SELECT 1 FROM evidence
                WHERE id=? AND sha=? AND mc=? AND loader=? AND build=? AND criteria=? AND kind='direct'
            )"
        } else {
            "SELECT EXISTS(
                SELECT 1 FROM evidence
                WHERE id=? AND sha=? AND mc=? AND loader=? AND build=? AND criteria=?
            )"
        };
        db.query_row(sql, params![id, sha, mc, loader, build, criteria()], |r| {
            r.get(0)
        })
        .map_err(sql_error)
    }

    /// Return the best directly verified `(artifact_id, sha256)` for `(mc, loader, build)`
    /// present in the current store manifests (ordered newest `bridge_version` first).
    pub(crate) fn direct_verified_artifact(
        &self,
        mc: &str,
        loader: &str,
        build: &str,
    ) -> Result<Option<(String, String)>> {
        let _lock = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _guard = StoreGuard::acquire(&self.config.store_dir)?;
        let Some(db) = self.relation_db(false)? else {
            return Ok(None);
        };
        let extended = has_extended_columns(&db)?;
        let sql = if extended {
            "SELECT id,sha FROM evidence
             WHERE mc=? AND loader=? AND build=? AND criteria=? AND passed=1 AND kind='direct'"
        } else {
            "SELECT id,sha FROM evidence
             WHERE mc=? AND loader=? AND build=? AND criteria=? AND passed=1"
        };
        let mut stmt = db.prepare(sql).map_err(sql_error)?;
        let verified_pairs: HashSet<(String, String)> = stmt
            .query_map(params![mc, loader, build, criteria()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(sql_error)?
            .collect::<rusqlite::Result<_>>()
            .map_err(sql_error)?;
        if verified_pairs.is_empty() {
            return Ok(None);
        }
        // `list_locked` orders by loader, newest bridge_version, then artifact_id.
        for m in self.list_locked()? {
            if m.loader == loader && verified_pairs.contains(&(m.artifact_id.clone(), m.sha256.clone())) {
                return Ok(Some((m.artifact_id, m.sha256)));
            }
        }
        Ok(None)
    }

    /// Bulk forward projection returning BOTH direct and optimistic links per target,
    /// intersected with the caller's live `(artifact_id, sha256)` inventory.
    pub(crate) fn catalog_links_with_kind(
        &self,
        inventory: &HashSet<(String, String)>,
    ) -> Result<HashMap<(String, String, String), Vec<TargetRelationLink>>> {
        let _lock = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _guard = StoreGuard::acquire(&self.config.store_dir)?;
        let Some(db) = self.relation_db(false)? else {
            return Ok(HashMap::new());
        };
        let extended = has_extended_columns(&db)?;
        let mut map: HashMap<(String, String, String), Vec<TargetRelationLink>> = HashMap::new();
        if extended {
            let mut stmt = db
                .prepare(
                    "SELECT id,sha,mc,loader,build,kind,source_low,source_high
                     FROM evidence WHERE criteria=? AND passed=1 ORDER BY id",
                )
                .map_err(sql_error)?;
            for row in stmt
                .query_map([criteria()], |r| {
                    let id: String = r.get(0)?;
                    let sha: String = r.get(1)?;
                    let mc: String = r.get(2)?;
                    let loader: String = r.get(3)?;
                    let build: String = r.get(4)?;
                    let kind_raw: Option<String> = r.get(5)?;
                    let low: Option<String> = r.get(6)?;
                    let high: Option<String> = r.get(7)?;
                    Ok(((id, sha), (mc, loader, build), kind_raw, low, high))
                })
                .map_err(sql_error)?
            {
                let (key, target_key, kind_raw, low, high) = row.map_err(sql_error)?;
                if inventory.contains(&key) {
                    let kind = EvidenceKind::from_db(kind_raw.as_deref());
                    let optimistic_bounds = make_bounds(kind, low, high);
                    map.entry(target_key).or_default().push(TargetRelationLink {
                        artifact_id: key.0,
                        kind,
                        optimistic_bounds,
                    });
                }
            }
        } else {
            let mut stmt = db
                .prepare("SELECT id,sha,mc,loader,build FROM evidence WHERE criteria=? AND passed=1 ORDER BY id")
                .map_err(sql_error)?;
            for row in stmt
                .query_map([criteria()], |r| {
                    Ok((
                        (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
                        (
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                        ),
                    ))
                })
                .map_err(sql_error)?
            {
                let (key, target_key) = row.map_err(sql_error)?;
                if inventory.contains(&key) {
                    map.entry(target_key).or_default().push(TargetRelationLink {
                        artifact_id: key.0,
                        kind: EvidenceKind::Direct,
                        optimistic_bounds: None,
                    });
                }
            }
        }
        Ok(map)
    }

    /// Bulk forward projection returning STRICTLY direct verified links (backward-compatible).
    #[cfg(test)]
    pub(crate) fn catalog_links(
        &self,
        inventory: &HashSet<(String, String)>,
    ) -> Result<Vec<(VerifiedTarget, String)>> {
        let grouped = self.catalog_links_with_kind(inventory)?;
        let mut links = Vec::new();
        for ((mc_version, loader, loader_version), entries) in grouped {
            for entry in entries {
                if entry.kind == EvidenceKind::Direct {
                    links.push((
                        VerifiedTarget::direct(
                            mc_version.clone(),
                            loader.clone(),
                            loader_version.clone(),
                        ),
                        entry.artifact_id,
                    ));
                }
            }
        }
        links.sort_by(|a, b| a.1.cmp(&b.1));
        Ok(links)
    }

    pub(crate) fn verified_targets(
        &self,
        m: &BridgeArtifactManifest,
    ) -> Result<Vec<VerifiedTarget>> {
        let _lock = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _guard = StoreGuard::acquire(&self.config.store_dir)?;
        let Some(db) = self.relation_db(false)? else {
            return Ok(vec![]);
        };
        let extended = has_extended_columns(&db)?;
        if extended {
            let mut stmt = db
                .prepare(
                    "SELECT mc,loader,build,kind,source_low,source_high
                     FROM evidence
                     WHERE id=? AND sha=? AND criteria=? AND passed=1
                     ORDER BY mc,loader,build",
                )
                .map_err(sql_error)?;
            let rows = stmt
                .query_map(params![m.artifact_id, m.sha256, criteria()], |r| {
                    let kind_raw: Option<String> = r.get(3)?;
                    let low: Option<String> = r.get(4)?;
                    let high: Option<String> = r.get(5)?;
                    let kind = EvidenceKind::from_db(kind_raw.as_deref());
                    Ok(VerifiedTarget {
                        mc_version: r.get(0)?,
                        loader: r.get(1)?,
                        loader_version: r.get(2)?,
                        verification_kind: kind,
                        optimistic_bounds: make_bounds(kind, low, high),
                    })
                })
                .map_err(sql_error)?;
            rows.collect::<rusqlite::Result<_>>().map_err(sql_error)
        } else {
            let mut stmt = db
                .prepare(
                    "SELECT mc,loader,build FROM evidence
                     WHERE id=? AND sha=? AND criteria=? AND passed=1
                     ORDER BY mc,loader,build",
                )
                .map_err(sql_error)?;
            let rows = stmt
                .query_map(params![m.artifact_id, m.sha256, criteria()], |r| {
                    Ok(VerifiedTarget::direct(r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
                })
                .map_err(sql_error)?;
            rows.collect::<rusqlite::Result<_>>().map_err(sql_error)
        }
    }

    pub(super) fn auto_compatible(
        &self,
        m: &BridgeArtifactManifest,
        t: &BridgeCompatibility,
    ) -> Result<bool> {
        if !m.runtime_compatible(t) || ((m.optimistic() || m.wildcard_trial()) && !m.is_compatible(t))
        {
            return Ok(false);
        }
        let evidence = match self.relation_db(false)? {
            None => None,
            Some(db) => db
                .query_row(
                    "SELECT passed FROM evidence WHERE id=? AND sha=? AND mc=? AND loader=? AND build=? AND criteria=?",
                    params![
                        m.artifact_id,
                        m.sha256,
                        t.mc_version,
                        m.loader,
                        t.loader_version,
                        criteria()
                    ],
                    |r| r.get::<_, bool>(0),
                )
                .optional()
                .map_err(sql_error)?,
        };
        Ok(evidence.unwrap_or_else(|| !m.validation_only() && m.is_compatible(t)))
    }

    /// The homepage and the lab show/test files, not aliases for identical bytes.
    /// Keep the best-ranked alias; automatic installation still checks ambiguous manifests.
    pub(crate) fn ranked_files(&self, t: &BridgeCompatibility) -> Result<Vec<RankedArtifact>> {
        let mut ranked = self.recommendations(t)?;
        let mut seen = HashSet::new();
        ranked.retain(|r| seen.insert(r.manifest.sha256.clone()));
        Ok(ranked)
    }

    pub(crate) fn recommendations(&self, t: &BridgeCompatibility) -> Result<Vec<RankedArtifact>> {
        let _lock = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _guard = StoreGuard::acquire(&self.config.store_dir)?;
        let mut evidence: HashMap<(String, String), EvidenceRow> = HashMap::new();
        if let Some(db) = self.relation_db(false)? {
            let family = match t.loader {
                ModLoaderType::Forge => "forge",
                ModLoaderType::Fabric => "fabric",
                ModLoaderType::NeoForge => "neoforge",
                _ => return Ok(vec![]),
            };
            let extended = has_extended_columns(&db)?;
            if extended {
                let mut stmt = db
                    .prepare(
                        "SELECT id,sha,passed,kind,source_low,source_high
                         FROM evidence WHERE mc=? AND build=? AND loader=? AND criteria=?",
                    )
                    .map_err(sql_error)?;
                for row in stmt
                    .query_map(
                        params![t.mc_version, t.loader_version, family, criteria()],
                        |r| {
                            let kind_raw: Option<String> = r.get(3)?;
                            let low: Option<String> = r.get(4)?;
                            let high: Option<String> = r.get(5)?;
                            let kind = EvidenceKind::from_db(kind_raw.as_deref());
                            Ok((
                                (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
                                EvidenceRow {
                                    passed: r.get::<_, bool>(2)?,
                                    kind,
                                    bounds: make_bounds(kind, low, high),
                                },
                            ))
                        },
                    )
                    .map_err(sql_error)?
                {
                    let (key, value) = row.map_err(sql_error)?;
                    evidence.insert(key, value);
                }
            } else {
                let mut stmt = db
                    .prepare(
                        "SELECT id,sha,passed FROM evidence WHERE mc=? AND build=? AND loader=? AND criteria=?",
                    )
                    .map_err(sql_error)?;
                for row in stmt
                    .query_map(
                        params![t.mc_version, t.loader_version, family, criteria()],
                        |r| {
                            Ok((
                                (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
                                EvidenceRow {
                                    passed: r.get::<_, bool>(2)?,
                                    kind: EvidenceKind::Direct,
                                    bounds: None,
                                },
                            ))
                        },
                    )
                    .map_err(sql_error)?
                {
                    let (key, value) = row.map_err(sql_error)?;
                    evidence.insert(key, value);
                }
            }
        }
        // Stable sort preserves list_locked's descending release / ascending ID order within tiers.
        // Tier priority:
        // 0: Direct verified pass ("verified")
        // 1: Optimistic boundary-inferred pass ("optimistic_verified")
        // 2: Manifest-level compatible ("validation_candidate" | "optimistic" | "declared")
        // 3: Candidate MC-only ("candidate_mc_only")
        // 4: MC-only ("mc_only")
        // 5: Loader-only ("loader_only")
        // 6: Direct verified failure ("not_verified")
        let mut ranked = Vec::new();
        for m in self
            .list_locked()?
            .into_iter()
            .filter(|m| {
                m.runtime_compatible(t)
                    && (!(m.optimistic() || m.wildcard_trial()) || m.is_compatible(t))
            })
        {
            let observed = evidence.get(&(m.artifact_id.clone(), m.sha256.clone()));
            let (tier, basis, verified, optimistic_verified, verification_kind, optimistic_bounds) =
                match observed {
                    Some(row) if row.passed && row.kind == EvidenceKind::Direct => (
                        0u8,
                        "verified",
                        true,
                        false,
                        Some(EvidenceKind::Direct),
                        None,
                    ),
                    Some(row) if row.passed && row.kind == EvidenceKind::Optimistic => (
                        1u8,
                        "optimistic_verified",
                        false,
                        true,
                        Some(EvidenceKind::Optimistic),
                        row.bounds.clone(),
                    ),
                    Some(row) => (
                        6u8,
                        "not_verified",
                        false,
                        false,
                        Some(row.kind),
                        None,
                    ),
                    None if m.validation_only() && m.is_compatible(t) => {
                        (2u8, "validation_candidate", false, false, None, None)
                    }
                    None if m.optimistic() => (2u8, "optimistic", false, false, None, None),
                    None if m.is_compatible(t) => (2u8, "declared", false, false, None, None),
                    None if matches_version(&m.mc_versions, &t.mc_version, compare_releases) => {
                        if m.validation_only() {
                            (3u8, "candidate_mc_only", false, false, None, None)
                        } else {
                            (4u8, "mc_only", false, false, None, None)
                        }
                    }
                    None => (5u8, "loader_only", false, false, None, None),
                };
            ranked.push((
                tier,
                RankedArtifact {
                    manifest: m,
                    verified,
                    optimistic_verified,
                    verification_kind,
                    optimistic_bounds,
                    basis,
                },
            ));
        }
        ranked.sort_by_key(|(tier, _)| *tier);
        Ok(ranked.into_iter().map(|(_, r)| r).collect())
    }
}
