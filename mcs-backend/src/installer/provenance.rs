//! Download identity audit only. Mod information, dependency analysis and side
//! decisions are performed by explicit post-install operations, never here.
use std::collections::BTreeMap;
use std::path::Path;
use super::staging::ProviderHintCollector;
use super::types::InstallerError;

/// Called only after the original CurseForge size/hash requirement verifies the
/// installed bytes. Preserve the alternate acquisition identity, not its side,
/// project details, dependency metadata or an instruction to disable the file.
pub async fn record_verified_manual_provenance(
    manual_dir: &Path,
    requirement: &super::types::ManualModRequirement,
    hints: &mut ProviderHintCollector,
) -> Result<(), InstallerError> {
    let Some(sha1) = requirement.sha1.as_deref() else { return Ok(()); };
    let declared = BTreeMap::from([("sha1".into(), sha1.to_string())]);
    let relative = format!("mods/{}", requirement.filename);
    hints.record_download("curseforge", &requirement.project_id.to_string(), &requirement.file_id.to_string(), None, &relative, "sha1", sha1, &declared);
    let sidecar = manual_dir.join(format!("{}.modrinth.json", requirement.file_id));
    let Ok(stat) = tokio::fs::symlink_metadata(&sidecar).await else { return Ok(()); };
    if !stat.is_file() || stat.file_type().is_symlink() || stat.len() > 8192 { return Ok(()); }
    let identity: crate::fetcher::types::ModrinthFileIdentity = match serde_json::from_slice(&tokio::fs::read(&sidecar).await?) {
        Ok(identity) => identity, Err(_) => return Ok(()),
    };
    if identity.size != requirement.size || !identity.sha1.eq_ignore_ascii_case(sha1)
        || identity.project_id.is_empty() || identity.version_id.is_empty() { return Ok(()); }
    hints.record_download("modrinth", &identity.project_id, &identity.version_id, Some(&identity.version_id), &relative, "sha1", sha1, &declared);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn resumed_manual_file_keeps_both_associations_without_network_and_rejects_wrong_sidecar_hash() {
        use crate::fetcher::types::ModrinthFileIdentity;
        let temp = tempfile::tempdir().unwrap();
        let manual = temp.path().join("manual");
        std::fs::create_dir(&manual).unwrap();
        let installed = temp.path().join("patcher.jar");
        std::fs::write(&installed, b"good").unwrap();
        let sha1 = "fc19318dd13128ce14344d066510a982269c241b";
        let req = super::super::types::ManualModRequirement {
            project_id: 100, file_id: 2001, name: "Patcher".into(), filename: "patcher.jar".into(),
            download_url: String::new(), reason: String::new(), sha1: Some(sha1.into()), size: 4, uploaded: true, modrinth_hint: None,
        };
        let mut identity = ModrinthFileIdentity { project_id: "project".into(), version_id: "version".into(), sha1: "0000000000000000000000000000000000000000".into(), size: 4, environment: Some("client_only".into()) };
        let sidecar = manual.join("2001.modrinth.json");
        std::fs::write(&sidecar, serde_json::to_vec(&identity).unwrap()).unwrap();
        let mut hints = ProviderHintCollector::new();
        record_verified_manual_provenance(&manual, &req, &mut hints).await.unwrap();
        assert!(installed.exists());
        assert_eq!(hints.into_hints().lookup_all(sha1, "").len(), 1);
        identity.sha1 = sha1.into();
        std::fs::write(&sidecar, serde_json::to_vec(&identity).unwrap()).unwrap();
        let mut hints = ProviderHintCollector::new();
        record_verified_manual_provenance(&manual, &req, &mut hints).await.unwrap();
        let hints = hints.into_hints();
        assert_eq!(hints.lookup(sha1, "").unwrap().provider, "curseforge");
        assert_eq!(hints.lookup_all(sha1, "").len(), 2);
        assert!(installed.exists());
        assert!(!temp.path().join("patcher.jar.client-only-disabled").exists());
        super::super::staging::write_mod_provider_hints(temp.path(), &hints).await.unwrap();
        assert_eq!(super::super::staging::read_mod_provider_hints(temp.path()).unwrap().lookup_all(sha1, "").len(), 2);
    }
}
