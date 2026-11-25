//! Display metadata only. Release IDs and canonical parents come from the
//! configured Modrinth API, never from titles, filenames or loader versions.
use super::*;

pub type ReleaseCache = BTreeMap<String, ReleaseLabel>;
#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseLabel {
    pub project_id: Option<String>,
    pub version_number: Option<String>,
    pub checked_ms: u64,
    pub retry_after_ms: u64,
}
impl ReleaseLabel {
    pub(crate) fn valid_id(id: &str) -> bool {
        ProjectName::valid_id(Provider::Modrinth, id)
    }
    pub(crate) fn clean<'a>(number: &'a str, id: &str, project: &str) -> Option<&'a str> {
        let text = number.trim();
        (Self::valid_id(id)
            && Self::valid_id(project)
            && number.len() <= 512
            && !number.chars().any(char::is_control)
            && !text.is_empty()
            && text != id
            && text != project)
            .then_some(text)
    }
    pub(crate) fn number(&self, id: &str, expected: Option<&str>) -> Option<&str> {
        let project = self.project_id.as_deref()?;
        if expected.is_some_and(|p| p != project) {
            return None;
        }
        Self::clean(self.version_number.as_deref()?, id, project)
    }
}
impl ProviderMatch {
    /// Display number of this exact Modrinth release, not a CurseForge file title.
    /// The caller must verify this match against the physical file before use.
    pub(crate) fn modrinth_release_number(&self) -> Option<&str> {
        if self.provider != Provider::Modrinth || !ProjectName::valid_root(self) { return None; }
        let id = self.version_id.as_deref()?;
        self.version_name.as_deref().and_then(|n| ReleaseLabel::clean(n, id, &self.project_id))
            .or_else(|| self.release_labels.get(id)?.number(id, Some(&self.project_id)))
    }
}
impl EnrichmentService {
    pub(crate) async fn refresh_release_labels(&self, mut cache: ReleaseCache) -> ReleaseCache {
        if !self.config.provider_enabled(Provider::Modrinth) {
            return ReleaseCache::new();
        }
        let now = now_ms();
        let pending: Vec<_> = cache
            .iter()
            .filter(|(id, v)| {
                ReleaseLabel::valid_id(id) && (v.retry_after_ms <= now || v.checked_ms > now)
            })
            .map(|(id, _)| id.clone())
            .collect();
        // Chunk size bounds URL/response size, not the number of releases per sync.
        let mut pending = pending.into_iter();
        let size = self.config.max_batch.clamp(1, 64);
        let batches = std::iter::from_fn(|| {
            let batch: Vec<_> = pending.by_ref().take(size).collect();
            (!batch.is_empty()).then_some(batch)
        });
        let tasks = futures_util::stream::iter(batches)
            .map(|ids| async move {
                let response = self.release_batch(&ids).await;
                (ids, response)
            })
            .buffer_unordered(self.config.concurrency.clamp(1, 8));
        futures_util::pin_mut!(tasks);
        while let Some((ids, response)) = tasks.next().await {
            let checked = now_ms();
            for id in ids {
                let entry = cache.get_mut(&id).unwrap();
                let ttl = match &response {
                    Some(rows) => {
                        if let Some((project, number)) = rows.get(&id) {
                            entry.project_id = Some(project.clone());
                            entry.version_number.clone_from(number);
                            if number.is_some() {
                                self.config.cache_ttl_ms()
                            } else {
                                self.config.notfound_ttl_ms()
                            }
                        } else {
                            entry.project_id = None;
                            entry.version_number = None;
                            self.config.notfound_ttl_ms()
                        }
                    }
                    None => self.config.error_backoff_ms(), // retain last known good label
                };
                entry.checked_ms = checked;
                entry.retry_after_ms = checked.saturating_add(ttl);
            }
        }
        cache
    }
    async fn release_batch(
        &self,
        ids: &[String],
    ) -> Option<BTreeMap<String, (String, Option<String>)>> {
        const CAP: u64 = 8 * 1024 * 1024;
        let mut url = reqwest::Url::parse(&format!(
            "{}/versions",
            self.config.modrinth_base_url.trim_end_matches('/')
        ))
        .ok()?;
        url.query_pairs_mut()
            .append_pair("ids", &serde_json::to_string(ids).ok()?);
        let response = self.api_get(url.as_str(), &[], CAP).await.ok()?;
        if response.status != 200 || response.body.len() as u64 > CAP {
            return None;
        }
        #[derive(Deserialize)]
        struct Row {
            id: String,
            project_id: String,
            version_number: Option<String>,
        }
        let rows: Vec<Row> = serde_json::from_slice(&response.body).ok()?;
        let mut found = BTreeMap::new();
        for row in rows {
            if !ids.contains(&row.id) || !ReleaseLabel::valid_id(&row.project_id) {
                return None;
            }
            // An unusable label is unknown, not permission to show an opaque ID.
            let number = row
                .version_number
                .as_deref()
                .and_then(|number| ReleaseLabel::clean(number, &row.id, &row.project_id))
                .map(str::to_owned);
            if found.insert(row.id, (row.project_id, number)).is_some() {
                return None;
            }
        }
        Some(found)
    }
}
