use super::*;

impl EnrichmentService {

    // -- Modrinth ------------------------------------------------------------

    pub(super) async fn modrinth_lookup(
        &self,
        sha512_group: &[(usize, String)],
        sha1_group: &[(usize, String)],
        inputs: &[EnrichInput],
    ) -> HashMap<usize, LookupResult> {
        let mut out: HashMap<usize, LookupResult> = HashMap::new();
        if !self.config.provider_enabled(Provider::Modrinth) { return out; }
        if !sha512_group.is_empty() {
            self.modrinth_batch(sha512_group, "sha512", inputs, &mut out).await;
        }
        if !sha1_group.is_empty() {
            self.modrinth_batch(sha1_group, "sha1", inputs, &mut out).await;
        }
        out
    }

    pub(super) async fn modrinth_batch(
        &self,
        group: &[(usize, String)],
        algorithm: &str,
        inputs: &[EnrichInput],
        out: &mut HashMap<usize, LookupResult>,
    ) {
        for chunk in group.chunks(self.config.max_batch.max(1)) {
            let hashes: Vec<String> = chunk.iter().map(|(_, hash)| hash.clone()).collect();
            let url = format!("{}/version_files", self.config.modrinth_base_url.trim_end_matches('/'));
            let body = json!({ "hashes": hashes, "algorithm": algorithm });
            let response = match self.api_post(&url, &[], &body).await {
                Ok(response) => response,
                Err(error) => {
                    let message = error.to_string();
                    for (idx, _) in chunk {
                        out.insert(*idx, LookupResult::failed(message.clone()));
                    }
                    continue;
                }
            };
            if response.status == 404 {
                for (idx, _) in chunk {
                    out.insert(*idx, LookupResult::missing());
                }
                continue;
            }
            if !(200..300).contains(&response.status) {
                let message = format!("modrinth HTTP {}", response.status);
                for (idx, _) in chunk {
                    out.insert(*idx, LookupResult::failed(message.clone()));
                }
                continue;
            }
            let parsed: Value = match serde_json::from_slice(&response.body) {
                Ok(value) => value,
                Err(error) => {
                    let message = format!("modrinth parse: {error}");
                    for (idx, _) in chunk {
                        out.insert(*idx, LookupResult::failed(message.clone()));
                    }
                    continue;
                }
            };
            let Some(map) = parsed.as_object() else {
                for (idx, _) in chunk {
                    out.insert(*idx, LookupResult::missing());
                }
                continue;
            };

            // Collect the project ids we still need details for.
            let mut wanted_projects: Vec<(usize, String, String, Value)> = Vec::new(); // idx, hash, project_id, version
            for (idx, hash) in chunk {
                let Some(version) = map.get(hash) else {
                    out.insert(*idx, LookupResult::missing());
                    continue;
                };
                let project_id = version
                    .get("project_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                if project_id.is_empty() {
                    out.insert(*idx, LookupResult::missing());
                    continue;
                }
                wanted_projects.push((*idx, hash.clone(), project_id, version.clone()));
            }

            let projects = self.modrinth_projects(&wanted_projects).await;
            for (idx, hash, project_id, version) in wanted_projects {
                let detail = projects.get(&project_id).cloned();
                let mut matched = build_modrinth_match(&project_id, &version, detail.as_ref(), inputs[idx].platform_hint.as_ref());
                matched.exact_file = crate::mod_platform::modrinth_file_facts(&version, algorithm, &hash);
                out.insert(idx, LookupResult { matched: Some(matched), not_found: false, failed: false, error: None });
            }
        }
    }

    /// Fetch (and de-duplicate) Modrinth project + team details with bounded
    /// concurrency. Missing details are not fatal: the hash match still stands.
    pub(super) async fn modrinth_projects(
        &self,
        wanted: &[(usize, String, String, Value)],
    ) -> HashMap<String, Value> {
        let unique: Vec<String> = {
            let mut set: HashSet<String> = HashSet::new();
            let mut ordered = Vec::new();
            for (_, _, project_id, _) in wanted {
                if set.insert(project_id.clone()) {
                    ordered.push(project_id.clone());
                }
            }
            ordered
        };
        let base = self.config.modrinth_base_url.trim_end_matches('/').to_string();
        let mut map = HashMap::new();
        if unique.len() > 1 {
            let pct = |raw: &str| -> String {
                let mut out = String::with_capacity(raw.len() * 2);
                for b in raw.bytes() {
                    if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                        out.push(b as char);
                    } else {
                        out.push_str(&format!("%{b:02X}"));
                    }
                }
                out
            };
            let mut teams = Vec::new();
            let mut team_seen = HashSet::new();
            for chunk in unique.chunks(self.config.max_batch.max(1)) {
                let ids_json = serde_json::to_string(chunk).unwrap_or_else(|_| "[]".into());
                let batch_url = format!("{base}/projects?ids={}", pct(&ids_json));
                if let Ok(resp) = self.api_get(&batch_url, &[], 4 * 1024 * 1024).await {
                    if (200..300).contains(&resp.status) {
                        if let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(&resp.body) {
                            for item in items {
                                if let Some(pid) = item.get("id").and_then(|v| v.as_str()).map(str::to_string) {
                                    if let Some(t) = item.get("team").and_then(|v| v.as_str()).map(str::to_string) {
                                        if team_seen.insert(t.clone()) {
                                            teams.push(t);
                                        }
                                    }
                                    map.insert(pid, item);
                                }
                            }
                        }
                    }
                }
            }
            if !teams.is_empty() {
                let mut team_authors: HashMap<String, String> = HashMap::new();
                for chunk in teams.chunks(self.config.max_batch.max(1)) {
                    let t_json = serde_json::to_string(chunk).unwrap_or_else(|_| "[]".into());
                    let t_url = format!("{base}/teams?ids={}", pct(&t_json));
                    if let Ok(t_resp) = self.api_get(&t_url, &[], 4 * 1024 * 1024).await {
                        if (200..300).contains(&t_resp.status) {
                            if let Ok(Value::Array(groups)) = serde_json::from_slice::<Value>(&t_resp.body) {
                                for group in groups {
                                    let Some(members) = group.as_array() else { continue };
                                    let Some(tid) = members.first().and_then(|m| m.get("team_id")).and_then(|v| v.as_str()) else { continue };
                                    let pick = members
                                        .iter()
                                        .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("Owner"))
                                        .or_else(|| members.first());
                                    if let Some(author) = pick
                                        .and_then(|m| m.get("user"))
                                        .and_then(|u| u.get("name").or_else(|| u.get("username")))
                                        .and_then(|v| v.as_str())
                                        .filter(|s| !s.is_empty())
                                    {
                                        team_authors.insert(tid.to_string(), author.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
                for val in map.values_mut() {
                    if let Some(tid) = val.get("team").and_then(|v| v.as_str()).map(str::to_string) {
                        if let Some(author) = team_authors.get(&tid) {
                            if let Some(obj) = val.as_object_mut() {
                                obj.insert("mcs_author".to_string(), Value::String(author.clone()));
                            }
                        }
                    }
                }
            }
            if !map.is_empty() {
                return map;
            }
        }

        let results = futures_util::stream::iter(unique.into_iter().map(|project_id| {
            let url = format!("{base}/project/{project_id}");
            async move {
                let response = self.api_get(&url, &[], 1024 * 1024).await?;
                if !(200..300).contains(&response.status) {
                    return Err::<(String, Value), EnrichmentError>(EnrichmentError::Transport(format!("modrinth project HTTP {}", response.status)));
                }
                let value: Value = serde_json::from_slice(&response.body)?;
                Ok::<(String, Value), EnrichmentError>((project_id, value))
            }
        }))
        .buffer_unordered(self.config.concurrency.clamp(1, settings::MAX_FILE_CONCURRENCY))
        .collect::<Vec<_>>()
        .await;

        for result in results {
            match result {
                Ok((project_id, mut value)) => {
                    // Best-effort team lookup for an author name.
                    if let Some(team) = value.get("team").and_then(|v| v.as_str()).map(str::to_string) {
                        if let Ok(author) = self.modrinth_team_author(&team).await {
                            if let Some(object) = value.as_object_mut() {
                                object.insert("mcs_author".to_string(), Value::String(author));
                            }
                        }
                    }
                    map.insert(project_id, value);
                }
                Err(error) => {
                    tracing::debug!(%error, "Modrinth project detail fetch failed");
                }
            }
        }
        map
    }

    pub(super) async fn modrinth_team_author(&self, team_id: &str) -> Result<String, EnrichmentError> {
        let url = format!(
            "{}/team/{}/members",
            self.config.modrinth_base_url.trim_end_matches('/'),
            team_id
        );
        let response = self.api_get(&url, &[], 512 * 1024).await?;
        if !(200..300).contains(&response.status) {
            return Err(EnrichmentError::Transport(format!("modrinth team HTTP {}", response.status)));
        }
        let value: Value = serde_json::from_slice(&response.body)?;
        let members = value.as_array().cloned().unwrap_or_default();
        let pick = members
            .iter()
            .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("Owner"))
            .or_else(|| members.first());
        Ok(pick
            .and_then(|m| m.get("user"))
            .and_then(|u| u.get("name").or_else(|| u.get("username")))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string())
    }

    // -- CurseForge ----------------------------------------------------------

    pub(super) async fn curseforge_lookup(
        &self,
        murmur_group: &[(usize, u32)],
        inputs: &[EnrichInput],
    ) -> HashMap<usize, LookupResult> {
        let mut out: HashMap<usize, LookupResult> = HashMap::new();
        if !self.config.provider_enabled(Provider::CurseForge) || murmur_group.is_empty() {
            return out;
        }
        let Some(auth) = self.curseforge_headers() else {
            for (idx, _) in murmur_group {
                out.insert(*idx, LookupResult::failed("curseforge api key missing"));
            }
            return out;
        };

        for chunk in murmur_group.chunks(self.config.max_batch.max(1)) {
            let fingerprints: Vec<u32> = chunk.iter().map(|(_, fp)| *fp).collect();
            let url = format!("{}/fingerprints/432", self.config.curseforge_base_url.trim_end_matches('/'));
            let body = json!({ "fingerprints": fingerprints });
            let response = match self.api_post(&url, &auth, &body).await {
                Ok(response) => response,
                Err(error) => {
                    let message = error.to_string();
                    for (idx, _) in chunk {
                        out.insert(*idx, LookupResult::failed(message.clone()));
                    }
                    continue;
                }
            };
            if !(200..300).contains(&response.status) {
                let message = format!("curseforge HTTP {}", response.status);
                for (idx, _) in chunk {
                    out.insert(*idx, LookupResult::failed(message.clone()));
                }
                continue;
            }
            let parsed: Value = match serde_json::from_slice(&response.body) {
                Ok(value) => value,
                Err(error) => {
                    let message = format!("curseforge parse: {error}");
                    for (idx, _) in chunk {
                        out.insert(*idx, LookupResult::failed(message.clone()));
                    }
                    continue;
                }
            };
            let exact = parsed
                .get("data")
                .and_then(|d| d.get("exactMatches"))
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            // Map fingerprint -> file object.
            let mut by_fp: HashMap<u32, Value> = HashMap::new();
            for match_entry in exact {
                let Some(file) = match_entry.get("file") else { continue };
                let Some(fp) = file
                    .get("fileFingerprint")
                    .and_then(|v| v.as_u64())
                    .or_else(|| match_entry.get("id").and_then(|v| v.as_u64()))
                else {
                    continue;
                };
                by_fp.insert(fp as u32, file.clone());
            }

            // Collect mod detail requests for entries that pass the collision guard.
            let mut wanted_mods: Vec<(usize, u64, Value)> = Vec::new();
            for (idx, fp) in chunk {
                let Some(file) = by_fp.get(fp) else {
                    out.insert(*idx, LookupResult::missing());
                    continue;
                };
                // Murmur collision guard: verify the returned file sha1.
                let local_sha1 = inputs[*idx].hashes.sha1.as_deref().map(str::to_ascii_lowercase);
                let returned_sha1 = curseforge_file_sha1(file);
                if let (Some(local), Some(returned)) = (local_sha1.as_deref(), returned_sha1.as_deref()) {
                    if local != returned {
                        tracing::warn!(fingerprint = *fp, "CurseForge murmur2 collision; sha1 mismatch discarded");
                        out.insert(*idx, LookupResult::missing());
                        continue;
                    }
                }
                let Some(mod_id) = file.get("modId").and_then(|v| v.as_u64()) else {
                    out.insert(*idx, LookupResult::missing());
                    continue;
                };
                wanted_mods.push((*idx, mod_id, file.clone()));
            }

            // Keep project details for both platforms; Modrinth preference is a
            // presentation decision, not a reason to omit CurseForge information.
            let mod_details = self.curseforge_mods(&wanted_mods, &auth).await;
            for (idx, mod_id, file) in wanted_mods {
                let detail = mod_details.get(&mod_id).cloned();
                let matched = build_curseforge_match(mod_id, &file, detail.as_ref(), inputs[idx].platform_hint.as_ref());
                let verified = match (
                    inputs[idx].hashes.sha1.as_deref().map(str::to_ascii_lowercase),
                    curseforge_file_sha1(&file),
                ) {
                    (Some(local), Some(returned)) => Some(local == returned),
                    _ => None,
                };
                let mut matched = matched;
                matched.verified_sha1 = verified;
                out.insert(idx, LookupResult { matched: Some(matched), not_found: false, failed: false, error: None });
            }
        }
        out
    }

    pub(super) async fn curseforge_mods(
        &self,
        wanted: &[(usize, u64, Value)],
        auth: &[(String, String)],
    ) -> HashMap<u64, Value> {
        let unique: Vec<u64> = {
            let mut set: HashSet<u64> = HashSet::new();
            let mut ordered = Vec::new();
            for (_, mod_id, _) in wanted {
                if set.insert(*mod_id) {
                    ordered.push(*mod_id);
                }
            }
            ordered
        };
        let base = self.config.curseforge_base_url.trim_end_matches('/').to_string();
        let mut map = HashMap::new();
        if unique.len() > 1 {
            let batch_url = format!("{base}/mods");
            let body = json!({ "modIds": unique });
            if let Ok(resp) = self.api_post(&batch_url, auth, &body).await {
                if (200..300).contains(&resp.status) {
                    if let Ok(parsed) = serde_json::from_slice::<Value>(&resp.body) {
                        if let Some(items) = parsed.get("data").and_then(|v| v.as_array()) {
                            for item in items {
                                if let Some(mid) = item.get("id").and_then(|v| v.as_u64()) {
                                    map.insert(mid, item.clone());
                                }
                            }
                            if !map.is_empty() {
                                return map;
                            }
                        }
                    }
                }
            }
        }
        let results = futures_util::stream::iter(unique.into_iter().map(|mod_id| {
            let url = format!("{base}/mods/{mod_id}");
            async move {
                let response = self.api_get(&url, auth, 1024 * 1024).await?;
                if !(200..300).contains(&response.status) {
                    return Err::<(u64, Value), EnrichmentError>(EnrichmentError::Transport(format!("curseforge mod HTTP {}", response.status)));
                }
                let value: Value = serde_json::from_slice(&response.body)?;
                Ok::<(u64, Value), EnrichmentError>((mod_id, value.get("data").cloned().unwrap_or(Value::Null)))
            }
        }))
        .buffer_unordered(self.config.concurrency.clamp(1, settings::MAX_FILE_CONCURRENCY))
        .collect::<Vec<_>>()
        .await;

        for result in results {
            match result {
                Ok((mod_id, data)) => {
                    map.insert(mod_id, data);
                }
                Err(error) => tracing::debug!(%error, "CurseForge mod detail fetch failed"),
            }
        }
        map
    }

    // -- API request helpers -------------------------------------------------

    pub(super) async fn api_post(
        &self,
        url: &str,
        extra_headers: &[(String, String)],
        body: &Value,
    ) -> Result<HttpResponse, EnrichmentError> {
        let headers = self.api_headers(extra_headers);
        self.request_with_retry(url, || {
            let headers = headers.clone();
            let body = body.clone();
            async move { self.transport.post_json(url, &headers, &body).await }
        })
        .await
    }

    pub(super) async fn api_get(
        &self,
        url: &str,
        extra_headers: &[(String, String)],
        max_bytes: u64,
    ) -> Result<HttpResponse, EnrichmentError> {
        let headers = self.api_headers(extra_headers);
        self.request_with_retry(url, || {
            let headers = headers.clone();
            async move { self.transport.get(url, &headers, max_bytes).await }
        })
        .await
    }

    pub(super) fn api_headers(&self, extra: &[(String, String)]) -> Vec<(String, String)> {
        let mut headers = vec![("user-agent".to_string(), self.config.user_agent.clone())];
        headers.extend(extra.iter().cloned());
        headers
    }

    /// Execute a request, retrying 429/503/timeout with `Retry-After` support.
    pub(super) async fn request_with_retry<F, Fut>(&self, url: &str, mut call: F) -> Result<HttpResponse, EnrichmentError>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<HttpResponse, TransportError>>,
    {
        let origin = reqwest::Url::parse(url).map(|u| u.origin().ascii_serialization()).unwrap_or_default();
        let mut attempt = 0u32;
        loop {
            // A rate-limited peer delays new attempts for this API origin too.
            // Never retain the cooldown mutex over sleep or transport IO.
            loop {
                let until = self.api_cooldowns.lock().await.get(&origin).copied();
                match until {
                    Some(until) if until > tokio::time::Instant::now() => tokio::time::sleep_until(until).await,
                    _ => break,
                }
            }
            let permit = self.request_slots.acquire().await.expect("request semaphore is open");
            // A queued request may have waited behind a peer that just got 429.
            if self.api_cooldowns.lock().await.get(&origin).is_some_and(|until| *until > tokio::time::Instant::now()) {
                drop(permit);
                continue;
            }
            let response = tokio::time::timeout(self.config.request_timeout, call())
                .await.unwrap_or(Err(TransportError::Timeout));
            drop(permit); // Backoff must not occupy a transport slot.
            match response {
                Ok(response) if response.status == 429 || response.status == 503 => {
                    let wait = retry_after_ms(&response).unwrap_or_else(|| backoff_ms(attempt));
                    let until = tokio::time::Instant::now() + Duration::from_millis(wait.min(60_000));
                    {
                        let mut cooldowns = self.api_cooldowns.lock().await;
                        let deadline = cooldowns.entry(origin.clone()).or_insert(until);
                        *deadline = (*deadline).max(until);
                    }
                    if attempt >= self.config.max_retries {
                        return Ok(response);
                    }
                    attempt += 1;
                }
                Ok(response) => return Ok(response),
                Err(TransportError::Timeout) if attempt < self.config.max_retries => {
                    tokio::time::sleep(Duration::from_millis(backoff_ms(attempt))).await;
                    attempt += 1;
                }
                // Custom transports may include credentials in error messages.
                // Public/persisted errors expose only a safe category.
                Err(error) => return Err(EnrichmentError::Transport(match error {
                    TransportError::Timeout => "timeout",
                    TransportError::TooLarge => "response exceeded the size cap",
                    TransportError::Network(_) => "network request failed",
                }.into())),
            }
        }
    }

    // -- Icons ---------------------------------------------------------------

}
