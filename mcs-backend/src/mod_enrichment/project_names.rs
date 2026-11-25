//! Non-recursive display metadata, invoked once by explicit Sync only.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
pub(crate) const MAX_NAMES_PER_FILE: usize = 256;
const BATCH_SIZE: usize = 64;
const RESPONSE_CAP: usize = 4 * 1024 * 1024;
const SUCCESS_TTL_MS: u64 = 24 * 60 * 60 * 1000;
const FAILURE_BACKOFF_MS: u64 = 5 * 60 * 1000;

// Publisher-declared Modrinth and CurseForge project IDs (not local loader aliases, titles or slugs).
// This only groups display evidence; it never supplies a declaration or installed target.
// https://github.com/mezz/MezzConfig/blob/65e3d81fb3581d39fe895e50b467fe4e716bd34f/gradle.properties
// https://github.com/mezz/MezzConfigGui/blob/87b2978377f67f8ca686fccdade15920c6702da0/gradle.properties
const PUBLISHER_PROJECTS: &[(&str, &str, &str)] = &[
    ("7tEfOcA7", "1689768", "MezzConfig"),
    ("BOHUKqOz", "1700987", "MezzConfig GUI"),
    // Tuinity/Moonrise @ dc27e877315df4b59e4dcb0d0680ddbd9094538c:
    // neoforge/src/main/resources/META-INF/neoforge.mods.toml and build.gradle.kts.
    ("KOHu7RCS", "1096335", "Moonrise"),
];

/// Display evidence only: never use the shared key to satisfy a dependency.
pub(crate) fn publisher_project(provider: &str, project: &str) -> Option<(&'static str, &'static str)> {
    PUBLISHER_PROJECTS.iter().find_map(|&(mr, cf, title)| match provider {
        "modrinth" if project == mr => Some((mr, title)),
        "curseforge" if project == cf => Some((mr, title)),
        _ => None,
    })
}

/// A project label cache, not a file/version association or a dependency graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectName {
    pub provider: Provider,
    pub project_id: String,
    pub name: Option<String>,
    /// Last attempted lookup (not proof that retained stale text was refreshed).
    pub checked_ms: u64,
    pub retry_after_ms: u64,
}
impl ProjectName {
    pub(crate) fn merge_cache(&mut self, other: &Self, conflict: &mut bool) {
        *conflict |= self.name.as_ref().zip(other.name.as_ref()).is_some_and(|(a,b)| a != b);
        if self.name.is_none() { self.name = other.name.clone(); }
        if other.checked_ms > self.checked_ms {
            self.checked_ms = other.checked_ms;
            self.retry_after_ms = other.retry_after_ms;
        } else if other.checked_ms == self.checked_ms {
            self.retry_after_ms = self.retry_after_ms.max(other.retry_after_ms);
        }
        if *conflict { self.name = None; self.retry_after_ms = 0; }
    }
    pub(crate) fn valid_root(matched: &ProviderMatch) -> bool {
        if !Self::valid_id(matched.provider,&matched.project_id) { return false; }
        match matched.provider {
            Provider::Modrinth => matched.file_id.is_none() && matched.version_id.as_deref().is_some_and(|v|Self::valid_id(matched.provider,v)),
            Provider::CurseForge => matched.file_id.as_deref().is_some_and(|v|Self::valid_id(matched.provider,v) && matched.version_id.as_deref().is_none_or(|other|other==v)),
        }
    }
    pub(crate) fn valid_id(provider: Provider, id: &str) -> bool {
        if id.len() > 32 { return false; }
        crate::catalog::Provider::parse(provider.as_str()).ok().is_some_and(|p| crate::catalog::query::id(p,id).is_ok())
            && (provider != Provider::CurseForge || id.parse::<u64>().ok().is_some_and(|n| n.to_string() == id))
    }
    pub(crate) fn clean_name(value: &str) -> Option<String> {
        if value.len() > 512 { return None; }
        let value=value.trim();
        (!value.is_empty() && !value.chars().any(char::is_control)).then(||value.to_owned())
    }
}
impl EnrichmentService {
    pub(crate) async fn direct_project_names(&self, projects: Vec<ProjectName>) -> Vec<ProjectName> {
        self.direct_project_names_with_timeout(projects,Duration::from_secs(15)).await
    }
    async fn direct_project_names_with_timeout(&self, projects: Vec<ProjectName>, batch_timeout: Duration) -> Vec<ProjectName> {
        let now=now_ms();
        let mut unique=BTreeMap::new();
        let mut conflicts = BTreeSet::new();
        for mut entry in projects {
            if !self.config.provider_enabled(entry.provider) || !ProjectName::valid_id(entry.provider,&entry.project_id) { continue; }
            entry.name=entry.name.as_deref().and_then(ProjectName::clean_name);
            let key=(entry.provider,entry.project_id.clone());
            unique.entry(key.clone()).and_modify(|old:&mut ProjectName| {
                let mut conflict = conflicts.contains(&key);
                old.merge_cache(&entry, &mut conflict);
                if conflict { conflicts.insert(key.clone()); }
            }).or_insert(entry);
        }
        // A sequential lane does not queue one future per project/batch, or let
        // a slow provider occupy another lane's entire timeout at the semaphore.
        for provider in [Provider::Modrinth, Provider::CurseForge] {
            let mut pending: Vec<_> = unique.values_mut().filter(|v| v.provider == provider &&
                (v.retry_after_ms <= now || v.checked_ms > now || v.retry_after_ms > now.saturating_add(SUCCESS_TTL_MS))).collect();
            let mut deferred_until = None;
            for entries in pending.chunks_mut(BATCH_SIZE) {
                if let Some(until) = deferred_until {
                    for entry in entries { entry.retry_after_ms = until; }
                    continue;
                }
                let ids: Vec<_> = entries.iter().map(|v| v.project_id.clone()).collect();
                let names = tokio::time::timeout(batch_timeout, self.project_name_batch(provider, &ids)).await.ok().flatten();
                let checked = now_ms();
                if names.is_none() {
                    // Batch-wide failure: retain completed work, stop sending to
                    // this provider, and defer its tail without claiming a lookup.
                    deferred_until = Some(checked.saturating_add(FAILURE_BACKOFF_MS));
                }
                for entry in entries {
                    let found = names.as_ref().and_then(|rows| rows.get(&entry.project_id));
                    entry.checked_ms = checked;
                    entry.retry_after_ms = checked.saturating_add(if found.is_some() { SUCCESS_TTL_MS } else { FAILURE_BACKOFF_MS });
                    if let Some(name) = found { entry.name = Some(name.clone()); }
                }
                tokio::task::yield_now().await;
            }
        }
        unique.into_values().collect()
    }
    async fn project_name_batch(&self, provider: Provider, ids: &[String]) -> Option<BTreeMap<String,String>> {
        if ids.is_empty() || !self.config.provider_enabled(provider) { return None; }
        let (url, headers, body) = match provider {
            Provider::Modrinth => {
                let mut url=reqwest::Url::parse(&format!("{}/projects",self.config.modrinth_base_url.trim_end_matches('/'))).ok()?;
                url.query_pairs_mut().append_pair("ids",&serde_json::to_string(ids).ok()?);
                (url.to_string(), self.api_headers(&[]), None)
            }
            Provider::CurseForge => {
                let key=self.keys.curseforge_api_key()?;
                let numbers:Vec<u64>=ids.iter().map(|id|id.parse().unwrap()).collect();
                (format!("{}/mods",self.config.curseforge_base_url.trim_end_matches('/')),
                    self.api_headers(&[("x-api-key".into(),key)]),Some(json!({"modIds":numbers})))
            }
        };
        // Existing retry/cooldown and semaphore behavior, with a stricter display
        // per-batch attempt budget and deadline (including ready retries).
        let attempts=std::sync::atomic::AtomicUsize::new(0);
        let response=self.request_with_retry(&url,||async {
            if attempts.fetch_add(1,std::sync::atomic::Ordering::Relaxed) >= 3 {
                return Err(TransportError::Network("display request budget exhausted".into()));
            }
            if let Some(body)=&body { self.transport.post_json_bounded(&url,&headers,body,RESPONSE_CAP as u64).await }
            else { self.transport.get(&url,&headers,RESPONSE_CAP as u64).await }
        }).await.ok()?;
        if !(200..300).contains(&response.status) || response.body.len() > RESPONSE_CAP { return None; }
        let value:Value=serde_json::from_slice(&response.body).ok()?;
        let rows=if provider==Provider::Modrinth {value.as_array()?} else {value["data"].as_array()?};
        if rows.len() > BATCH_SIZE { return None; }
        let wanted:BTreeSet<_>=ids.iter().map(String::as_str).collect();
        let mut names=BTreeMap::new(); let mut conflicts=BTreeSet::new();
        for row in rows {
            let id=if provider==Provider::Modrinth {row["id"].as_str().map(str::to_owned)} else {row["id"].as_u64().map(|n|n.to_string())};
            let Some(id)=id else {continue};
            if !wanted.contains(id.as_str()) { continue; }
            let Some(name)=row[if provider==Provider::Modrinth {"title"} else {"name"}].as_str().and_then(ProjectName::clean_name) else { continue; };
            if names.get(&id).is_some_and(|old|old != &name) { conflicts.insert(id.clone()); }
            names.insert(id,name);
        }
        for id in conflicts { names.remove(&id); }
        Some(names)
    }
}

#[cfg(test)]
mod tests;
