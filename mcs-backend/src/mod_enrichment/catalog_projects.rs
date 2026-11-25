//! Project-level catalog navigation. Never create a ProviderMatch from this evidence.
use super::{EnrichmentService, ProjectName, Provider};
use crate::installer::staging::ModProviderHints;
use crate::mod_scanner::{Enrichment, ModHashes};
use crate::modmeta::ModMetadata;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogProject {
    pub provider: Provider,
    pub project_id: String,
}

#[derive(Default, Debug, Clone)]
pub struct CatalogEvidence {
    provenance: BTreeSet<String>,
    title: Option<String>,
    links: Vec<String>,
    authors: Vec<String>,
}

impl CatalogEvidence {
    pub(crate) fn from_local(
        meta: &ModMetadata,
        hints: Option<&ModProviderHints>,
        hashes: &ModHashes,
    ) -> Self {
        let provenance = hints
            .into_iter()
            .flat_map(|h| h.lookup_all(&hashes.sha1, &hashes.sha512))
            .filter(|h| {
                h.provider == "curseforge"
                    && [("sha1", &hashes.sha1), ("sha512", &hashes.sha512)]
                        .iter()
                        .all(|(kind, hash)| {
                            h.expected
                                .get(*kind)
                                .is_none_or(|expected| expected.eq_ignore_ascii_case(hash))
                        })
            })
            .map(|h| h.project_id.clone())
            .collect();
        if meta.parse_error.is_some() || meta.mod_id.as_deref().is_none_or(str::is_empty) {
            return Self {
                provenance,
                ..Default::default()
            };
        }
        Self {
            provenance,
            title: meta
                .declared_title
                .as_deref()
                .filter(|s| {
                    s.len() <= 160 && !s.trim().is_empty() && !s.chars().any(char::is_control)
                })
                .map(str::to_owned),
            links: meta.project_links.clone(),
            authors: meta
                .authors
                .iter()
                .take(32)
                .filter(|a| !a.is_empty() && a.len() <= 128)
                .cloned()
                .collect(),
        }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Canonical<'a> {
    Numeric(&'a str),
    Slug(&'a str),
}

fn canonical(link: &str) -> Option<Canonical<'_>> {
    let path = link
        .strip_prefix("https://www.curseforge.com/")
        .or_else(|| link.strip_prefix("https://curseforge.com/"))?
        .trim_end_matches('/');
    if let Some(id) = path.strip_prefix("projects/") {
        return ProjectName::valid_id(Provider::CurseForge, id).then_some(Canonical::Numeric(id));
    }
    let slug = path.strip_prefix("minecraft/mc-mods/")?;
    (!slug.is_empty()
        && slug.len() <= 128
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
    .then_some(Canonical::Slug(slug))
}

// Compare repository identity, not a host, owner, org landing page or substring.
fn github_repo(url: &str) -> Option<String> {
    let path = url
        .strip_prefix("https://github.com/")?
        .trim_end_matches('/');
    let path = path.strip_suffix("/issues").unwrap_or(path);
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = path.split_once('/')?;
    [owner, repo]
        .iter()
        .all(|s| {
            !s.is_empty()
                && !matches!(*s, "." | "..")
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
        .then(|| path.to_ascii_lowercase())
}

fn corroborated(local: &CatalogEvidence, candidate: &Value) -> bool {
    let authors = candidate["authors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["name"].as_str());
    let author = authors
        .into_iter()
        .any(|remote| local.authors.iter().any(|a| a.eq_ignore_ascii_case(remote)));
    let repo = ["sourceUrl", "issuesUrl"]
        .iter()
        .filter_map(|key| github_repo(candidate["links"][key].as_str()?))
        .any(|remote| {
            local
                .links
                .iter()
                .filter_map(|s| github_repo(s))
                .any(|repo| repo == remote)
        });
    author || repo
}

// A partial page cannot establish uniqueness. Do not choose the first search hit.
fn unique_result(response: &Value, local: &CatalogEvidence, slug: Option<&str>) -> Option<String> {
    let rows = response["data"].as_array()?;
    let page = &response["pagination"];
    if rows.len() > 50
        || page["index"].as_u64() != Some(0)
        || ["resultCount", "totalCount"]
            .iter()
            .any(|k| page[k].as_u64() != Some(rows.len() as u64))
    {
        return None;
    }
    let mut ids = BTreeSet::new();
    for row in rows {
        if row["gameId"].as_u64() != Some(432) || row["classId"].as_u64() != Some(6) {
            continue;
        }
        let matches = match slug {
            Some(slug) => row["slug"].as_str() == Some(slug),
            None => {
                local.title.as_deref().is_some_and(|s| {
                    row["name"]
                        .as_str()
                        .is_some_and(|n| n.eq_ignore_ascii_case(s))
                }) && corroborated(local, row)
            }
        };
        if matches {
            ids.insert(row["id"].as_u64()?.to_string());
        }
    }
    (ids.len() == 1)
        .then(|| ids.pop_first().unwrap())
        .filter(|id| ProjectName::valid_id(Provider::CurseForge, id))
}

impl EnrichmentService {
    pub(super) async fn attach_catalog_project(
        &self,
        row: &mut Enrichment,
        local: &CatalogEvidence,
    ) {
        let cf = Provider::CurseForge;
        if !self.config.provider_enabled(cf)
            || row.platforms.iter().any(|p| p.provider == cf.as_str())
        {
            return;
        }
        let mut attach = |id: &str| {
            if ProjectName::valid_id(cf, id) {
                row.catalog_projects.push(CatalogProject {
                    provider: cf,
                    project_id: id.into(),
                });
            }
        };
        if !local.provenance.is_empty() {
            if local.provenance.len() == 1 {
                attach(local.provenance.first().unwrap());
            }
            return;
        }
        let mut explicit: BTreeSet<_> = local.links.iter().filter_map(|s| canonical(s)).collect();
        if explicit.len() > 1 {
            return;
        }
        let slug = match explicit.pop_first() {
            Some(Canonical::Numeric(id)) => {
                attach(id);
                return;
            }
            Some(Canonical::Slug(slug)) => Some(slug),
            None => None,
        };
        let (key, term) = if let Some(slug) = slug {
            ("slug", slug)
        } else if let Some(title) = local.title.as_deref().filter(|_| {
            !local.authors.is_empty() || local.links.iter().any(|s| github_repo(s).is_some())
        }) {
            ("searchFilter", title)
        } else {
            return;
        };
        let Some(headers) = self.curseforge_headers() else {
            row.catalog_retry = true;
            return;
        };
        let Ok(mut url) = reqwest::Url::parse(&format!(
            "{}/mods/search",
            self.config.curseforge_base_url.trim_end_matches('/')
        )) else {
            return;
        };
        url.query_pairs_mut().extend_pairs([
            ("gameId", "432"),
            ("classId", "6"),
            ("pageSize", "50"),
            (key, term),
        ]);
        // Only contact the configured metadata provider, never a descriptor-supplied URL.
        let body = self
            .api_get(url.as_str(), &headers, 2 * 1024 * 1024)
            .await
            .ok()
            .filter(|r| r.status == 200)
            .and_then(|r| serde_json::from_slice::<Value>(&r.body).ok());
        match body {
            Some(body) => {
                if let Some(id) = unique_result(&body, local, slug) {
                    attach(&id);
                }
            }
            None => row.catalog_retry = true, // Keep the inventory visible; retry on normal Sync.
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn candidate() -> Value {
        json!({"id":620770,"gameId":432,"classId":6,"name":"Expanded Delight","slug":"expanded-delight","authors":[{"name":"ianm1647"}],"links":{"sourceUrl":"https://github.com/ianm1647/expandeddelight"}})
    }
    fn page(rows: Vec<Value>) -> Value {
        json!({"data":rows,"pagination":{"index":0,"resultCount":rows.len(),"totalCount":rows.len()}})
    }
    #[test]
    fn catalog_project_requires_exact_unique_publisher_evidence() {
        let mut local = CatalogEvidence {
            title: Some("Expanded Delight".into()),
            ..Default::default()
        };
        assert_eq!(unique_result(&page(vec![candidate()]), &local, None), None);
        local.authors.push("ianm1647".into());
        let expected = Some("620770".into());
        assert_eq!(
            unique_result(&page(vec![candidate()]), &local, None),
            expected
        );
        let mut other = candidate();
        other["id"] = json!(1);
        assert_eq!(
            unique_result(&page(vec![candidate(), other.clone()]), &local, None),
            None
        );
        other["name"] = json!("Expanded Delight Reforged");
        assert_eq!(
            unique_result(&page(vec![other.clone()]), &local, None),
            None
        );
        assert_eq!(
            unique_result(&page(vec![other, candidate()]), &local, None),
            expected
        );
        local.authors.clear();
        local
            .links
            .push("https://github.com/ianm1647/expandeddelight/issues".into());
        assert_eq!(
            unique_result(&page(vec![candidate()]), &local, None),
            expected
        );
        let mut partial = page(vec![candidate()]);
        partial["pagination"]["totalCount"] = json!(57);
        assert_eq!(unique_result(&partial, &local, None), None);
        local.links[0] = "https://github.com/ianm1647/different".into();
        assert_eq!(unique_result(&page(vec![candidate()]), &local, None), None);
    }

    #[tokio::test]
    async fn catalog_project_provenance_requires_current_content_hash_and_wins_over_descriptor() {
        let hashes = ModHashes {
            sha1: "a".repeat(40),
            sha512: "b".repeat(128),
            ..Default::default()
        };
        let hints: ModProviderHints = serde_json::from_value(json!({"v":1,"hints":{
            format!("curseforge:sha1:{}", hashes.sha1):{"provider":"curseforge","project_id":"620770","file_id":"100","expected":{"sha1":hashes.sha1}}
        }})).unwrap();
        let meta = ModMetadata {
            mod_id: Some("a".into()),
            project_links: vec!["https://www.curseforge.com/projects/2".into()],
            ..Default::default()
        };
        let tmp = tempfile::tempdir().unwrap();
        let svc = EnrichmentService::new(crate::mod_enrichment::EnrichmentConfig::new(tmp.path()))
            .unwrap();
        for (sha1, expected) in [(hashes.sha1.clone(), "620770"), ("c".repeat(40), "2")] {
            let evidence = CatalogEvidence::from_local(
                &meta,
                Some(&hints),
                &ModHashes {
                    sha1,
                    ..hashes.clone()
                },
            );
            let mut row = Enrichment::default();
            svc.attach_catalog_project(&mut row, &evidence).await;
            assert_eq!(row.catalog_projects[0].project_id, expected);
            assert!(row.platforms.is_empty() && row.file_metadata.is_empty());
        }
    }

    #[test]
    fn catalog_project_canonical_urls_are_project_scoped() {
        assert!(matches!(
            canonical("https://www.curseforge.com/projects/620770"),
            Some(Canonical::Numeric("620770"))
        ));
        assert!(matches!(
            canonical("https://www.curseforge.com/minecraft/mc-mods/expanded-delight/"),
            Some(Canonical::Slug("expanded-delight"))
        ));
        for bad in [
            "https://curseforge.com.evil.example/projects/620770",
            "https://www.curseforge.com/minecraft/mc-mods/expanded-delight/files/123",
            "https://curseforge.com/projects/-42",
            "https://curseforge.com/projects/20?x",
        ] {
            assert!(canonical(bad).is_none());
        }
        let local = CatalogEvidence::default();
        assert_eq!(
            unique_result(&page(vec![candidate()]), &local, Some("other")),
            None
        );
        assert_eq!(
            unique_result(&page(vec![candidate()]), &local, Some("expanded-delight")),
            Some("620770".into())
        );
    }
}
