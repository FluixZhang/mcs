use super::*;

impl ModScanner {
    pub(super) async fn execute_scan(self: &Arc<Self>, req: ScanRequest, run_id: String) -> Result<ScanSummary, ScanError> {
        let started = now_ms();
        self.insert_run(&req, &run_id, started, &run_id).await?;
        let result = match self.begin_log(&req, &run_id).await {
            Ok(()) => self.run_scan(req.clone(), run_id.clone()).await,
            Err(error) => Err(error),
        };
        self.terminal_failure(&req, &run_id, started, &result).await?;
        result
    }

    pub(super) async fn execute_refresh(self: &Arc<Self>, req: RefreshRequest, run_id: String) -> Result<ScanSummary, ScanError> {
        let started = now_ms();
        let scan_req = refresh_scan_request(&req);
        self.insert_run(&scan_req, &run_id, started, &run_id).await?;
        let result = match self.begin_log(&scan_req, &run_id).await {
            Ok(()) => self.run_refresh(req, run_id.clone()).await,
            Err(error) => Err(error),
        };
        self.terminal_failure(&scan_req, &run_id, started, &result).await?;
        result
    }

    async fn terminal_failure(&self, req: &ScanRequest, id: &str, started_ms: u64, result: &Result<ScanSummary, ScanError>) -> Result<(), ScanError> {
        if let Err(error) = result {
            self.finish_run(id, "error", now_ms(), Some(error.to_string())).await?;
            let summary = ScanSummary { run_id: id.into(), instance_id: req.instance_id.clone(),
                mode: if req.trigger == ScanTrigger::Refresh { "refresh".into() } else { req.mode.as_str().into() },
                trigger: req.trigger.as_str().into(), status: "error".into(), started_ms,
                finished_ms: now_ms(), counts: ScanCounts::default(), log_id: Some(id.into()), error: Some(error.to_string()) };
            let log_result = self.finish_log(req, id, &summary_log_lines(&[], &summary)).await;
            let event_result = self.emit_event(req, &summary).await;
            log_result?;
            event_result?;
        }
        Ok(())
    }

    // A checkpoint is only reusable file information, not a successful scan:
    // do not advance instance generation/revision, finish the run, or GC rows.
    async fn checkpoint_sync_file(&self, instance_id: &str, item: &Prepared) -> Result<(), ScanError> {
        let PreparedKind::Reuse { hashes, metadata, provided, enrichment, .. } = &item.kind else { return Ok(()) };
        if !hashes.is_valid() || enrichment.checked_ms.is_none() || enrichment.fetch_error.is_some() {
            return Ok(());
        }
        let instance_id = instance_id.to_owned();
        let disk = item.disk.clone();
        let hashes = hashes.clone();
        let metadata_json = serde_json::to_string(metadata).map_err(|error| ScanError::Db(error.to_string()))?;
        let provided_json = serde_json::to_string(provided).map_err(|error| ScanError::Db(error.to_string()))?;
        let enrichment_json = serde_json::to_string(enrichment).map_err(|error| ScanError::Db(error.to_string()))?;
        let journal = self.journal.clone();
        self.with_conn(move |conn| {
            // Serialize cancellation acceptance with this short transaction only;
            // never hold the publication guard across provider/icon IO.
            let _publication = journal.publication().map_err(ScanError::Db)?;
            if journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
            if read_stat(&disk.path).ok().as_ref() != Some(&disk.stat) {
                return Err(ScanError::Invalid("文件在同步期间变化，信息未保存".into()));
            }
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = now_ms();
            tx.execute(
                "INSERT INTO mod_file (instance_id, path, enabled_name, dir_state, size, mtime_ns, ctime_ns, inode,
                        sha1, sha256, sha512, murmur2, metadata_json, provided_json, enrichment_json,
                        is_bridge, parser_version, first_seen_ms, last_seen_ms, last_generation, missing_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?18, 0, NULL)
                 ON CONFLICT(instance_id, path) DO UPDATE SET
                    enabled_name = excluded.enabled_name, dir_state = excluded.dir_state,
                    size = excluded.size, mtime_ns = excluded.mtime_ns, ctime_ns = excluded.ctime_ns, inode = excluded.inode,
                    sha1 = excluded.sha1, sha256 = excluded.sha256, sha512 = excluded.sha512, murmur2 = excluded.murmur2,
                    metadata_json = excluded.metadata_json, provided_json = excluded.provided_json,
                    enrichment_json = excluded.enrichment_json, is_bridge = excluded.is_bridge,
                    parser_version = excluded.parser_version, last_seen_ms = excluded.last_seen_ms, missing_ms = NULL",
                params![instance_id, disk.file, disk.enabled_name, dir_state_str(disk.state),
                    disk.stat.size as i64, disk.stat.mtime_ns, disk.stat.ctime_ns, disk.stat.inode.map(|v| v as i64),
                    hashes.sha1, hashes.sha256, hashes.sha512, hashes.murmur2 as i64,
                    metadata_json, provided_json, enrichment_json, (disk.enabled_name == BRIDGE_COMPANION) as i64,
                    PARSER_VERSION, now],
            )?;
            if journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
            if read_stat(&disk.path).ok().as_ref() != Some(&disk.stat) {
                return Err(ScanError::Invalid("文件在同步期间变化，信息未保存".into()));
            }
            tx.commit()?;
            Ok(())
        }).await
    }

    // -- scan pipeline ------------------------------------------------------

    async fn run_scan(self: &Arc<Self>, req: ScanRequest, run_id: String) -> Result<ScanSummary, ScanError> {
        let started_ms = now_ms();
        let log_id = run_id.clone();

        // Load the cache once; every later step compares against it.
        let cached = self.list_files(&req.instance_id).await?;
        let generation = self.next_generation(&req.instance_id).await?;

        let mods_dir = req.mods_dir.clone();
        let force_all = req.mode == ScanMode::Full;
        let mode = req.mode;
        let parser_version = PARSER_VERSION;
        let cached_for_plan = cached.clone();
        let plan = tokio::task::spawn_blocking(move || {
            plan_scan(&mods_dir, &cached_for_plan, mode, parser_version)
        })
        .await
        .map_err(|error| ScanError::Io(error.to_string()))?;

        let mut plan = plan?;

        // Hash the files whose stat changed, with bounded concurrency.
        let inspect = std::mem::take(&mut plan.inspect);
        if !inspect.is_empty() {
            let concurrency = self.config.parse_concurrency.max(1);
            let jobs = inspect.into_iter().map(|job| {
                let path = job.disk.path.clone();
                let force = job.force;
                let old = job.old_same_path.clone();
                tokio::task::spawn_blocking(move || inspect_file(&path, force, old))
            });
            let mut results = futures_util::stream::iter(jobs)
                .buffer_unordered(concurrency);
            while let Some(result) = results.next().await {
                if self.journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
                let result = result.map_err(|error| ScanError::Io(error.to_string()))?;
                self.journal.progress(&req.instance_id, &result.disk.file, "hashing").await.map_err(ScanError::Db)?;
                plan.hashed.push(result);
            }
        }

        // Decide L1 (reuse) vs L2 (re-parse) without any shared state.
        let mut by_sha512: HashMap<String, usize> = HashMap::new();
        for (index, file) in cached.iter().enumerate() {
            if file.hashes.is_valid() && file.parser_version == PARSER_VERSION {
                by_sha512.entry(file.hashes.sha512.clone()).or_insert(index);
            }
        }
        let mut claimed: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut parse_jobs: Vec<ParseJob> = Vec::new();
        let mut prepared: Vec<Prepared> = Vec::new();

        for hashed in std::mem::take(&mut plan.hashed) {
            let counts = &mut plan.counts;
            if !hashed.stable {
                counts.unstable += 1;
                prepared.push(Prepared {
                    disk: hashed.disk.clone(),
                    kind: PreparedKind::Touch { update_stat: false },
                    log: format!("{}: 文件在读取期间发生变化，保留原缓存", hashed.disk.file),
                });
                continue;
            }
            counts.hashed += 1;
            // L1: same path, same content. A full scan deliberately skips this
            // reuse so every jar is re-parsed (cache repair).
            if !force_all {
                if let Some(old) = &hashed.old_same_path {
                    if old.parser_version == PARSER_VERSION && old.hashes.sha512 == hashed.hashes.sha512
                        && old.enabled == (hashed.disk.state == FileState::Enabled)
                        && old.platform == (hashed.disk.state == FileState::DisabledPlatform)
                        && old.enabled_name == hashed.disk.enabled_name {
                        counts.hash_same += 1;
                        prepared.push(Prepared {
                            disk: hashed.disk.clone(),
                            kind: PreparedKind::Touch { update_stat: true },
                            log: format!("{}: 内容未变（L1 哈希命中）", hashed.disk.file),
                        });
                        continue;
                    }
                }
                // L1 moved: identical content now lives under a new path.
                if let Some(index) = by_sha512.get(&hashed.hashes.sha512) {
                    let old = &cached[*index];
                    if !old.enabled_name.is_empty()
                        && old.parser_version == PARSER_VERSION
                        && !claimed.contains(&old.file)
                        && old.file != hashed.disk.file
                        && !req.mods_dir.join(&old.file).exists()
                    {
                        claimed.insert(old.file.clone());
                        counts.hash_same += 1;
                        counts.moved += 1;
                        prepared.push(Prepared {
                            disk: hashed.disk.clone(),
                            kind: PreparedKind::Reuse {
                                hashes: hashed.hashes.clone(),
                                metadata: old.metadata.clone(),
                                provided: old.provided.clone(),
                                enrichment: old.enrichment.clone(),
                                moved_from: Some(old.file.clone()),
                                enrich_needed: req.mode == ScanMode::Sync && (old.enrichment.checked_ms.is_none() || old.enrichment.catalog_retry || old.enrichment.fetch_error.is_some() || self.enrichment.policy_changed(&old.enrichment)),
                            },
                            log: format!("{}: 由 {} 移动而来（内容未变）", hashed.disk.file, old.file),
                        });
                        continue;
                    }
                }
            }
            parse_jobs.push(ParseJob {
                disk: hashed.disk.clone(),
                hashes: hashed.hashes.clone(),
                old_same_path: hashed.old_same_path.clone(),
            });
        }

        // Parse changed jars with bounded concurrency.
        if !parse_jobs.is_empty() {
            let concurrency = self.config.parse_concurrency.max(1);
            let config_enrich = self.config.enrich_enabled;
            let loader = req.loader;
            let info_only = req.mode == ScanMode::Sync;
            let jobs = parse_jobs.into_iter().map(|job| {
                let path = job.disk.path.clone();
                let hashes = job.hashes.clone();
                tokio::task::spawn_blocking(move || {
                    let before = read_stat(&path).ok();
                    let metadata = if info_only { modmeta::read_mod_info_for_loader(&path, loader) }
                        else { modmeta::read_mod_metadata_for_loader(&path, loader) };
                    let provided = if info_only { Vec::new() }
                        else { modmeta::read_mod_provided_ids_for_loader(&path, loader) };
                    let after = read_stat(&path).ok();
                    let stable = before.as_ref() == Some(&job.disk.stat) && before == after;
                    (job, hashes, metadata, provided, stable)
                })
            });
            let results = futures_util::stream::iter(jobs)
                .buffer_unordered(concurrency)
                .collect::<Vec<_>>()
                .await;
            for result in results {
                let (job, hashes, metadata, provided, stable) =
                    result.map_err(|error| ScanError::Io(error.to_string()))?;
                if !stable {
                    plan.counts.unstable += 1;
                    prepared.push(Prepared {
                        disk: job.disk.clone(),
                        kind: PreparedKind::Touch { update_stat: false },
                        log: format!("{}: 解析期间文件发生变化，保留原缓存", job.disk.file),
                    });
                    continue;
                }
                let parse_error = metadata.parse_error.is_some();
                if parse_error {
                    plan.counts.parse_errors += 1;
                }
                plan.counts.parsed += 1;
                let is_new = job.old_same_path.is_none();
                if is_new {
                    plan.counts.new += 1;
                } else {
                    plan.counts.changed += 1;
                }
                // Re-use an earlier enrichment only when the content hash is
                // unchanged (full scan of the same jar); otherwise re-enrich.
                let (enrichment, enrich_needed) = match &job.old_same_path {
                    Some(old) if old.hashes.sha512 == hashes.sha512 && old.enrichment.settled() => {
                        (old.enrichment.clone(), config_enrich)
                    }
                    _ => (Enrichment::default(), config_enrich),
                };
                let suffix = if is_new { "新增" } else { "更新" };
                prepared.push(Prepared {
                    disk: job.disk.clone(),
                    kind: PreparedKind::Reuse {
                        hashes,
                        metadata,
                        provided,
                        enrichment,
                        moved_from: None,
                        enrich_needed,
                    },
                    log: format!("{}: {suffix}，已重新解析", job.disk.file),
                });
            }
        }

        // Files planned without hashing (L0 unchanged / renames).
        let parsed_count = prepared.len();
        let mut all = prepared;
        all.extend(plan.touches);
        all.extend(plan.renames);

        // Revalidate upstream TTL from cached hashes, without opening unchanged jars.
        let hints = load_hints(&req.instance_dir).await;
        let cached_by_file: HashMap<&str, &CachedFile> =
            cached.iter().map(|old| (old.file.as_str(), old)).collect();
        let mut batch_indices = Vec::new();
        let mut batch_inputs = Vec::new();
        for (idx, item) in all.iter_mut().enumerate() {
            // An unstable read has no verified current identity. In particular,
            // never checkpoint old hashes paired with its new filesystem stat.
            if req.mode == ScanMode::Sync && matches!(&item.kind, PreparedKind::Touch { update_stat: false }) {
                continue;
            }
            if let PreparedKind::Touch { .. } = &item.kind {
                if let Some(old) = cached_by_file.get(item.disk.file.as_str()).copied() {
                    if self.config.enrich_enabled && (req.mode != ScanMode::Sync || old.enrichment.checked_ms.is_none() || old.enrichment.catalog_retry || old.enrichment.fetch_error.is_some() || self.enrichment.policy_changed(&old.enrichment)) {
                        item.kind = PreparedKind::Reuse {
                            hashes: old.hashes.clone(),
                            metadata: old.metadata.clone(),
                            provided: old.provided.clone(),
                            enrichment: old.enrichment.clone(),
                            moved_from: None,
                            enrich_needed: true,
                        };
                    }
                }
            }
            if let PreparedKind::Reuse {
                hashes,
                metadata,
                enrich_needed,
                ..
            } = &item.kind
            {
                if self.config.enrich_enabled && (*enrich_needed || force_all) {
                    let preferred = metadata.name.clone().or_else(|| modmeta::jar_stem(&item.disk.path));
                    batch_indices.push(idx);
                    batch_inputs.push(EnrichmentInput {
                        file: item.disk.file.clone(),
                        sha1: hashes.sha1.clone(),
                        sha512: hashes.sha512.clone(),
                        murmur2: hashes.murmur2,
                        preferred_name: preferred,
                        catalog_evidence: crate::mod_enrichment::CatalogEvidence::from_local(metadata, hints.as_ref(), hashes),
                        mod_id_hint: metadata.mod_id.clone(),
                        version_hint: metadata.version.clone(),
                        platform_hint: platform_hint(hints.as_ref(), hashes),
                        force: force_all || req.mode == ScanMode::Sync,
                    });
                }
            }
        }
        // Only network enrichment runs in workers. Journal IO belongs to this
        // coordinator and is always fully awaited (spawn_blocking cannot be
        // stopped by aborting its async waiter). On every exit, cooperatively
        // cancel network futures and drain all workers before releasing the run.
        let (stop, cancelled) = tokio::sync::watch::channel(false);
        let mut completed = tokio::task::JoinSet::new();
        let spawn_file = |tasks: &mut tokio::task::JoinSet<_>, idx, input| {
            let enrichment = self.enrichment.clone();
            let mut cancelled = cancelled.clone();
            tasks.spawn(async move {
                let output = tokio::select! {
                    biased;
                    _ = cancelled.changed() => Err("模组信息同步已取消".into()),
                    output = enrichment.enrich_file(input) => output,
                };
                (vec![idx], vec![output])
            });
        };
        let mut pending = batch_indices.into_iter().zip(batch_inputs);
        let enrichment_result: Result<(), ScanError> = async {
        if req.mode == ScanMode::Sync {
            for (idx, input) in pending.by_ref().take(self.enrichment.file_concurrency().clamp(2, 8)) {
                self.journal.progress(&req.instance_id, &input.file, "syncing").await.map_err(ScanError::Db)?;
                if self.journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
                spawn_file(&mut completed, idx, input);
            }
        } else {
            let (indices, inputs): (Vec<_>, Vec<_>) = pending.by_ref().unzip();
            let enrichment = self.enrichment.clone();
            let mut cancelled = cancelled.clone();
            completed.spawn(async move {
                let outputs = tokio::select! {
                    biased;
                    _ = cancelled.changed() => Vec::new(),
                    outputs = enrichment.enrich_files(inputs) => outputs,
                };
                (indices, outputs)
            });
        }
        loop {
            if self.journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
            let next = tokio::select! {
                next = completed.join_next() => next,
                // Journals expose a synchronous cancellation flag, not a Notify.
                // Poll it while IO/backoff is pending, without a lifecycle lock.
                _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => continue,
            };
            let Some(next) = next else { break };
            if self.journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
            let (batch_indices, batch_outputs) = next.map_err(|error| ScanError::Invalid(format!("模组信息同步任务失败: {error}")))?;
            for (idx, outcome) in batch_indices.into_iter().zip(batch_outputs.into_iter()) {
                let Some(item) = all.get_mut(idx) else { continue };
                let PreparedKind::Reuse { enrichment, hashes, .. } = &mut item.kind else { continue };
                match outcome {
                    Ok(output) => {
                        let mut result = output.enrichment;
                        result.provider_policy = self.enrichment.provider_policy();
                        if let Some(icon) = output.icon {
                            match self
                                .store_asset(icon.bytes, icon.mime, icon.source_url)
                                .await
                            {
                                Ok(key) => {
                                    result.icon_asset_key = Some(key);
                                    plan.counts.assets += 1;
                                }
                                Err(error) => {
                                    result.fetch_error = Some(format!("图标保存失败: {error}"));
                                }
                            }
                        }
                        if result.checked_ms.is_none() {
                            result.checked_ms = Some(now_ms());
                        }
                        if result.fetch_error.is_some()
                            && result.platforms.is_empty()
                            && result.provider.is_none()
                            && !self.enrichment.policy_changed(enrichment)
                        {
                            enrichment.fetch_error = result.fetch_error;
                            enrichment.checked_ms = result.checked_ms;
                        } else {
                            release_labels::retain_for_refresh(enrichment, &mut result, hashes, item.disk.stat.size);
                            *enrichment = result;
                        }
                        plan.counts.enriched += 1;
                    }
                    Err(error) => {
                        enrichment.fetch_error = Some(error);
                        enrichment.checked_ms = Some(now_ms());
                        plan.counts.enriched += 1;
                    }
                }
                if req.mode == ScanMode::Sync {
                    let error = enrichment.fetch_error.clone();
                    self.checkpoint_sync_file(&req.instance_id, item).await?;
                    self.journal.enriched(&req.instance_id, &item.disk.file, error.as_deref()).await.map_err(ScanError::Db)?;
                }
            }
            if req.mode == ScanMode::Sync && !self.journal.cancelled() {
                if let Some((idx, input)) = pending.next() {
                    self.journal.progress(&req.instance_id, &input.file, "syncing").await.map_err(ScanError::Db)?;
                    if self.journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
                    spawn_file(&mut completed, idx, input);
                }
            }
        }
        Ok(())
        }.await;
        stop.send_replace(true);
        while completed.join_next().await.is_some() {}
        enrichment_result?;
        for item in all.iter_mut().take(parsed_count) {
            if self.journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
            let PreparedKind::Reuse { enrichment, .. } = &mut item.kind else { continue };
            if enrichment.icon_asset_key.is_none() {
                let jar_path = item.disk.path.clone();
                let limit = self.config.asset_max_bytes;
                if let Ok(Some((bytes, mime))) =
                    tokio::task::spawn_blocking(move || extract_embedded_icon(&jar_path, limit)).await
                {
                    if self.journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
                    if let Ok(key) = self.store_asset(bytes, mime.to_string(), None).await {
                        enrichment.icon_asset_key = Some(key);
                        plan.counts.assets += 1;
                    }
                }
            }
        }

        if plan.counts.unstable > 0 {
            return Err(ScanError::Invalid("文件在扫描期间变化，缓存未发布；请重试".into()));
        }
        if req.mode == ScanMode::Sync {
            self.sync_dependency_names(&mut all, &cached).await?;
            self.sync_release_labels(&mut all, &cached).await?;
        }
        // Re-stat after all parsing/network activity. Never publish a mixed snapshot.
        let expected: HashMap<String, RawStat> = all.iter().map(|item| (item.disk.file.clone(), item.disk.stat.clone())).collect();
        let dir = req.mods_dir.clone();
        tokio::task::spawn_blocking(move || {
            let actual = enumerate_dir(&dir)?;
            if actual.len() != expected.len() || actual.iter().any(|entry| expected.get(&entry.file) != Some(&entry.stat)) {
                return Err(ScanError::Invalid("mods 目录在扫描期间变化，缓存未发布".into()));
            }
            Ok(())
        }).await.map_err(|error| ScanError::Io(error.to_string()))??;
        let _publication = self.journal.publication().map_err(ScanError::Db)?;
        // Publish atomically.
        let mut counts_snapshot = plan.counts.clone();
        let mut counts = plan.counts;
        counts.missing = 0;

        let log_lines: Vec<String> = all.iter().map(|item| item.log.clone()).collect();
        // Audit before publishing: an event/log write failure cannot GC unseen rows.
        let names: std::collections::HashSet<_> = all.iter().map(|item| item.disk.file.as_str()).collect();
        let moved: std::collections::HashSet<_> = all.iter().filter_map(|item| match &item.kind {
            PreparedKind::Reuse { moved_from, .. } => moved_from.as_deref(), _ => None,
        }).collect();
        let mut audit_counts = counts.clone();
        audit_counts.missing = cached.iter().filter(|old| !names.contains(old.file.as_str()) && !moved.contains(old.file.as_str())).count();
        let audit_summary = ScanSummary { run_id: run_id.clone(), instance_id: req.instance_id.clone(),
            mode: req.mode.as_str().into(), trigger: req.trigger.as_str().into(), status: "ok".into(), started_ms,
            finished_ms: now_ms(), counts: audit_counts, log_id: Some(log_id.clone()), error: None };
        self.finish_log(&req, &log_id, &summary_log_lines(&log_lines, &audit_summary)).await?;
        self.emit_event(&req, &audit_summary).await?;
        let instance_id = req.instance_id.clone();
        let finished_ms = now_ms();
        let run_id_for_db = run_id.clone();
        let log_id_for_db = log_id.clone();
        let journal = self.journal.clone();
        let missing = self
            .with_conn(move |conn| {
                if journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let now = now_ms();
                for item in &all {
                    match &item.kind {
                        PreparedKind::Touch { update_stat } => {
                            if *update_stat {
                                tx.execute(
                                    "UPDATE mod_file SET size = ?3, mtime_ns = ?4, ctime_ns = ?5, inode = ?6,
                                            last_generation = ?7, last_seen_ms = ?8, missing_ms = NULL
                                     WHERE instance_id = ?1 AND path = ?2",
                                    params![
                                        instance_id,
                                        item.disk.file,
                                        item.disk.stat.size as i64,
                                        item.disk.stat.mtime_ns,
                                        item.disk.stat.ctime_ns,
                                        item.disk.stat.inode.map(|value| value as i64),
                                        generation,
                                        now
                                    ],
                                )?;
                            } else {
                                tx.execute(
                                    "UPDATE mod_file SET last_generation = ?3, last_seen_ms = ?4, missing_ms = NULL
                                     WHERE instance_id = ?1 AND path = ?2",
                                    params![instance_id, item.disk.file, generation, now],
                                )?;
                            }
                        }
                        PreparedKind::Reuse {
                            hashes,
                            metadata,
                            provided,
                            enrichment,
                            moved_from,
                            ..
                        } => {
                            let metadata_json = serde_json::to_string(metadata).map_err(|error| ScanError::Db(error.to_string()))?;
                            let provided_json = serde_json::to_string(provided).map_err(|error| ScanError::Db(error.to_string()))?;
                            let enrichment_json = serde_json::to_string(enrichment).map_err(|error| ScanError::Db(error.to_string()))?;
                            let enabled_name = item.disk.enabled_name.clone();
                            let dir_state = dir_state_str(item.disk.state);
                            let is_bridge = item.disk.enabled_name == BRIDGE_COMPANION;
                            let moved = moved_from.clone();
                            let updated = if let Some(from) = moved {
                                tx.execute(
                                    "UPDATE mod_file SET path = ?3, enabled_name = ?4, dir_state = ?5,
                                            size = ?6, mtime_ns = ?7, ctime_ns = ?8, inode = ?9,
                                            sha1 = ?10, sha256 = ?11, sha512 = ?12, murmur2 = ?13,
                                            metadata_json = ?14, provided_json = ?15, enrichment_json = ?16,
                                            is_bridge = ?17, parser_version = ?18, last_generation = ?19,
                                            last_seen_ms = ?20, missing_ms = NULL
                                     WHERE instance_id = ?1 AND path = ?2",
                                    params![
                                        instance_id, from,
                                        item.disk.file, enabled_name, dir_state,
                                        item.disk.stat.size as i64, item.disk.stat.mtime_ns,
                                        item.disk.stat.ctime_ns, item.disk.stat.inode.map(|v| v as i64),
                                        hashes.sha1, hashes.sha256, hashes.sha512, hashes.murmur2 as i64,
                                        metadata_json, provided_json, enrichment_json,
                                        is_bridge as i64, PARSER_VERSION, generation, now
                                    ],
                                )?
                            } else {
                                0
                            };
                            if updated == 0 {
                                tx.execute(
                                    "INSERT INTO mod_file (instance_id, path, enabled_name, dir_state, size, mtime_ns, ctime_ns, inode,
                                            sha1, sha256, sha512, murmur2, metadata_json, provided_json, enrichment_json,
                                            is_bridge, parser_version, first_seen_ms, last_seen_ms, last_generation, missing_ms)
                                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?18, ?19, NULL)
                                     ON CONFLICT(instance_id, path) DO UPDATE SET
                                        enabled_name = excluded.enabled_name, dir_state = excluded.dir_state,
                                        size = excluded.size, mtime_ns = excluded.mtime_ns, ctime_ns = excluded.ctime_ns, inode = excluded.inode,
                                        sha1 = excluded.sha1, sha256 = excluded.sha256, sha512 = excluded.sha512, murmur2 = excluded.murmur2,
                                        metadata_json = excluded.metadata_json, provided_json = excluded.provided_json,
                                        enrichment_json = excluded.enrichment_json, is_bridge = excluded.is_bridge,
                                        parser_version = excluded.parser_version, last_seen_ms = excluded.last_seen_ms,
                                        last_generation = excluded.last_generation, missing_ms = NULL",
                                    params![
                                        instance_id, item.disk.file, enabled_name, dir_state,
                                        item.disk.stat.size as i64, item.disk.stat.mtime_ns,
                                        item.disk.stat.ctime_ns, item.disk.stat.inode.map(|v| v as i64),
                                        hashes.sha1, hashes.sha256, hashes.sha512, hashes.murmur2 as i64,
                                        metadata_json, provided_json, enrichment_json,
                                        is_bridge as i64, PARSER_VERSION, now, generation
                                    ],
                                )?;
                            }
                        }
                    }
                }
                // Only now, after every present file has been processed, mark
                // the rows that were not seen in this generation as missing.
                let missing = tx.execute(
                    "UPDATE mod_file SET missing_ms = ?2
                     WHERE instance_id = ?1 AND last_generation < ?3 AND missing_ms IS NULL",
                    params![instance_id, now, generation],
                )?;
                tx.execute(
                    "INSERT INTO instance_scan_state (instance_id, generation, last_status, last_log_id, last_finished_ms)
                     VALUES (?1, ?2, 'ok', ?3, ?4)
                     ON CONFLICT(instance_id) DO UPDATE SET generation = excluded.generation,
                        last_status = excluded.last_status, last_log_id = excluded.last_log_id,
                        last_finished_ms = excluded.last_finished_ms",
                    params![instance_id, generation, log_id_for_db, now],
                )?;
                counts_snapshot.missing = missing;
                let updated = tx.execute(
                    "UPDATE mod_scan_run SET status = 'ok', finished_ms = ?2, counts_json = ?3 WHERE run_id = ?1",
                    params![run_id_for_db, now, serde_json::to_string(&counts_snapshot).unwrap_or_else(|_| "{}".into())],
                )?;
                if updated != 1 {
                    return Err(ScanError::Db(format!("scan run {run_id_for_db} vanished before publish")));
                }
                if journal.cancelled() { return Err(ScanError::Invalid("模组信息同步已取消".into())); }
                tx.commit()?;
                Ok(missing)
            })
            .await?;

        counts.missing = missing;
        let summary = ScanSummary {
            run_id: run_id.clone(),
            instance_id: req.instance_id.clone(),
            mode: req.mode.as_str().into(),
            trigger: req.trigger.as_str().into(),
            status: "ok".into(),
            started_ms,
            finished_ms,
            counts,
            log_id: Some(log_id.clone()),
            error: None,
        };
        Ok(summary)
    }

    async fn run_refresh(self: &Arc<Self>, req: RefreshRequest, run_id: String) -> Result<ScanSummary, ScanError> {
        let started_ms = now_ms();
        let log_id = run_id.clone();
        let scan_req = refresh_scan_request(&req);

        let path = req.mods_dir.join(&req.file);
        let file = req.file.clone();
        let generation = self.next_generation(&req.instance_id).await?;
        let enriched = self.config.enrich_enabled;

        let outcome = tokio::task::spawn_blocking({
            let path = path.clone();
            let loader = req.loader;
            move || -> Result<(ModHashes, ModMetadata, Vec<ProvidedId>, bool, RawStat), ScanError> {
                let before = read_stat(&path).map_err(|error| ScanError::Io(error.to_string()))?;
                let hashes = hash_file(&path).map_err(|error| ScanError::Io(error.to_string()))?;
                let metadata = modmeta::read_mod_metadata_for_loader(&path, loader);
                let provided = modmeta::read_mod_provided_ids_for_loader(&path, loader);
                let after = read_stat(&path).map_err(|error| ScanError::Io(error.to_string()))?;
                let stable = before == after;
                Ok((hashes, metadata, provided, stable, after))
            }
        })
        .await
        .map_err(|error| ScanError::Io(error.to_string()))?;

        let (hashes, metadata, provided, stable, stat) = outcome?;
        if !stable {
            let error = ScanError::Invalid("文件在刷新期间发生变化，请重试".into());
            self.finish_run(&run_id, "error", now_ms(), Some(error.to_string())).await.ok();
            return Err(error);
        }

        let hints = load_hints(&req.instance_dir).await;
        let mut enrichment = self.list_files(&req.instance_id).await?.into_iter()
            .find(|old| old.file == req.file && old.hashes.sha512 == hashes.sha512)
            .map(|old| old.enrichment).unwrap_or_default();
        let mut assets = 0usize;
        if enriched {
            let preferred = metadata.name.clone().or_else(|| modmeta::jar_stem(&path));
            let input = EnrichmentInput {
                file: file.clone(),
                sha1: hashes.sha1.clone(),
                sha512: hashes.sha512.clone(),
                murmur2: hashes.murmur2,
                preferred_name: preferred,
                catalog_evidence: crate::mod_enrichment::CatalogEvidence::from_local(&metadata, hints.as_ref(), &hashes),
                mod_id_hint: metadata.mod_id.clone(),
                version_hint: metadata.version.clone(),
                platform_hint: platform_hint(hints.as_ref(), &hashes),
                force: true,
            };
            match self.enrichment.enrich_file(input).await {
                Ok(output) => {
                    enrichment = output.enrichment;
                    if let Some(icon) = output.icon {
                        match self.store_asset(icon.bytes, icon.mime, icon.source_url).await {
                            Ok(key) => {
                                enrichment.icon_asset_key = Some(key);
                                assets += 1;
                            }
                            Err(error) => {
                                enrichment.fetch_error = Some(format!("图标保存失败: {error}"));
                            }
                        }
                    }
                }
                Err(error) => {
                    enrichment.fetch_error = Some(error);
                }
            }
            if enrichment.checked_ms.is_none() {
                enrichment.checked_ms = Some(now_ms());
            }
        }
        if enrichment.icon_asset_key.is_none() {
            let jar_path = path.clone();
            let limit = self.config.asset_max_bytes;
            if let Ok(Some((bytes, mime))) =
                tokio::task::spawn_blocking(move || extract_embedded_icon(&jar_path, limit)).await
            {
                if let Ok(key) = self.store_asset(bytes, mime.to_string(), None).await {
                    enrichment.icon_asset_key = Some(key);
                    assets += 1;
                }
            }
        }

        let parse_error = metadata.parse_error.is_some();
        if read_stat(&path).map_err(|error| ScanError::Io(error.to_string()))? != stat {
            return Err(ScanError::Invalid("文件在刷新期间变化，缓存未发布".into()));
        }
        let enabled_name = split_state(&file).map(|(name, _)| name).unwrap_or_else(|| file.clone());
        let state = split_state(&file).map(|(_, state)| state).unwrap_or(FileState::Enabled);
        let is_bridge = enabled_name == BRIDGE_COMPANION;

        let summary = ScanSummary {
            run_id: run_id.clone(),
            instance_id: req.instance_id.clone(),
            mode: "refresh".into(),
            trigger: "refresh".into(),
            status: "ok".into(),
            started_ms,
            finished_ms: now_ms(),
            counts: ScanCounts {
                total: 1,
                changed: 1,
                parsed: 1,
                parse_errors: parse_error as usize,
                enriched: enriched as usize,
                assets,
                ..ScanCounts::default()
            },
            log_id: Some(log_id.clone()),
            error: None,
        };
        let log_lines = vec![format!("{file}: 单模组强制刷新完成")];
        self.finish_log(&scan_req, &log_id, &summary_log_lines(&log_lines, &summary))
            .await?;
        self.emit_event(&scan_req, &summary).await?;

        let instance = req.instance_id.clone();
        let file_for_db = file.clone();
        let metadata_json = serde_json::to_string(&metadata).map_err(|error| ScanError::Db(error.to_string()))?;
        let provided_json = serde_json::to_string(&provided).map_err(|error| ScanError::Db(error.to_string()))?;
        let enrichment_json = serde_json::to_string(&enrichment).map_err(|error| ScanError::Db(error.to_string()))?;
        let enabled_name_db = enabled_name.clone();
        let dir_state = dir_state_str(state);
        let run_id_for_db = run_id.clone();

        self.with_conn(move |conn| {
            let now = now_ms();
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO mod_file (instance_id, path, enabled_name, dir_state, size, mtime_ns, ctime_ns, inode,
                        sha1, sha256, sha512, murmur2, metadata_json, provided_json, enrichment_json,
                        is_bridge, parser_version, first_seen_ms, last_seen_ms, last_generation, missing_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?18, ?19, NULL)
                 ON CONFLICT(instance_id, path) DO UPDATE SET
                    enabled_name = excluded.enabled_name, dir_state = excluded.dir_state,
                    size = excluded.size, mtime_ns = excluded.mtime_ns, ctime_ns = excluded.ctime_ns, inode = excluded.inode,
                    sha1 = excluded.sha1, sha256 = excluded.sha256, sha512 = excluded.sha512, murmur2 = excluded.murmur2,
                    metadata_json = excluded.metadata_json, provided_json = excluded.provided_json,
                    enrichment_json = excluded.enrichment_json, is_bridge = excluded.is_bridge,
                    parser_version = excluded.parser_version, last_seen_ms = excluded.last_seen_ms,
                    last_generation = MAX(mod_file.last_generation, excluded.last_generation), missing_ms = NULL",
                params![
                    instance, file_for_db, enabled_name_db, dir_state,
                    stat.size as i64, stat.mtime_ns, stat.ctime_ns, stat.inode.map(|v| v as i64),
                    hashes.sha1, hashes.sha256, hashes.sha512, hashes.murmur2 as i64,
                    metadata_json, provided_json, enrichment_json,
                    is_bridge as i64, PARSER_VERSION, now, generation
                ],
            )?;
            tx.execute(
                "UPDATE mod_scan_run SET status = 'ok', finished_ms = ?2, counts_json = ?3 WHERE run_id = ?1",
                params![run_id_for_db, now, serde_json::to_string(&ScanCounts { total: 1, changed: 1, parsed: 1, parse_errors: parse_error as usize, enriched: enriched as usize, assets, ..ScanCounts::default() }).unwrap_or_else(|_| "{}".into())],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await?;

        Ok(summary)
    }

}
