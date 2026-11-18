//! Non-recursive display metadata, invoked once by explicit Sync only.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
// Inventory-sized candidate/cache scope; the network budget stays only 64.
pub(crate) const MAX_PROJECT_NAMES: usize = 2048;
pub(crate) const MAX_NAMES_PER_FILE: usize = 256;
const REQUEST_BUDGET: usize = 64;
const RESPONSE_CAP: usize = 4 * 1024 * 1024;
const SUCCESS_TTL_MS: u64 = 24 * 60 * 60 * 1000;
const FAILURE_BACKOFF_MS: u64 = 5 * 60 * 1000;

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
        self.direct_project_names_until(projects,tokio::time::Instant::now()+Duration::from_secs(15)).await
    }
    async fn direct_project_names_until(&self, projects: Vec<ProjectName>, deadline: tokio::time::Instant) -> Vec<ProjectName> {
        let now=now_ms();
        let mut unique=BTreeMap::new();
        let mut conflicts = BTreeSet::new();
        for mut entry in projects.into_iter().take(MAX_PROJECT_NAMES * 2) {
            if !self.config.provider_enabled(entry.provider) || !ProjectName::valid_id(entry.provider,&entry.project_id) { continue; }
            entry.name=entry.name.as_deref().and_then(ProjectName::clean_name);
            let key=(entry.provider,entry.project_id.clone());
            if unique.len() < MAX_PROJECT_NAMES || unique.contains_key(&key) {
                unique.entry(key.clone()).and_modify(|old:&mut ProjectName| {
                    let mut conflict = conflicts.contains(&key);
                    old.merge_cache(&entry, &mut conflict);
                    if conflict { conflicts.insert(key.clone()); }
                }).or_insert(entry);
            }
        }
        // Unknown names first, so stale-but-useful installed titles do not exhaust
        // the budget before absent optional projects get their first lookup.
        let mut pending:Vec<_>=unique.iter().filter(|(_,v)| v.retry_after_ms <= now || v.checked_ms > now || v.retry_after_ms > now.saturating_add(SUCCESS_TTL_MS))
            .map(|(k,v)|(v.name.is_some(),k.clone())).collect();
        pending.sort(); pending.truncate(REQUEST_BUDGET);
        let mr:Vec<_>=pending.iter().filter(|(_,k)| k.0==Provider::Modrinth).map(|(_,k)|k.1.clone()).collect();
        let cf:Vec<_>=pending.iter().filter(|(_,k)| k.0==Provider::CurseForge).map(|(_,k)|k.1.clone()).collect();
        let (mr_result,cf_result)=tokio::join!(
            tokio::time::timeout_at(deadline,self.project_name_batch(Provider::Modrinth,&mr)),
            tokio::time::timeout_at(deadline,self.project_name_batch(Provider::CurseForge,&cf)));
        let results=[(Provider::Modrinth,mr_result.ok().flatten()),(Provider::CurseForge,cf_result.ok().flatten())];
        for (_,key) in pending {
            let entry=unique.get_mut(&key).unwrap();
            let found=results.iter().find(|(p,_)| *p==key.0).and_then(|(_,r)|r.as_ref()).and_then(|r|r.get(&key.1));
            entry.checked_ms=now;
            entry.retry_after_ms=now.saturating_add(if found.is_some() { SUCCESS_TTL_MS } else { FAILURE_BACKOFF_MS });
            // Timeout/missing/malformed/wrong-ID response is NOT project absence.
            // Keep any previously verified name and every exact-file fact.
            if let Some(name)=found { entry.name=Some(name.clone()); }
        }
        unique.into_values().filter(|v| v.checked_ms != 0 || v.name.is_some()).collect()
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
        // attempt budget as well as the shared deadline (including ready retries).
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
        if rows.len() > REQUEST_BUDGET { return None; }
        let wanted:BTreeSet<_>=ids.iter().map(String::as_str).collect();
        let mut names=BTreeMap::new(); let mut conflicts=BTreeSet::new();
        for row in rows {
            let id=if provider==Provider::Modrinth {row["id"].as_str()?.to_owned()} else {row["id"].as_u64()?.to_string()};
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
