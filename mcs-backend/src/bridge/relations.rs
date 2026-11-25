//! Exact validation evidence, owned by the same private store as its bytes.
//! One indexed many-to-many relation serves both directions. StoreGuard orders
//! publication and deletion against imports, including the standalone CLI.
use super::*;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct VerifiedTarget {
    pub mc_version: String,
    pub loader: String,
    pub loader_version: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct RankedArtifact {
    #[serde(flatten)]
    pub manifest: BridgeArtifactManifest,
    pub verified: bool,
    pub basis: &'static str,
}
impl RankedArtifact {
    pub(super) fn automatic(&self) -> bool {
        self.verified || matches!(self.basis, "declared" | "optimistic")
    }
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
            db.execute_batch("CREATE TABLE IF NOT EXISTS evidence(id TEXT NOT NULL, sha TEXT NOT NULL, mc TEXT NOT NULL, loader TEXT NOT NULL, build TEXT NOT NULL, criteria TEXT NOT NULL, passed INTEGER NOT NULL, PRIMARY KEY(id,sha,mc,loader,build)); CREATE INDEX IF NOT EXISTS evidence_target ON evidence(mc,build,loader);").map_err(sql_error)?;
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
        if manifest.sha256 != sha || manifest.loader != target.loader || manifest.artifact_id != id
            || (manifest.wildcard_trial() && !manifest.trial_target(&target.mc_version, &target.loader_version))
        {
            return Ok(());
        }
        self.relation_db(true)?
            .unwrap()
            .execute(
                "INSERT OR REPLACE INTO evidence VALUES(?,?,?,?,?,?,?)",
                params![
                    id,
                    sha,
                    target.mc_version,
                    target.loader,
                    target.loader_version,
                    criteria(),
                    passed
                ],
            )
            .map_err(sql_error)?;
        Ok(())
    }
    /// Bulk forward projection for the validation tree. Intersect digest-pinned
    /// rows with the current production inventory; historical runs are not links.
    pub(crate) fn catalog_links(
        &self,
        inventory: &std::collections::HashSet<(String, String)>,
    ) -> Result<Vec<(VerifiedTarget, String)>> {
        let _lock = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _guard = StoreGuard::acquire(&self.config.store_dir)?;
        let Some(db) = self.relation_db(false)? else {
            return Ok(Vec::new());
        };
        let mut stmt = db.prepare("SELECT id,sha,mc,loader,build FROM evidence WHERE criteria=? AND passed=1 ORDER BY id").map_err(sql_error)?;
        let mut links = Vec::new();
        for row in stmt
            .query_map([criteria()], |r| {
                Ok((
                    (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
                    VerifiedTarget {
                        mc_version: r.get(2)?,
                        loader: r.get(3)?,
                        loader_version: r.get(4)?,
                    },
                ))
            })
            .map_err(sql_error)?
        {
            let (key, target) = row.map_err(sql_error)?;
            if inventory.contains(&key) {
                links.push((target, key.0));
            }
        }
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
        let mut stmt = db.prepare("SELECT mc,loader,build FROM evidence WHERE id=? AND sha=? AND criteria=? AND passed=1 ORDER BY mc,loader,build").map_err(sql_error)?;
        let rows = stmt
            .query_map(params![m.artifact_id, m.sha256, criteria()], |r| {
                Ok(VerifiedTarget {
                    mc_version: r.get(0)?,
                    loader: r.get(1)?,
                    loader_version: r.get(2)?,
                })
            })
            .map_err(sql_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(sql_error)
    }
    pub(super) fn auto_compatible(
        &self,
        m: &BridgeArtifactManifest,
        t: &BridgeCompatibility,
    ) -> Result<bool> {
        if !m.runtime_compatible(t) || ((m.optimistic() || m.wildcard_trial()) && !m.is_compatible(t)) {
            return Ok(false);
        }
        let evidence = match self.relation_db(false)? {
            None => None,
            Some(db) => db.query_row("SELECT passed FROM evidence WHERE id=? AND sha=? AND mc=? AND loader=? AND build=? AND criteria=?", params![m.artifact_id,m.sha256,t.mc_version,m.loader,t.loader_version,criteria()], |r| r.get::<_,bool>(0)).optional().map_err(sql_error)?
        };
        Ok(evidence.unwrap_or_else(|| !m.validation_only() && m.is_compatible(t)))
    }
    /// The homepage and the lab show/test files, not aliases for identical bytes.
    /// Keep the best-ranked alias; automatic installation still checks ambiguous manifests.
    pub(crate) fn ranked_files(&self, t: &BridgeCompatibility) -> Result<Vec<RankedArtifact>> {
        let mut ranked = self.recommendations(t)?;
        let mut seen = std::collections::HashSet::new();
        ranked.retain(|r| seen.insert(r.manifest.sha256.clone()));
        Ok(ranked)
    }
    pub(crate) fn recommendations(&self, t: &BridgeCompatibility) -> Result<Vec<RankedArtifact>> {
        let _lock = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _guard = StoreGuard::acquire(&self.config.store_dir)?;
        let mut evidence = HashMap::new();
        if let Some(db) = self.relation_db(false)? {
            let family = match t.loader {
                ModLoaderType::Forge => "forge",
                ModLoaderType::Fabric => "fabric",
                ModLoaderType::NeoForge => "neoforge",
                _ => return Ok(vec![]),
            };
            let mut stmt = db.prepare("SELECT id,sha,passed FROM evidence WHERE mc=? AND build=? AND loader=? AND criteria=?").map_err(sql_error)?;
            for row in stmt
                .query_map(
                    params![t.mc_version, t.loader_version, family, criteria()],
                    |r| {
                        Ok((
                            (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
                            r.get::<_, bool>(2)?,
                        ))
                    },
                )
                .map_err(sql_error)?
            {
                let (key, value) = row.map_err(sql_error)?;
                evidence.insert(key, value);
            }
        }
        // Stable sort preserves list_locked's descending release / ascending ID order within tiers.
        let mut ranked = Vec::new();
        for m in self
            .list_locked()?
            .into_iter()
            .filter(|m| m.runtime_compatible(t) && (!(m.optimistic() || m.wildcard_trial()) || m.is_compatible(t)))
        {
            let observed = evidence.get(&(m.artifact_id.clone(), m.sha256.clone()));
            let (tier, basis) = match observed {
                Some(true) => (0, "verified"),
                Some(false) => (6, "not_verified"),
                None if m.validation_only() && m.is_compatible(t) => (1, "validation_candidate"),
                None if m.optimistic() => (1, "optimistic"),
                None if m.is_compatible(t) => (1, "declared"),
                None if matches_version(&m.mc_versions, &t.mc_version, compare_releases) => {
                    if m.validation_only() { (2, "candidate_mc_only") } else { (3, "mc_only") }
                }
                None => (4, "loader_only"),
            };
            ranked.push((
                tier,
                RankedArtifact {
                    manifest: m,
                    verified: tier == 0,
                    basis,
                },
            ));
        }
        ranked.sort_by_key(|(tier, _)| *tier);
        Ok(ranked.into_iter().map(|(_, r)| r).collect())
    }
}
