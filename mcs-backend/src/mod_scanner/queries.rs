use super::*;

impl ModScanner {
    pub async fn list_files(&self, instance_id: &str) -> Result<Vec<CachedFile>, ScanError> {
        let id = instance_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT path, enabled_name, dir_state, size, mtime_ns, ctime_ns, inode,
                        sha1, sha256, sha512, murmur2, metadata_json, provided_json,
                        enrichment_json, is_bridge, parser_version, first_seen_ms,
                        last_seen_ms, last_generation, missing_ms
                 FROM mod_file WHERE instance_id = ?1 AND missing_ms IS NULL
                 ORDER BY path ASC",
            )?;
            let rows = stmt
                .query_map([&id], read_cached_file)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    /// Whether a completed scan run exists for this instance (used to tell a
    /// cold, never-scanned instance from a genuinely empty one).
    pub async fn has_completed_scan(&self, instance_id: &str) -> Result<bool, ScanError> {
        let id = instance_id.to_string();
        self.with_conn(move |conn| {
            let found: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM instance_scan_state WHERE instance_id = ?1 LIMIT 1",
                    [&id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(found.is_some())
        })
        .await
    }

    /// The newest recorded run (scan or refresh) for an instance.
    pub async fn last_run(&self, instance_id: &str) -> Result<Option<ScanRunView>, ScanError> {
        let id = instance_id.to_string();
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT run_id, mode, trigger, status, started_ms, finished_ms, counts_json, error, log_id
                 FROM mod_scan_run WHERE instance_id = ?1 ORDER BY started_ms DESC, run_id DESC LIMIT 1",
                [&id],
                read_run,
            )
            .optional()
            .map_err(ScanError::from)
        })
        .await
    }

    /// Full scan status (running + last run). `stale` is filled by the caller
    /// once it has the directory fingerprint.
    pub async fn status(&self, instance_id: &str) -> Result<ScanStatusView, ScanError> {
        let task = self.current_task(instance_id);
        let last = self.last_run(instance_id).await?;
        Ok(ScanStatusView {
            running: task.is_some(),
            task_id: task.as_ref().map(|task| task.task_id.clone()),
            scan_id: task.as_ref().map(|task| task.scan_id.clone()),
            last,
            stale: false,
            stale_reason: None,
        })
    }

    /// Cheap staleness check: enumerate the directory and compare stats to the
    /// cache. No jar is ever opened (the directory mtime alone is not trusted;
    /// every entry is stat'd, as required for in-place changes).
    pub async fn stale(&self, instance_id: &str, mods_dir: &Path) -> Result<StaleReport, ScanError> {
        let files = self.list_files(instance_id).await?;
        if files.iter().any(|file| file.parser_version != PARSER_VERSION) {
            return Ok(StaleReport { stale: true, reason: Some("模组元数据解析版本已更新".into()) });
        }
        let dir = mods_dir.to_path_buf();
        let cached: HashMap<String, (u64, i64, Option<i64>, Option<u64>)> = files
            .iter()
            .map(|file| {
                (
                    file.file.clone(),
                    (file.size, file.mtime_ns, file.ctime_ns, file.inode),
                )
            })
            .collect();
        tokio::task::spawn_blocking(move || {
            let entries = match enumerate_dir(&dir) {
                Ok(entries) => entries,
                Err(ScanError::Enumerate(_)) => {
                    return StaleReport {
                        stale: true,
                        reason: Some("无法读取 mods 目录".into()),
                    };
                }
                Err(error) => {
                    return StaleReport {
                        stale: true,
                        reason: Some(error.to_string()),
                    };
                }
            };
            let disk: HashMap<String, (u64, i64, Option<i64>, Option<u64>)> = entries
                .iter()
                .map(|entry| {
                    (
                        entry.file.clone(),
                        (
                            entry.stat.size,
                            entry.stat.mtime_ns,
                            entry.stat.ctime_ns,
                            entry.stat.inode,
                        ),
                    )
                })
                .collect();
            if disk.is_empty() && cached.is_empty() {
                return StaleReport::default();
            }
            for (file, stat) in &disk {
                match cached.get(file) {
                    None => {
                        return StaleReport {
                            stale: true,
                            reason: Some(format!("发现尚未扫描的文件 {file}")),
                        };
                    }
                    Some(cached_stat) if cached_stat != stat => {
                        return StaleReport {
                            stale: true,
                            reason: Some(format!("文件 {file} 已在磁盘上变化")),
                        };
                    }
                    _ => {}
                }
            }
            for file in cached.keys() {
                if !disk.contains_key(file) {
                    return StaleReport {
                        stale: true,
                        reason: Some(format!("缓存中的文件 {file} 已从磁盘移除")),
                    };
                }
            }
            StaleReport::default()
        })
        .await
        .map_err(|error| ScanError::Io(error.to_string()))
    }

    /// Serve one content-addressed local asset (`GET /api/mod-assets/:key`).
    pub async fn get_asset(&self, key: &str) -> Result<Option<(String, Vec<u8>)>, ScanError> {
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
            return Err(ScanError::Invalid("invalid asset key".into()));
        }
        let Some((mime, rel_path)) = self
            .with_conn({
                let key = key.to_string();
                move |conn| {
                    conn.query_row(
                        "SELECT mime, rel_path FROM mod_asset WHERE asset_key = ?1",
                        [&key],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                    )
                    .optional()
                    .map_err(ScanError::from)
                }
            })
            .await?
        else {
            return Ok(None);
        };
        let root = self.config.asset_root.clone();
        let limit = self.config.asset_max_bytes;
        let expected_key = key.to_string();
        let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, ScanError> {
            if Path::new(&rel_path).components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
                return Err(ScanError::Invalid("invalid asset path".into()));
            }
            let root = root.canonicalize().map_err(|error| ScanError::Io(error.to_string()))?;
            let path = root.join(rel_path);
            let resolved = path.canonicalize().map_err(|error| ScanError::Io(error.to_string()))?;
            if !resolved.starts_with(&root) { return Err(ScanError::Invalid("asset path escaped root".into())); }
            let meta = std::fs::symlink_metadata(&path).map_err(|error| ScanError::Io(error.to_string()))?;
            if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > limit {
                return Err(ScanError::Invalid("invalid asset file".into()));
            }
            let bytes = std::fs::read(path).map_err(|error| ScanError::Io(error.to_string()))?;
            if hash_bytes(&bytes).sha256 != expected_key { return Err(ScanError::Invalid("asset digest mismatch".into())); }
            Ok(bytes)
        }).await.map_err(|error| ScanError::Io(error.to_string()))??;
        if crate::mod_enrichment::sniff_image_mime(&bytes) != Some(mime.as_str()) {
            return Err(ScanError::Invalid("invalid asset image".into()));
        }
        Ok(Some((mime, bytes)))
    }

    // -- mutations used by the write handlers -------------------------------

    /// Reflect a rename (enable/disable suffix change) immediately, so a UI
    /// refresh after a write is correct without waiting for a scan. Returns
    /// `false` when the cache had no row (caller should enqueue a scan).
    pub(crate) async fn note_rename(
        &self,
        instance_id: &str,
        from_file: &str,
        to_file: &str,
        state: FileState,
    ) -> Result<bool, ScanError> {
        let instance = instance_id.to_string();
        let from = from_file.to_string();
        let to = to_file.to_string();
        let dir_state = dir_state_str(state).to_string();
        let enabled_name = split_state(&to)
            .map(|(name, _)| name)
            .unwrap_or_else(|| to.clone());
        self.with_conn(move |conn| {
            // Guard against clobbering a row that already owns the target path.
            let target: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM mod_file WHERE instance_id = ?1 AND path = ?2",
                    params![instance, to],
                    |row| row.get(0),
                )
                .optional()?;
            if target.is_some() {
                conn.execute(
                    "DELETE FROM mod_file WHERE instance_id = ?1 AND path = ?2",
                    params![instance, from],
                )?;
                return Ok(true);
            }
            let changed = conn.execute(
                "UPDATE mod_file SET path = ?3, enabled_name = ?4, dir_state = ?5, missing_ms = NULL
                 WHERE instance_id = ?1 AND path = ?2",
                params![instance, from, to, enabled_name, dir_state],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// Reflect a rename and refresh the on-disk stat columns so `stale()` stays
    /// `false` after a toggle.
    pub(crate) async fn note_rename_with_dir(
        &self,
        instance_id: &str,
        mods_dir: &Path,
        from_file: &str,
        to_file: &str,
        state: FileState,
    ) -> Result<bool, ScanError> {
        let renamed = self
            .note_rename(instance_id, from_file, to_file, state)
            .await?;
        if !renamed {
            return Ok(false);
        }
        let target_path = mods_dir.join(to_file);
        if let Ok(stat) = read_stat(&target_path) {
            let instance = instance_id.to_string();
            let to = to_file.to_string();
            let _ = self
                .with_conn(move |conn| {
                    conn.execute(
                        "UPDATE mod_file SET size = ?3, mtime_ns = ?4, ctime_ns = ?5, inode = ?6
                         WHERE instance_id = ?1 AND path = ?2",
                        params![
                            instance,
                            to,
                            stat.size as i64,
                            stat.mtime_ns,
                            stat.ctime_ns,
                            stat.inode.map(|v| v as i64)
                        ],
                    )?;
                    Ok(())
                })
                .await;
        }
        Ok(true)
    }

    /// Remove a cache row after a real deletion. Returns `false` when absent.
    pub async fn note_delete(&self, instance_id: &str, file: &str) -> Result<bool, ScanError> {
        let instance = instance_id.to_string();
        let file = file.to_string();
        self.with_conn(move |conn| {
            let changed = conn.execute(
                "DELETE FROM mod_file WHERE instance_id = ?1 AND path = ?2",
                params![instance, file],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// Mark any row still marked `running` as interrupted (process restart).
    /// Called once at startup.
    pub async fn recover_interrupted(&self) -> Result<usize, ScanError> {
        let now = now_ms();
        self.with_conn(move |conn| {
            let changed = conn.execute(
                "UPDATE mod_scan_run SET status = 'interrupted', finished_ms = ?1,
                        error = COALESCE(error, '扫描进程被中断')
                 WHERE status = 'running'",
                params![now],
            )?;
            Ok(changed)
        })
        .await
    }

    // -- internals ----------------------------------------------------------

    pub(super) async fn with_conn<T, F>(&self, f: F) -> Result<T, ScanError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, ScanError> + Send + 'static,
    {
        self.ensure_available()?;
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = conn.lock().map_err(|_| ScanError::Db("缓存连接锁中毒".into()))?;
            f(&mut guard)
        })
        .await
        .map_err(|error| ScanError::Db(error.to_string()))?
    }

    pub(super) async fn insert_run(&self, req: &ScanRequest, run_id: &str, started_ms: u64, log_id: &str) -> Result<(), ScanError> {
        let instance = req.instance_id.clone();
        let run_id = run_id.to_string();
        let mode = req.mode.as_str().to_string();
        let trigger = req.trigger.as_str().to_string();
        let log_id = log_id.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT OR IGNORE INTO mod_scan_run (run_id, instance_id, mode, trigger, status, started_ms, finished_ms, counts_json, error, log_id, parser_version)
                 VALUES (?1, ?2, ?3, ?4, 'running', ?5, NULL, '{}', NULL, ?6, ?7)",
                params![run_id, instance, mode, trigger, started_ms, log_id, PARSER_VERSION],
            )?;
            Ok(())
        })
        .await
    }

    pub(super) async fn finish_run(
        &self,
        run_id: &str,
        status: &str,
        finished_ms: u64,
        error: Option<String>,
    ) -> Result<(), ScanError> {
        let run_id = run_id.to_string();
        let status = status.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "UPDATE mod_scan_run SET status = ?2, finished_ms = ?3, error = ?4 WHERE run_id = ?1",
                params![run_id, status, finished_ms, error],
            )?;
            Ok(())
        })
        .await
    }

    pub(super) async fn store_asset(
        &self,
        bytes: Vec<u8>,
        mime: String,
        source_url: Option<String>,
    ) -> Result<String, ScanError> {
        if bytes.is_empty() || bytes.len() as u64 > self.config.asset_max_bytes {
            return Err(ScanError::Invalid("图标资源大小超出限制".into()));
        }
        if crate::mod_enrichment::sniff_image_mime(&bytes) != Some(mime.as_str()) {
            return Err(ScanError::Invalid("图标格式无效；只接受 PNG/JPEG/GIF/WebP".into()));
        }
        let hashes = hash_bytes(&bytes);
        let key = hashes.sha256.clone();
        let ext = mime_extension(&mime);
        let rel_path = format!("{}/{}{}", &key[..2], key, ext);
        let root = self.config.asset_root.clone();
        let rel_for_write = rel_path.clone();
        let bytes_for_write = bytes.clone();
        tokio::task::spawn_blocking(move || -> Result<(), ScanError> {
            let target = root.join(&rel_for_write);
            if target.exists() {
                return Ok(());
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|error| ScanError::Io(error.to_string()))?;
            }
            let tmp = target.with_extension(format!("tmp{}", std::process::id()));
            std::fs::write(&tmp, &bytes_for_write).map_err(|error| ScanError::Io(error.to_string()))?;
            std::fs::rename(&tmp, &target).map_err(|error| ScanError::Io(error.to_string()))?;
            Ok(())
        })
        .await
        .map_err(|error| ScanError::Io(error.to_string()))??;
        let key_for_db = key.clone();
        let rel_for_db = rel_path.clone();
        let mime_for_db = mime.clone();
        let size = bytes.len() as u64;
        let now = now_ms();
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO mod_asset (asset_key, content_sha256, mime, rel_path, size, source_url, fetched_ms, fail_count, last_error)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, NULL)
                 ON CONFLICT(asset_key) DO UPDATE SET mime = excluded.mime, rel_path = excluded.rel_path, size = excluded.size",
                params![key_for_db, key_for_db, mime_for_db, rel_for_db, size as i64, source_url, now],
            )?;
            Ok(())
        })
        .await?;
        Ok(key)
    }

    pub(super) fn ensure_available(&self) -> Result<(), ScanError> {
        match &self.startup_error { Some(error) => Err(ScanError::Db(error.clone())), None => Ok(()) }
    }


    pub(super) async fn next_generation(&self, instance_id: &str) -> Result<i64, ScanError> {
        let id = instance_id.to_string();
        self.with_conn(move |conn| {
            let current: Option<i64> = conn
                .query_row(
                    "SELECT generation FROM instance_scan_state WHERE instance_id = ?1",
                    [&id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(current.unwrap_or(0) + 1)
        })
        .await
    }

    /// Build the durable event for a finished scan/refresh and record it through
    /// the journal. Errors are propagated: an audit write failure must never be
    /// silently swallowed.
    pub(super) async fn emit_event(&self, req: &ScanRequest, summary: &ScanSummary) -> Result<(), ScanError> {
        let kind = if summary.trigger == "refresh" { "mod_refresh" } else { "mod_scan" };
        let verb = if summary.status == "ok" { "完成" } else { "失败" };
        let scan_id = summary.run_id.clone();
        let message = format!(
            "模组扫描{verb}（{}）：新增 {}，更新 {}，移动 {}，缺失 {}",
            summary.mode, summary.counts.new, summary.counts.changed, summary.counts.moved, summary.counts.missing
        );
        let details = serde_json::json!({
            "scan_id": scan_id,
            "log_kind": "scan",
            "mode": summary.mode,
            "trigger": summary.trigger,
            "status": summary.status,
            "started_ms": summary.started_ms,
            "finished_ms": summary.finished_ms,
            "counts": summary.counts,
            "error": summary.error,
        });
        self.journal
            .record(ScanEvent {
                instance_id: req.instance_id.clone(),
                kind: kind.into(),
                message,
                log_id: Some(scan_id),
                details,
            })
            .await
            .map_err(ScanError::Db)
    }

    pub(super) async fn begin_log(&self, req: &ScanRequest, log_id: &str) -> Result<(), ScanError> {
        let header = format!(
            "MCS 模组扫描日志\n实例: {}\n扫描 id: {}\n",
            req.instance_id, log_id
        );
        self.journal
            .begin_log(&req.instance_id, log_id, &header)
            .await
            .map_err(ScanError::Db)
    }

    /// Finish the per-scan log (terminal record). Best-effort at the call sites
    /// that are already returning a failure, but the error is surfaced when this
    /// is the only operation.
    pub(super) async fn finish_log(
        &self,
        req: &ScanRequest,
        log_id: &str,
        lines: &[String],
    ) -> Result<(), ScanError> {
        self.journal
            .finish_log(&req.instance_id, log_id, lines)
            .await
            .map_err(ScanError::Db)
    }
}
