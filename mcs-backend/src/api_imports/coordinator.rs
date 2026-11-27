use super::*;

pub(super) struct Coordinator {
    pub(super) app: Arc<Application>,
    pub(super) root: PathBuf,
    pub(super) jobs: Mutex<HashMap<String, Record>>,
    /// Per-owner live-update fan-out. Each connected stream subscribes to its
    /// actor's sender, so an event for one actor is never delivered to another
    /// actor's receiver. Bounded; lagged subscribers get a fresh snapshot.
    pub(super) broadcasts: Mutex<HashMap<String, broadcast::Sender<Value>>>,
    pub(super) install_gate: Arc<Semaphore>,
    pub(super) analysis_gate: Arc<Semaphore>,
    pub(super) http: reqwest::Client,
    /// Mojang version-manifest endpoint. Injectable so offline tests never call
    /// the network; production uses the real launcher metadata endpoint.
    pub(super) fetcher: Arc<dyn ArtifactFetcher>,
    pub(super) config_store: Arc<dyn ConfigStore>,
    pub(super) jvm_store: Arc<dyn JvmStore>,
    pub(super) jvm_probe: Arc<dyn JvmProbe>,
    pub(super) jvm_release: Arc<dyn JvmReleaseProvider>,
    pub(super) jvm_downloader: Arc<dyn JvmDownloader>,
    pub(super) runtimes_root: PathBuf,
}

impl Coordinator {
    pub(super) async fn manifest_url(&self) -> String {
        crate::fetcher::sources::MOJANG.read(Some(self.config_store.as_ref())).await
    }
    pub(super) fn dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }
    /// Fan an already-built client frame out to every stream of `owner`. Only
    /// owners with a live sender are touched; the send itself never blocks.
    pub(super) fn publish(&self, owner: &str, event: Value) {
        let sender = self
            .broadcasts
            .lock()
            .ok()
            .and_then(|broadcasts| broadcasts.get(owner).cloned());
        if let Some(sender) = sender {
            let _ = sender.send(event);
        }
    }
    /// Announce swept/evicted jobs to their owners' streams.
    pub(super) fn publish_removed(&self, removed: Vec<(String, String)>) {
        for (id, owner) in removed {
            self.publish(&owner, json!({"type": "removed", "id": id}));
        }
    }
    /// Subscribe to `owner`'s live updates. Dead senders are pruned so the
    /// registry cannot grow without bound as actors come and go.
    pub(super) fn subscribe(&self, owner: &str) -> broadcast::Receiver<Value> {
        let mut broadcasts = self.broadcasts.lock().expect("task broadcast registry");
        broadcasts.retain(|_, sender| sender.receiver_count() > 0);
        broadcasts
            .entry(owner.to_string())
            .or_insert_with(|| broadcast::channel(BROADCAST_CAPACITY).0)
            .subscribe()
    }
    /// Sweep, then project the actor's jobs plus global system metadata sync tasks
    /// into the task-list shape (newest first, with `kind` and `created`).
    /// Another actor's private import/installation jobs are never included.
    pub(super) fn actor_snapshot(&self, owner: &str) -> Result<Vec<Value>, String> {
        let (mut tasks, removed) = {
            let mut jobs = self.jobs.lock().map_err(|_| "Job lock unavailable".to_string())?;
            let removed = sweep(&mut jobs, &self.root);
            (task_snapshots(&jobs, owner), removed)
        };
        self.publish_removed(removed);
        tasks.extend(
            self.app
                .server_metadata_tasks()
                .snapshot_tasks()
                .into_iter()
                .map(enrich_metadata_task),
        );
        tasks.extend(self.app.system_tasks().snapshot_tasks());
        tasks.sort_by(|left, right| {
            let l_ts = left.get("created").and_then(Value::as_u64).unwrap_or(0);
            let r_ts = right.get("created").and_then(Value::as_u64).unwrap_or(0);
            r_ts.cmp(&l_ts).then_with(|| {
                right
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .cmp(left.get("id").and_then(Value::as_str).unwrap_or(""))
            })
        });
        Ok(tasks)
    }
    pub(super) fn persist(&self, id: &str, record: &Record) -> Result<(), String> {
        let dir = self.dir(id);
        std::fs::create_dir_all(&dir).map_err(|_| "Cannot create the job directory")?;
        let bytes = serde_json::to_vec(record).map_err(|_| "Cannot serialize the job")?;
        let temp = dir.join("job.json.tmp");
        {
            let mut file = File::create(&temp).map_err(|_| "Cannot persist the job")?;
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| "Cannot persist the job")?;
        }
        std::fs::rename(&temp, dir.join("job.json")).map_err(|_| "Cannot commit the job")?;
        if let Ok(handle) = File::open(&dir) {
            let _ = handle.sync_all();
        }
        Ok(())
    }
    pub(super) fn mutate(&self, id: &str, update: impl FnOnce(&mut Record)) -> Result<(), String> {
        let (owner, event) = {
            let mut jobs = self.jobs.lock().map_err(|_| "Job lock unavailable")?;
            let record = jobs.get_mut(id).ok_or("Job not found")?;
            update(record);
            self.persist(id, record)?;
            (record.owner.clone(), json!({"type": "task", "task": task_snapshot(record)}))
        };
        // The jobs mutex is released before the (non-blocking) broadcast so no
        // socket work ever happens while the map is locked.
        self.publish(&owner, event);
        Ok(())
    }
    pub(super) fn log(&self, id: &str, stage: &str, progress: f64, message: &str) -> Result<(), String> {
        self.mutate(id, |record| {
            if record.snapshot.get("status").and_then(Value::as_str) != Some("running") {
                return;
            }
            // A semantic line that moves to a new stage retires the previous
            // stage's byte/entry detail so the UI never shows a stale counter.
            if record.snapshot.get("stage").and_then(Value::as_str) != Some(stage) {
                if let Some(map) = record.snapshot.as_object_mut() {
                    map.remove("progress_detail");
                }
            }
            record.snapshot["stage"] = json!(stage);
            record.snapshot["progress"] = json!(progress);
            push_log(record, stage, "info", message);
        })
    }
    /// Stream structured progress (`{current, total, unit, label}`) into the
    /// snapshot without appending a log line. `progress` stays the 0..100 bar
    /// value. The extraction/download workers call this at a throttled cadence
    /// so a fast job never floods the socket with per-entry or per-chunk frames.
    pub(super) fn progress_detail(&self, id: &str, stage: &str, progress: f64, detail: Value) -> Result<(), String> {
        self.mutate(id, |record| {
            if record.snapshot.get("status").and_then(Value::as_str) != Some("running") {
                return;
            }
            record.snapshot["stage"] = json!(stage);
            record.snapshot["progress"] = json!(progress);
            record.snapshot["progress_detail"] = detail;
        })
    }
    pub(super) fn cancelled(&self, id: &str) -> bool {
        self.jobs
            .lock()
            .ok()
            .and_then(|jobs| {
                jobs.get(id)
                    .map(|record| record.snapshot.get("status").and_then(Value::as_str) == Some("cancelled"))
            })
            .unwrap_or(true)
    }
    pub(super) fn finish(&self, id: &str, result: Result<Value, String>) {
        let update = self.mutate(id, |record| {
            record.worker_active = false;
            if let Some(map) = record.snapshot.as_object_mut() {
                map.remove("progress_detail");
            }
            if record.snapshot.get("status").and_then(Value::as_str) == Some("cancelled") {
                return;
            }
            if record.snapshot.get("status").and_then(Value::as_str) == Some("blocked") {
                return;
            }
            match &result {
                Ok(value) => {
                    record.snapshot["status"] = json!("succeeded");
                    record.snapshot["stage"] = json!("complete");
                    record.snapshot["progress"] = json!(100);
                    record.snapshot["result"] = value.clone();
                }
                Err(error) => {
                    record.snapshot["status"] = json!("failed");
                    record.snapshot["error"] = json!(truncate(error, 3000));
                }
            }
        });
        if let Err(error) = update {
            tracing::error!(%error, "Cannot persist import completion");
        }
        if self.cancelled(id) {
            cleanup_artifacts(&self.dir(id));
        }
    }
    /// Complete installation durably before starting independent optional work.
    pub(super) async fn finish_pack_install(self: &Arc<Self>, id: &str, request: &InstallInput, result: Result<Value, String>) {
        self.finish(id, result);
        let succeeded = self.jobs.lock().ok().and_then(|jobs| jobs.get(id).map(|record| record.snapshot["status"] == "succeeded")).unwrap_or(false);
        if !request.sync_mod_info || !succeeded { return; }
        let follow_up = self.app.request_mod_operation(&request.instance_id, crate::mod_operations::Kind::Sync, "install").await;
        let _ = self.mutate(id, |record| {
            match &follow_up {
                Ok(task) => record.snapshot["mod_info_sync"] = json!({"operation_id":task.id,"instance_id":request.instance_id}),
                Err(error) => record.snapshot["mod_info_sync_error"] = json!(format!("安装已完成，模组信息同步未能启动：{error}")),
            }
        });
    }
    pub(super) fn create(&self, owner: String, kind: &str, extra: Value) -> ApiResult<Value> {
        let mut jobs = self.jobs.lock().map_err(unavailable)?;
        let mut removed = sweep(&mut jobs, &self.root);
        removed.extend(evict_for_capacity(&mut jobs, &self.root));
        self.publish_removed(removed);
        if jobs.len() >= MAX_JOBS {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "Job retention limit reached; delete completed jobs or retry after expiry".into(),
            ));
        }
        if jobs
            .values()
            .filter(|record| record.owner == owner && record.active())
            .count()
            >= MAX_ACTIVE_PER_OWNER
        {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "Too many active jobs".into()));
        }
        let id = random_id().map_err(unavailable)?;
        let dir = self.dir(&id);
        // Never reuse or write through a pre-planted path: the job directory must
        // be a fresh real directory, not a symlink or an existing collision.
        match std::fs::symlink_metadata(&dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => return Err(unavailable("Job identifier collision")),
            Err(error) => return Err(unavailable(error)),
        }
        private_dir(&dir).map_err(unavailable)?;
        let mut snapshot = json!({"id": id, "status": "running", "stage": "queued", "progress": 0, "logs": []});
        if let Value::Object(extra) = extra {
            for (key, value) in extra {
                snapshot[key] = value;
            }
        }
        let record = Record {
            owner,
            kind: kind.into(),
            created: epoch(),
            next_seq: 1,
            snapshot: snapshot.clone(),
            origin: None,
            in_use: false,
            worker_active: true,
        };
        self.persist(&id, &record).map_err(unavailable)?;
        let event = json!({"type": "task", "task": task_snapshot(&record)});
        let event_owner = record.owner.clone();
        jobs.insert(id, record);
        drop(jobs);
        self.publish(&event_owner, event);
        Ok(snapshot)
    }
    pub(super) fn owned(&self, id: &str, owner: &str, kind: &str) -> ApiResult<Record> {
        let mut jobs = self.jobs.lock().map_err(unavailable)?;
        let removed = sweep(&mut jobs, &self.root);
        let record = jobs
            .get(id)
            .filter(|record| record.owner == owner && record.kind == kind)
            .cloned()
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Job not found".into()));
        drop(jobs);
        self.publish_removed(removed);
        record
    }
    /// Total bytes of retained archives, used to enforce the global disk quota.
    pub(super) fn retained_archive_bytes(&self) -> u64 {
        let Ok(jobs) = self.jobs.lock() else {
            return u64::MAX;
        };
        manual::retained_bytes(&jobs, &self.root)
    }
    /// Remaining archive budget for a new job; `None` when the quota is exhausted.
    pub(super) async fn archive_budget(&self) -> Option<u64> {
        let limits = crate::installer::file_limits::FileLimits::from_store(self.config_store.as_ref()).await;
        let retained = self.retained_archive_bytes();
        limits.retained.checked_sub(retained).map(|v| v.min(limits.archive)).filter(|budget| *budget > 0)
    }
}

/// Removes a partially written archive and fails the job if the upload future is
/// dropped (client disconnect) before analysis is scheduled.
pub(super) struct UploadGuard {
    pub(super) state: Arc<Coordinator>,
    pub(super) id: String,
    pub(super) armed: bool,
}
impl UploadGuard {
    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}
impl Drop for UploadGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let _ = std::fs::remove_file(self.state.dir(&self.id).join("archive.zip"));
        let _ = self.state.mutate(&self.id, |record| {
            if record.snapshot.get("status").and_then(Value::as_str) == Some("running") {
                record.snapshot["status"] = json!("failed");
                record.snapshot["error"] = json!("Upload interrupted before completion");
            }
        });
    }
}

pub(super) fn cleanup_artifacts(dir: &FsPath) {
    let _ = std::fs::remove_file(dir.join("archive.zip"));
    let _ = std::fs::remove_dir_all(dir.join("inspection"));
}

pub(super) fn private_dir(path: &FsPath) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub(super) fn import_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(std::time::Duration::from_secs(30))
        .read_timeout(std::time::Duration::from_secs(120))
        .user_agent(USER_AGENT)
        .build()
        .expect("import HTTP client")
}


pub(super) fn load_jobs(root: &FsPath) -> HashMap<String, Record> {
    let mut jobs = HashMap::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return jobs;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(file_type) = entry.file_type() else { continue };
        if file_type.is_symlink()
            || !file_type.is_dir()
            || name.len() != 40
            || !name.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            continue;
        }
        let Ok(bytes) = std::fs::read(entry.path().join("job.json")) else {
            continue;
        };
        if bytes.len() > 4 * 1024 * 1024 {
            continue;
        }
        let Ok(mut record) = serde_json::from_slice::<Record>(&bytes) else {
            continue;
        };
        if record.snapshot.get("status").and_then(Value::as_str) == Some("running") {
            record.snapshot["status"] = json!("failed");
            record.snapshot["error"] = json!("Service restarted before the job completed");
        }
        record.in_use = false;
        if record.snapshot["modrinth_sync"]["running"] == true {
            record.snapshot["modrinth_sync"]["running"] = json!(false);
            if let Some(attempt) = record.snapshot["modrinth_sync_history"].as_array_mut().and_then(|rows| rows.last_mut()) { attempt["status"] = json!("interrupted"); attempt["finished_ms"] = json!(epoch() * 1000); }
            push_log(&mut record, "modrinth_sync", "warn", "服务重启，同步已中断；已保存文件仍保留，可重新点击同步。");
        }
        // No worker survives a restart: any job is idle until a new task owns it.
        record.worker_active = false;
        jobs.insert(name, record);
    }
    let pinned: Vec<String> = jobs.values()
        .filter(|r| r.snapshot["status"] == "blocked")
        .filter_map(|r| r.snapshot["import_id"].as_str().map(str::to_owned)).collect();
    for id in pinned { if let Some(record) = jobs.get_mut(&id) { record.in_use = true; } }
    jobs
}
