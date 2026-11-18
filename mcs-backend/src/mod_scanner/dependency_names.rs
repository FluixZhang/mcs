//! One display-only pass inside explicit Sync's existing publication boundary.
use super::*;
use crate::mod_enrichment::{ProjectName,Provider,MAX_PROJECT_NAMES,MAX_NAMES_PER_FILE};
use std::collections::{BTreeMap,BTreeSet};
const MAX_WORK: usize = 131_072;
const PER_FILE: usize = MAX_NAMES_PER_FILE;
type Key = (Provider,String);
fn allowed(provider:Provider, policy:Option<u8>) -> bool {
    policy.is_none_or(|p| p & if provider==Provider::Modrinth {1} else {2} != 0)
}
fn step(work:&mut usize) -> bool { *work+=1; *work<=MAX_WORK }
fn current<'a>(item:&'a Prepared, old:&BTreeMap<&str,&'a CachedFile>) -> Option<(&'a ModHashes,&'a Enrichment)> {
    match &item.kind {
        PreparedKind::Reuse {hashes,enrichment,..} => Some((hashes,enrichment)),
        PreparedKind::Touch {..} => old.get(item.disk.file.as_str()).map(|r|(&r.hashes,&r.enrichment)),
    }
}
fn verified<'a>(matched:&'a crate::mod_enrichment::ProviderMatch, hashes:&ModHashes, size:u64) -> Option<&'a crate::mod_platform::ExactFileMetadata> {
    if !ProjectName::valid_root(matched) {return None;}
    crate::mod_platform::verified_file_facts(matched,&hashes.sha1,&hashes.sha512,size)
}
fn seed(wanted:&mut BTreeMap<Key,ProjectName>, conflicts:&mut BTreeSet<Key>, value:&ProjectName) {
    let key=(value.provider,value.project_id.clone());
    let Some(old)=wanted.get_mut(&key) else {return};
    let mut conflict=conflicts.contains(&key);
    old.merge_cache(value,&mut conflict);
    if conflict {conflicts.insert(key);}
}
fn seed_labels(wanted:&mut BTreeMap<Key,ProjectName>, conflicts:&mut BTreeSet<Key>, matched:&crate::mod_enrichment::ProviderMatch, work:&mut usize) {
    if matched.dependency_names.is_empty() {return;}
    let mut direct=BTreeSet::new();
    for dep in matched.exact_file.as_ref().and_then(|f|f.dependencies.as_ref()).into_iter().flatten() {
        if !step(work) {return;}
        if let Some(id)=dep.project_id.as_ref().filter(|id|ProjectName::valid_id(matched.provider,id)) {direct.insert(id.as_str());}
    }
    for name in matched.dependency_names.iter().take(PER_FILE) {
        if !step(work) {return;}
        if name.provider==matched.provider && direct.contains(name.project_id.as_str()) {seed(wanted,conflicts,name);}
    }
}
impl ModScanner {
    pub(super) async fn sync_dependency_names(&self, all:&mut [Prepared], cached:&[CachedFile]) -> Result<(),ScanError> {
        if !self.config.enrich_enabled { return Ok(()); }
        let policy=self.enrichment.provider_policy();
        if policy==Some(0) {return Ok(());}
        let old:BTreeMap<_,_>=cached.iter().take(MAX_WORK).map(|r|(r.file.as_str(),r)).collect();
        let mut wanted=BTreeMap::new(); let mut work=0;
        let mut conflicts=BTreeSet::new();
        for item in all.iter() {
            if !step(&mut work) {break;}
            let Some((hashes,enrichment))=current(item,&old) else {continue};
            for matched in &enrichment.file_metadata {
                if !step(&mut work) {break;}
                if !allowed(matched.provider,policy) {continue;}
                let Some(facts)=verified(matched,hashes,item.disk.stat.size) else {continue};
                for dep in facts.dependencies.iter().flatten() {
                    if !step(&mut work) {break;}
                    let Some(id)=dep.project_id.as_ref().filter(|id|ProjectName::valid_id(matched.provider,id)) else {continue};
                    let key=(matched.provider,id.clone());
                    if wanted.len()<MAX_PROJECT_NAMES || wanted.contains_key(&key) {
                        wanted.entry(key).or_insert(ProjectName {provider:matched.provider,project_id:id.clone(),name:None,checked_ms:0,retry_after_ms:0});
                    }
                }
            }
        }
        if wanted.is_empty() {return Ok(());}
        // Old per-instance records preserve name caches even when the normal
        // exact-file refresh reconstructed a ProviderMatch without display data.
        for row in cached.iter().take(MAX_WORK) {
            if !step(&mut work) {break;}
            for matched in &row.enrichment.file_metadata {
                if !step(&mut work) {break;}
                if !allowed(matched.provider,policy) || verified(matched,&row.hashes,row.size).is_none() {continue;}
                seed_labels(&mut wanted,&mut conflicts,matched,&mut work);
            }
        }
        for item in all.iter() {
            if !step(&mut work) {break;}
            let Some((hashes,enrichment))=current(item,&old) else {continue};
            for matched in &enrichment.file_metadata {
                if !step(&mut work) {break;}
                if !allowed(matched.provider,policy) || verified(matched,hashes,item.disk.stat.size).is_none() {continue;}
                seed_labels(&mut wanted,&mut conflicts,matched,&mut work);
                if let Some(name)=matched.title.as_deref().and_then(ProjectName::clean_name) {
                    let checked=enrichment.checked_ms.unwrap_or(0);
                    seed(&mut wanted,&mut conflicts,&ProjectName {provider:matched.provider,project_id:matched.project_id.clone(),name:Some(name),checked_ms:checked,retry_after_ms:checked.saturating_add(86_400_000)});
                }
            }
        }
        if self.journal.cancelled() {return Err(ScanError::Invalid("模组信息同步已取消".into()));}
        let requested:BTreeSet<_>=wanted.keys().cloned().collect();
        let output=tokio::select! {
            biased;
            _ = async {while !self.journal.cancelled() {tokio::time::sleep(std::time::Duration::from_millis(50)).await;}} => return Err(ScanError::Invalid("模组信息同步已取消".into())),
            result=tokio::time::timeout(std::time::Duration::from_secs(16),self.enrichment.enrich_dependency_names(wanted.into_values().collect())) => {
                // Display-only timeout/failure must not discard exact-file facts.
                result.ok().and_then(Result::ok).unwrap_or_default()
            }
        };
        if self.journal.cancelled() {return Err(ScanError::Invalid("模组信息同步已取消".into()));}
        let mut updates=BTreeMap::new();
        for mut name in output.into_iter().take(MAX_PROJECT_NAMES) {
            if !ProjectName::valid_id(name.provider,&name.project_id) {continue;}
            let key=(name.provider,name.project_id.clone());
            if !requested.contains(&key) || !allowed(name.provider,policy) {continue;}
            name.name=name.name.as_deref().and_then(ProjectName::clean_name);
            updates.insert(key,name);
        }
        if updates.is_empty() {return Ok(());}
        // Give applying the already bounded response its own finite traversal.
        let mut work=0;
        for item in all.iter_mut() {
            if !step(&mut work) {break;}
            let Some((hashes,enrichment))=current(item,&old) else {continue};
            let mut next=enrichment.clone(); let mut changed=false;
            for matched in &mut next.file_metadata {
                if !step(&mut work) {break;}
                let Some(facts)=verified(matched,hashes,item.disk.stat.size) else {continue};
                let mut direct=BTreeSet::new();
                for dep in facts.dependencies.iter().flatten() {if !step(&mut work) {break;} if let Some(id)=dep.project_id.as_ref().filter(|id|ProjectName::valid_id(matched.provider,id)) {direct.insert(id.clone());}}
                if work > MAX_WORK {break;}
                let mut names:BTreeMap<_,_>=matched.dependency_names.iter().take(PER_FILE).filter(|n|n.provider==matched.provider && direct.contains(&n.project_id)).map(|n|(n.project_id.clone(),n.clone())).collect();
                for id in direct {
                    if let Some(name)=updates.get(&(matched.provider,id.clone())) {
                        let mut name=name.clone();
                        if name.name.is_none() {name.name=names.get(&id).and_then(|prior|prior.name.clone());}
                        names.insert(id,name);
                    }
                }
                let names:Vec<_>=names.into_values().take(PER_FILE).collect();
                if names!=matched.dependency_names {matched.dependency_names=names; changed=true;}
            }
            if !changed {continue;}
            match &mut item.kind {
                PreparedKind::Reuse {enrichment,..} => *enrichment=next,
                PreparedKind::Touch {..} => if let Some(old)=old.get(item.disk.file.as_str()) {
                    item.kind=PreparedKind::Reuse {hashes:old.hashes.clone(),metadata:old.metadata.clone(),provided:old.provided.clone(),enrichment:next,moved_from:None,enrich_needed:false};
                }
            }
        }
        Ok(())
    }
}
