//! Server-internal acquisition primitives for authoritative mod installation.
//!
//! Reuses Catalog's fixed official origins, 8 MiB JSON budget, disabled redirects,
//! rate-limiting cooldowns, and SecretStore credential resolution.

use super::*;
use crate::modpack::ModLoaderType;

fn loader_cf_num(loader: ModLoaderType) -> u64 {
    match loader {
        ModLoaderType::Forge => 1,
        ModLoaderType::Fabric => 4,
        ModLoaderType::Quilt => 5,
        ModLoaderType::NeoForge => 6,
    }
}

fn loader_str(loader: ModLoaderType) -> &'static str {
    match loader {
        ModLoaderType::NeoForge => "neoforge",
        ModLoaderType::Forge => "forge",
        ModLoaderType::Fabric => "fabric",
        ModLoaderType::Quilt => "quilt",
    }
}

/// Installation requires affirmative MC/loader compatibility, not merely a filtered endpoint.
pub(crate) fn install_version_compatible(
    provider: Provider,
    value: &Value,
    mc_version: &str,
    loader: Option<ModLoaderType>,
) -> bool {
    let games = value.get(if provider == Provider::Mr { "game_versions" } else { "gameVersions" })
        .and_then(Value::as_array);
    let Some(games) = games else { return false };
    if mc_version.is_empty() || !games.iter().any(|v| v.as_str() == Some(mc_version)) {
        return false;
    }
    let Some(loader) = loader else { return false };
    let loaders = if provider == Provider::Mr {
        value.get("loaders").and_then(Value::as_array)
    } else {
        Some(games)
    };
    loaders.is_some_and(|values| values.iter().any(|v| {
        v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(loader_str(loader)))
    }))
}

fn canonical_version(provider: Provider, value: &Value, project_id: &str) -> bool {
    let (id, parent) = if provider == Provider::Mr {
        (value["id"].as_str().map(str::to_owned), value["project_id"].as_str().map(str::to_owned))
    } else {
        (value["id"].as_u64().map(|id| id.to_string()), value["modId"].as_u64().map(|id| id.to_string()))
    };
    parent.as_deref() == Some(project_id)
        && id.as_deref().is_some_and(|id| query::id(provider, id).is_ok())
}
impl Catalog {
    /// Explicit acquisition only: discover by SHA-1, then verify canonical version
    /// membership before returning the exact official URL. Does not download bytes.
    pub(crate) async fn raw_modrinth_exact_file(&self, sha1: &str, size: u64) -> Result<(String, String, String)> {
        if sha1.len() != 40 || !sha1.bytes().all(|b| b.is_ascii_hexdigit()) || size == 0 {
            return Err(Error::bad("invalid_exact_file_identity"));
        }
        let sha1 = sha1.to_ascii_lowercase();
        let raw = self.get(Provider::Mr, &format!("/version_file/{sha1}"), &[("algorithm".into(), "sha1".into())], false).await?;
        let project = raw["project_id"].as_str().ok_or_else(Error::upstream)?;
        let version = raw["id"].as_str().ok_or_else(Error::upstream)?;
        query::id(Provider::Mr, project)?; query::id(Provider::Mr, version)?;
        let canonical = self.raw_install_version(Provider::Mr, project, version).await?;
        let files = canonical["files"].as_array().ok_or_else(Error::upstream)?;
        let matches: Vec<_> = files.iter().filter(|f| f["size"].as_u64() == Some(size)
            && f.pointer("/hashes/sha1").and_then(Value::as_str).is_some_and(|h| h.eq_ignore_ascii_case(&sha1))).collect();
        if matches.len() != 1 { return Err(Error::bad("exact_file_not_found_or_ambiguous")); }
        let url = matches[0]["url"].as_str().ok_or_else(Error::upstream)?;
        if url.len() > 4096 || !crate::api_mods::additions::resolver::is_trusted_cdn_url(Provider::Mr, url) {
            return Err(Error::bad("exact_file_untrusted_origin"));
        }
        Ok((project.into(), version.into(), url.into()))
    }
    /// Cache-only fixtures: every cache miss is rejected by cooldown before HTTP.
    #[cfg(test)]
    pub(crate) fn acquisition_fixture(rows: &[(&str, Value)]) -> Self {
        Self::acquisition_fixture_for(Provider::Mr, rows)
    }
    #[cfg(test)]
    pub(crate) fn acquisition_fixture_for(provider: Provider, rows: &[(&str, Value)]) -> Self {
        let catalog = Self::with_secret_store(Arc::new(crate::config::InMemoryConfigStore::new()), Arc::new(TestSecrets(Some("isolated-fixture-not-a-real-key"))));
        {
            let mut memory = catalog.memory.lock().unwrap();
            for (path, value) in rows {
                let mut url = reqwest::Url::parse(&format!("{}{path}", provider.origin())).unwrap();
                url.query_pairs_mut().extend_pairs(std::iter::empty::<(&str, &str)>());
                memory.cache.insert(url.to_string(), CacheEntry {
                    expires: Instant::now() + Duration::from_secs(3600),
                    bytes: Arc::from(serde_json::to_vec(value).unwrap()),
                });
            }
            for provider in [Provider::Mr, Provider::Cf] {
                memory.cooldown.insert(provider, Instant::now() + Duration::from_secs(3600));
            }
        }
        catalog
    }
    #[cfg(test)]
    pub(crate) fn acquisition_http_fixture(address: std::net::SocketAddr) -> Self {
        assert!(address.ip().is_loopback());
        let mut catalog = Self::with_secret_store(Arc::new(crate::config::InMemoryConfigStore::new()), Arc::new(TestSecrets(Some("isolated-fixture-not-a-real-key"))));
        catalog.test_origin = Some(format!("http://{address}"));
        catalog
    }
    pub(crate) fn install_version_compatible(
        provider: Provider, value: &Value, mc_version: &str, loader: Option<ModLoaderType>,
    ) -> bool {
        install_version_compatible(provider, value, mc_version, loader)
    }
    /// Fetches canonical project metadata, strictly enforcing canonical project ID matching.
    ///
    /// Rejects non-canonical project IDs and slugs (fail-closed).
    pub(crate) async fn raw_project(&self, provider: Provider, id: &str) -> Result<Value> {
        query::id(provider, id)?;
        let kind = if provider == Provider::Mr { "project" } else { "mods" };
        let raw = self.get(provider, &format!("/{kind}/{id}"), &[], false).await?;
        let value = if provider == Provider::Mr { raw } else { raw["data"].clone() };
        let valid = if provider == Provider::Mr {
            value["project_type"] == "mod" && value["id"].as_str() == Some(id)
        } else {
            value["classId"] == 6 && value["gameId"] == 432 && mapping::string_id(&value["id"]).as_str() == Some(id)
        };
        if !valid {
            self.evict(provider, &format!("/{kind}/{id}"), &[]);
            return Err(Error::missing());
        }
        Ok(value)
    }

    /// Fetches raw version/file metadata and strictly verifies exact project attribution.
    pub(crate) async fn raw_install_version(
        &self,
        provider: Provider,
        id: &str,
        version_id: &str,
    ) -> Result<Value> {
        query::id(provider, id)?;
        query::id(provider, version_id)?;

        // Ensure canonical project exists first
        let _project = self.raw_project(provider, id).await?;

        if provider == Provider::Mr {
            let raw = self.get(provider, &format!("/version/{version_id}"), &[], false).await?;
            if raw["id"].as_str() != Some(version_id) || raw["project_id"].as_str() != Some(id) {
                self.evict(provider, &format!("/version/{version_id}"), &[]);
                return Err(Error::missing());
            }
            Ok(raw)
        } else {
            let raw = self.get(provider, &format!("/mods/{id}/files/{version_id}"), &[], false).await?;
            let data = raw["data"].clone();
            if mapping::string_id(&data["id"]).as_str() != Some(version_id)
                || mapping::string_id(&data["modId"]).as_str() != Some(id)
            {
                self.evict(provider, &format!("/mods/{id}/files/{version_id}"), &[]);
                return Err(Error::missing());
            }
            Ok(data)
        }
    }

    /// Fetches version details strictly by version ID, returning the verified version payload.
    ///
    /// For Modrinth, this allows resolving version-only dependencies while strictly verifying parent project attribution.
    pub(crate) async fn raw_version_by_id(&self, provider: Provider, version_id: &str) -> Result<Value> {
        query::id(provider, version_id)?;
        if provider == Provider::Mr {
            let raw = self.get(provider, &format!("/version/{version_id}"), &[], false).await?;
            if raw["id"].as_str() != Some(version_id) {
                self.evict(provider, &format!("/version/{version_id}"), &[]);
                return Err(Error::missing());
            }
            let Some(project_id) = raw["project_id"].as_str() else {
                return Err(Error::upstream());
            };
            // Verify parent project exists and is canonical
            self.raw_project(provider, project_id).await?;
            Ok(raw)
        } else {
            // CurseForge file endpoint requires modId in path
            Err(Error::bad("curseforge_version_requires_project_id"))
        }
    }

    /// Finds the best compatible file/version for a project matching MC version and loader.
    pub(crate) async fn raw_find_compatible_file(
        &self,
        provider: Provider,
        project_id: &str,
        mc_version: &str,
        loader: Option<ModLoaderType>,
    ) -> Result<Option<Value>> {
        query::id(provider, project_id)?;
        self.raw_project(provider, project_id).await?;

        if provider == Provider::Mr {
            let mut args = Vec::new();
            if !mc_version.is_empty() {
                args.push(("game_versions".into(), serde_json::json!([mc_version]).to_string()));
            }
            if let Some(loader) = loader {
                args.push(("loaders".into(), serde_json::json!([loader_str(loader).to_lowercase()]).to_string()));
            }
            let raw = self.get(provider, &format!("/project/{project_id}/version"), &args, false).await?;
            let Some(arr) = raw.as_array() else {
                return Ok(None);
            };
            let matching: Vec<&Value> = arr
                .iter()
                .filter(|v| canonical_version(provider, v, project_id)
                    && install_version_compatible(provider, v, mc_version, loader))
                .collect();
            let release = matching.iter().find(|v| v["version_type"].as_str() == Some("release"));
            let selected = release.or_else(|| matching.first()).cloned().cloned();
            Ok(selected)
        } else {
            let mut args = Vec::new();
            if !mc_version.is_empty() {
                args.push(("gameVersion".into(), mc_version.into()));
            }
            if let Some(loader) = loader {
                let loader_num = loader_cf_num(loader);
                args.push(("modLoaderType".into(), loader_num.to_string()));
            }
            args.push(("pageSize".into(), "10".into()));
            let raw = self.get(provider, &format!("/mods/{project_id}/files"), &args, false).await?;
            let Some(arr) = raw["data"].as_array() else {
                return Ok(None);
            };
            let matching: Vec<&Value> = arr
                .iter()
                .filter(|v| canonical_version(provider, v, project_id)
                    && install_version_compatible(provider, v, mc_version, loader))
                .collect();
            let release = matching.iter().find(|v| v["releaseType"].as_u64() == Some(1));
            let selected = release.or_else(|| matching.first()).cloned().cloned();
            Ok(selected)
        }
    }
}

#[cfg(test)]
mod acquisition_tests {
    use super::*;

    #[test]
    fn compatibility_requires_affirmative_same_version_and_loader_metadata() {
        let mr = json!({"id":"V1", "project_id":"P1", "game_versions":["1.20.1"], "loaders":["fabric"]});
        assert!(canonical_version(Provider::Mr, &mr, "P1"));
        assert!(!canonical_version(Provider::Mr, &mr, "p1"));
        assert!(install_version_compatible(Provider::Mr, &mr, "1.20.1", Some(ModLoaderType::Fabric)));
        assert!(!install_version_compatible(Provider::Mr, &mr, "1.20.2", Some(ModLoaderType::Fabric)));
        assert!(!install_version_compatible(Provider::Mr, &mr, "1.20.1", Some(ModLoaderType::Forge)));
        assert!(!install_version_compatible(Provider::Mr, &json!({}), "1.20.1", Some(ModLoaderType::Fabric)));
        assert!(!install_version_compatible(Provider::Mr, &mr, "1.20.1", None));
        let cf = json!({"id":12,"modId":34,"gameVersions":["1.20.1","NeoForge"]});
        assert!(canonical_version(Provider::Cf, &cf, "34"));
        assert!(!canonical_version(Provider::Cf, &cf, "12"));
        assert!(install_version_compatible(Provider::Cf, &cf, "1.20.1", Some(ModLoaderType::NeoForge)));
        assert!(!install_version_compatible(Provider::Cf, &cf, "1.20.1", Some(ModLoaderType::Forge)));
        assert!(!canonical_version(Provider::Cf, &json!({"id":0,"modId":34}), "34"));
    }

    #[tokio::test]
    async fn canonical_project_version_and_version_only_parent_are_verified_from_cache() {
        let catalog = Catalog::acquisition_fixture(&[
            ("/project/P1", json!({"id":"P1","project_type":"mod"})),
            ("/project/Slug", json!({"id":"P1","project_type":"mod"})),
            ("/version/V1", json!({"id":"V1","project_id":"P1"})),
            ("/version/Wrong", json!({"id":"Other","project_id":"P1"})),
            ("/version/WrongParent", json!({"id":"WrongParent","project_id":"P2"})),
        ]);
        assert!(catalog.raw_project(Provider::Mr, "Slug").await.is_err());
        assert!(catalog.raw_install_version(Provider::Mr, "P1", "V1").await.is_ok());
        assert_eq!(catalog.raw_version_by_id(Provider::Mr, "V1").await.unwrap()["project_id"], "P1");
        assert!(catalog.raw_install_version(Provider::Mr, "P1", "Wrong").await.is_err());
        assert!(catalog.raw_install_version(Provider::Mr, "P1", "WrongParent").await.is_err());
        assert!(catalog.raw_version_by_id(Provider::Mr, "Wrong").await.is_err());
    }
}
