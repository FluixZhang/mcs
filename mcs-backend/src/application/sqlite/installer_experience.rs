//! Application-layer installation experience records for Fabric installers.
//!
//! Stored in the application SQLite database (NEVER written back to
//! `server-metadata/catalog.sqlite`) so operational experience never masquerades
//! as an official Fabric upstream declaration.

use super::{database_error, SqliteStore};
use crate::application::StoreError;
use rusqlite::{params, OptionalExtension, Transaction};

#[derive(Debug, Clone)]
pub struct FabricInstallerExperience {
    pub mc_version: String,
    pub loader_version: String,
    pub installer_version: String,
    pub method: String,
    pub outcome: String,
    pub installer_sha256: Option<String>,
    pub reason: Option<String>,
    pub updated_at: i64,
}

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS fabric_installer_experience (
            mc_version TEXT NOT NULL,
            loader_version TEXT NOT NULL,
            installer_version TEXT NOT NULL,
            method TEXT NOT NULL,
            outcome TEXT NOT NULL,
            installer_sha256 TEXT,
            reason TEXT,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (mc_version, loader_version, installer_version)
        );
        CREATE INDEX IF NOT EXISTS idx_fabric_exp_combo
            ON fabric_installer_experience(mc_version, loader_version, outcome, updated_at DESC);",
    )
    .map_err(database_error)
}

impl SqliteStore {
    pub async fn record_fabric_installer_experience(
        &self,
        exp: FabricInstallerExperience,
    ) -> Result<(), StoreError> {
        self.execute(move |db| {
            db.execute(
                "INSERT INTO fabric_installer_experience(
                    mc_version, loader_version, installer_version, method, outcome,
                    installer_sha256, reason, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(mc_version, loader_version, installer_version) DO UPDATE SET
                    method = excluded.method,
                    outcome = excluded.outcome,
                    installer_sha256 = COALESCE(excluded.installer_sha256, fabric_installer_experience.installer_sha256),
                    reason = excluded.reason,
                    updated_at = excluded.updated_at",
                params![
                    exp.mc_version,
                    exp.loader_version,
                    exp.installer_version,
                    exp.method,
                    exp.outcome,
                    exp.installer_sha256,
                    exp.reason,
                    exp.updated_at,
                ],
            )
            .map_err(database_error)?;
            Ok(())
        })
        .await
    }

    pub async fn latest_succeeded_fabric_installer(
        &self,
        mc_version: &str,
        loader_version: &str,
    ) -> Result<Option<FabricInstallerExperience>, StoreError> {
        let mc = mc_version.to_string();
        let loader = loader_version.to_string();
        self.execute(move |db| {
            db.query_row(
                "SELECT mc_version, loader_version, installer_version, method, outcome,
                        installer_sha256, reason, updated_at
                 FROM fabric_installer_experience
                 WHERE mc_version = ?1 AND loader_version = ?2 AND outcome = 'succeeded'
                 ORDER BY updated_at DESC
                 LIMIT 1",
                params![mc, loader],
                |r| {
                    Ok(FabricInstallerExperience {
                        mc_version: r.get(0)?,
                        loader_version: r.get(1)?,
                        installer_version: r.get(2)?,
                        method: r.get(3)?,
                        outcome: r.get(4)?,
                        installer_sha256: r.get(5)?,
                        reason: r.get(6)?,
                        updated_at: r.get(7)?,
                    })
                },
            )
            .optional()
            .map_err(database_error)
        })
        .await
    }
}
