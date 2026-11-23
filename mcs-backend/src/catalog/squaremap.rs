//! Exact squaremap discovery; metadata only, never staging or installation.
use super::*;
use crate::modpack::ModLoaderType;

// Canonical Modrinth ID, not a display-name search or a caller-supplied slug.
// Official project source: https://github.com/jpenilla/squaremap
pub(crate) const SQUAREMAP_PROJECT: &str = "PFb7ZqK6";

impl Catalog {
    /// Recommend the first stable release in Modrinth's newest-first version list.
    /// MC/loader compatibility is affirmative on the SAME version, not project tags.
    /// This is a discovery hint only: the normal batch flow still revalidates files,
    /// dependencies, Java/loader versions and hashes before explicit confirmation.
    pub(crate) async fn squaremap_release(
        &self,
        mc_version: &str,
        loader: Option<ModLoaderType>,
    ) -> Result<Value> {
        let loader_name = match loader {
            Some(ModLoaderType::Fabric) => Some("fabric"),
            Some(ModLoaderType::Forge) => Some("forge"),
            Some(ModLoaderType::NeoForge) => Some("neoforge"),
            Some(ModLoaderType::Quilt) => Some("quilt"),
            None => None,
        };
        let mut result = json!({
            "provider":"modrinth", "project_id":SQUAREMAP_PROJECT,
            "mc_version":mc_version, "loader":loader_name,
            "status":"unsupported", "reason":null, "release":null,
        });
        // Guided installation follows world-detection support, not all project loaders.
        if !matches!(
            loader,
            Some(ModLoaderType::Fabric | ModLoaderType::NeoForge)
        ) {
            result["reason"] = json!("unsupported_loader");
            return Ok(result);
        }
        if mc_version.is_empty() || !query::token(mc_version) {
            result["reason"] = json!("unsupported_minecraft_version");
            return Ok(result);
        }

        // Missing pinned project, broken attribution and schema changes are upstream
        // failures, NOT evidence that there are no compatible releases.
        let project = self
            .raw_project(Provider::Mr, SQUAREMAP_PROJECT)
            .await
            .map_err(squaremap_upstream)?;
        if project["server_side"] != "required" && project["server_side"] != "optional" {
            return Err(Error::upstream());
        }
        let args = vec![
            ("game_versions".into(), json!([mc_version]).to_string()),
            ("loaders".into(), json!([loader_name.unwrap()]).to_string()),
        ];
        let path = format!("/project/{SQUAREMAP_PROJECT}/version");
        let raw = self
            .get(Provider::Mr, &path, &args, false)
            .await
            .map_err(squaremap_upstream)?;
        validation::response(Provider::Mr, &path, &raw)?;
        let versions = raw.as_array().ok_or_else(Error::upstream)?;
        // Never silently treat a partial/budget-limited enumeration as absence.
        if versions.len() > 5000 {
            return Err(Error::upstream());
        }
        for version in versions {
            if !matches!(
                version["version_type"].as_str(),
                Some("release" | "beta" | "alpha")
            ) {
                return Err(Error::upstream());
            }
        }
        let release = versions.iter().find(|version| {
            version["version_type"] == "release"
                && Self::install_version_compatible(Provider::Mr, version, mc_version, loader)
        });
        if let Some(release) = release {
            result["status"] = json!("available");
            result["release"] = mapping::version(Provider::Mr, release)?;
        } else {
            result["status"] = json!("no_compatible_release");
            result["reason"] = json!("no_stable_release_for_minecraft_and_loader");
        }
        Ok(result)
    }
}

fn squaremap_upstream(error: Error) -> Error {
    if error.status == StatusCode::NOT_FOUND {
        Error::upstream()
    } else {
        error
    }
}

#[cfg(test)]
mod tests;
