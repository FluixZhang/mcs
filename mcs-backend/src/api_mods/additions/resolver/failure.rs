//! Structured acquisition failures. Links are official WEB pages, never artifacts.
use super::*;
use crate::api_mods::additions::types::{CommunityFailure, CommunityFailureCode, ManualDownloadGuidance};

#[derive(Debug)]
pub struct ResolutionFailure {
    pub message: String,
    pub community_failure: Option<CommunityFailure>,
}
impl From<String> for ResolutionFailure {
    fn from(message: String) -> Self { Self { message, community_failure: None } }
}
impl From<&str> for ResolutionFailure {
    fn from(message: &str) -> Self { message.to_owned().into() }
}
impl ResolutionFailure {
    pub(super) fn metadata(provider: Provider, project: &str, version: &str, message: String) -> Self {
        Self { message, community_failure: Some(CommunityFailure {
            code:CommunityFailureCode::MetadataUnavailable, provider:provider.name().into(), project_id:project.into(), version_id:version.into(),
            file_name:None, manual_download:None,
        }) }
    }
    pub(super) fn root(provider: Provider, project: &str, version: &str, file: &str, raw_project: &Value, code: CommunityFailureCode, message: String) -> Self {
        let manual_download = matches!(code, CommunityFailureCode::DistributionRestricted | CommunityFailureCode::DownloadUnavailable)
            .then(|| ManualDownloadGuidance { project_url: official_project_page(provider, project, raw_project), file_url:None });
        Self { message, community_failure: Some(CommunityFailure {
            code, provider:provider.name().into(), project_id:project.into(), version_id:version.into(), file_name:Some(file.into()), manual_download,
        }) }
    }
}

fn official_project_page(provider: Provider, id: &str, project: &Value) -> Option<String> {
    crate::catalog::query::id(provider, id).ok()?;
    // Same established public routes as Catalog::detail, but only AFTER verified
    // canonical identity. Do not forward arbitrary links.websiteUrl values.
    match provider {
        Provider::Mr if project["id"].as_str() == Some(id) && project["project_type"] == "mod" => {
            Some(format!("https://modrinth.com/mod/{id}"))
        }
        Provider::Cf if project["id"].as_u64().map(|value| value.to_string()).as_deref() == Some(id)
            && project["classId"] == 6 && project["gameId"] == 432 => {
            let slug = project["slug"].as_str()?;
            // No slash, query, fragment, dot segments, percent escapes or userinfo.
            if slug.is_empty() || slug.len() > 128 || !slug.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte)) { return None; }
            Some(format!("https://www.curseforge.com/minecraft/mc-mods/{slug}"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manual_pages_require_canonical_official_metadata_and_never_forward_arbitrary_links() {
        let mut project = serde_json::json!({"id":1042,"classId":6,"gameId":432,"slug":"synthetic-mod","links":{"websiteUrl":"https://evil.invalid/"}});
        assert_eq!(official_project_page(Provider::Cf, "1042", &project).as_deref(), Some("https://www.curseforge.com/minecraft/mc-mods/synthetic-mod"));
        assert!(official_project_page(Provider::Cf, "9999", &project).is_none());
        for slug in [Value::Null, serde_json::json!(""), serde_json::json!(".."), serde_json::json!("../other"), serde_json::json!("x?key=secret"), serde_json::json!("%2e%2e"), serde_json::json!("https://evil.invalid")] {
            project["slug"] = slug;
            assert!(official_project_page(Provider::Cf, "1042", &project).is_none());
        }
        let mr = serde_json::json!({"id":"Root","project_type":"mod"});
        assert_eq!(official_project_page(Provider::Mr, "Root", &mr).as_deref(), Some("https://modrinth.com/mod/Root"));
        assert!(official_project_page(Provider::Mr, "Other", &mr).is_none());
        assert!(official_project_page(Provider::Mr, "../Root", &mr).is_none());
    }
}
