//! Sync-only inventory pass; use even settled L0 records, without reopening jars.
use super::*;
use crate::mod_enrichment::{ProjectName, Provider, ProviderMatch, ReleaseCache, ReleaseLabel};
use std::collections::{BTreeMap, BTreeSet};

fn verified<'a>(
    m: &'a ProviderMatch,
    hashes: &ModHashes,
    size: u64,
) -> Option<&'a crate::mod_platform::ExactFileMetadata> {
    if m.provider != Provider::Modrinth || !ProjectName::valid_root(m) {
        return None;
    }
    crate::mod_platform::verified_file_facts(m, &hashes.sha1, &hashes.sha512, size)
}
// Full/incremental scans and per-file sync checkpoints may reconstruct a match.
// Carry over only an identical verified root's display cache; reads still check
// the current declaration and the provider-reported parent of each release.
pub(super) fn retain_for_refresh(
    old: &mut Enrichment,
    next: &mut Enrichment,
    hashes: &ModHashes,
    size: u64,
) {
    for m in &mut next.file_metadata {
        if verified(m, hashes, size).is_none() {
            continue;
        }
        if let Some(prior) = old.file_metadata.iter_mut().find(|p| {
            p.project_id == m.project_id
                && p.version_id == m.version_id
                && verified(p, hashes, size).is_some()
        }) {
            m.release_labels = std::mem::take(&mut prior.release_labels);
        }
    }
}
impl ModScanner {
    pub(super) async fn sync_release_labels(
        &self,
        all: &mut [Prepared],
        cached: &[CachedFile],
    ) -> Result<(), ScanError> {
        if !self.config.enrich_enabled
            || self
                .enrichment
                .provider_policy()
                .is_some_and(|p| p & 1 == 0)
        {
            return Ok(());
        }
        let old: BTreeMap<_, _> = cached.iter().map(|r| (r.file.as_str(), r)).collect();
        // Index actual declarations, not the paginated/truncated presentation graph.
        let mut projects = BTreeSet::new();
        let mut pins = BTreeSet::new();
        let mut roots = Vec::new();
        let mut needed: BTreeMap<(usize, usize), BTreeSet<String>> = BTreeMap::new();
        for (i, item) in all.iter().enumerate() {
            let (hashes, enrichment) = match &item.kind {
                PreparedKind::Reuse {
                    hashes, enrichment, ..
                } => (hashes, enrichment),
                PreparedKind::Touch { .. } => {
                    let Some(r) = old.get(item.disk.file.as_str()) else {
                        continue;
                    };
                    (&r.hashes, &r.enrichment)
                }
            };
            for (j, m) in enrichment.file_metadata.iter().enumerate() {
                let Some(facts) = verified(m, hashes, item.disk.stat.size) else {
                    continue;
                };
                let id = m.version_id.as_deref().unwrap();
                if m.version_name
                    .as_deref()
                    .and_then(|n| ReleaseLabel::clean(n, id, &m.project_id))
                    .is_none()
                {
                    roots.push(((i, j), m.project_id.clone(), id.to_owned()));
                }
                for dep in facts.dependencies.iter().flatten() {
                    if let Some(project) = &dep.project_id {
                        if !ReleaseLabel::valid_id(project) {
                            continue;
                        }
                        projects.insert(project.clone());
                    }
                    if let Some(id) = dep
                        .version_id
                        .as_ref()
                        .filter(|id| ReleaseLabel::valid_id(id))
                    {
                        needed.entry((i, j)).or_default().insert(id.clone());
                        pins.insert(id.clone());
                    }
                }
            }
        }
        for (root, project, id) in roots {
            if projects.contains(&project) || pins.contains(&id) {
                needed.entry(root).or_default().insert(id);
            }
        }
        let mut cache = ReleaseCache::new();
        for id in needed.values().flatten() {
            cache.entry(id.clone()).or_default();
        }
        if cache.is_empty() {
            return Ok(());
        }
        // Normal exact-file enrichment may have reconstructed ProviderMatch this
        // run. Seed from the last publication; fresh explicit misses count too.
        for r in cached {
            for m in &r.enrichment.file_metadata {
                if verified(m, &r.hashes, r.size).is_none() {
                    continue;
                }
                for (id, v) in &m.release_labels {
                    if let Some(slot) = cache.get_mut(id) {
                        if v.checked_ms > slot.checked_ms {
                            *slot = v.clone();
                        }
                    }
                }
            }
        }
        let cache = tokio::select! {biased;
            _=async {while !self.journal.cancelled(){tokio::time::sleep(std::time::Duration::from_millis(50)).await;}}=>return Err(ScanError::Invalid("模组信息同步已取消".into())),
            cache=self.enrichment.enrich_release_labels(cache)=>cache,
        };
        for ((i, j), ids) in needed {
            let labels = ids
                .into_iter()
                .filter_map(|id| cache.get(&id).map(|v| (id, v.clone())))
                .collect();
            let item = &mut all[i];
            if let PreparedKind::Touch { .. } = &item.kind {
                let r = old[item.disk.file.as_str()];
                if r.enrichment.file_metadata[j].release_labels == labels {
                    continue;
                }
                item.kind = PreparedKind::Reuse {
                    hashes: r.hashes.clone(),
                    metadata: r.metadata.clone(),
                    provided: r.provided.clone(),
                    enrichment: r.enrichment.clone(),
                    moved_from: None,
                    enrich_needed: false,
                };
            }
            if let PreparedKind::Reuse { enrichment, .. } = &mut item.kind {
                enrichment.file_metadata[j].release_labels = labels;
            }
        }
        Ok(())
    }
}
