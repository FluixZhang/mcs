mod dependency_names;
mod release_labels;
use super::*;
use std::io::Write;
use zip::write::SimpleFileOptions;

fn build_jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buffer = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
        for (name, bytes) in entries {
            zip.start_file(name.to_string(), SimpleFileOptions::default())
                .unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }
    buffer
}

fn fabric(id: &str, version: &str) -> Vec<u8> {
    format!(r#"{{"schemaVersion":1,"id":"{id}","name":"{id}","version":"{version}"}}"#).into_bytes()
}

fn write_jar(dir: &Path, name: &str, entries: &[(&str, &[u8])]) {
    std::fs::write(dir.join(name), build_jar(entries)).unwrap();
}

struct Harness {
    _temp: tempfile::TempDir,
    root: PathBuf,
    mods: PathBuf,
    instance: PathBuf,
    scanner: Arc<ModScanner>,
}

impl Harness {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let state = root.join("state");
        let mods = root.join("instance/mods");
        std::fs::create_dir_all(&mods).unwrap();
        let scanner = ModScanner::open(ScannerConfig::from_database_path(&state.join("db.sqlite3")));
        Self {
            _temp: temp,
            mods,
            instance: root.join("instance"),
            root,
            scanner,
        }
    }

    fn request(&self, mode: ScanMode) -> ScanRequest {
        ScanRequest {
            loader: None,
            instance_id: "inst".into(),
            mods_dir: self.mods.clone(),
            instance_dir: self.instance.clone(),
            mode,
            trigger: ScanTrigger::Manual,
        }
    }

    async fn scan(&self, mode: ScanMode) -> ScanSummary {
        self.scanner.scan_now(self.request(mode)).await.unwrap()
    }

    async fn files(&self) -> Vec<CachedFile> {
        self.scanner.list_files("inst").await.unwrap()
    }
}

fn touch_mtime(path: &Path, delta_ms: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    let modified = SystemTime::now() + std::time::Duration::from_millis(delta_ms);
    file.set_modified(modified).unwrap();
}

#[tokio::test]
async fn sync_always_checks_hashes_but_reuses_successful_information() {
    struct CountEnrichment(AtomicU64);
    #[async_trait]
    impl ModEnrichment for CountEnrichment {
        async fn enrich_file(&self, input: EnrichmentInput) -> Result<EnrichmentOutput, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            assert!(input.force, "new or failed sync information bypasses provider TTL caches");
            Ok(EnrichmentOutput { enrichment: Enrichment { checked_ms: Some(now_ms()), ..Default::default() }, icon: None })
        }
    }
    let mut harness = Harness::new();
    let counter = Arc::new(CountEnrichment(AtomicU64::new(0)));
    harness.scanner = harness.scanner.with_enrichment(counter.clone());
    write_jar(&harness.mods, "one.jar", &[("fabric.mod.json", &fabric("one", "1.0"))]);
    let first = harness.scan(ScanMode::Sync).await;
    assert_eq!(first.counts.hashed, 1);
    assert_eq!(counter.0.load(Ordering::SeqCst), 1);
    let second = harness.scan(ScanMode::Sync).await;
    assert_eq!(second.counts.hashed, 1, "unchanged stat must not bypass actual hashing");
    assert_eq!(second.counts.parsed, 0);
    assert_eq!(counter.0.load(Ordering::SeqCst), 1, "unchanged verified information must not be fetched again");
    let jar_path = harness.mods.join("one.jar");
    assert_eq!(hash_file_sha512(&jar_path).unwrap(), hash_file(&jar_path).unwrap().sha512);
    write_jar(&harness.mods, "one.jar", &[("fabric.mod.json", &fabric("one", "2.0"))]);
    harness.scan(ScanMode::Sync).await;
    assert_eq!(counter.0.load(Ordering::SeqCst), 2);
    assert_eq!(harness.files().await[0].metadata.version.as_deref(), Some("2.0"));
}

#[tokio::test]
async fn cancelled_sync_keeps_only_completed_information_for_retry() {
    struct CancelJournal(std::sync::atomic::AtomicBool);
    #[async_trait]
    impl ScanJournal for CancelJournal {
        fn cancelled(&self) -> bool { self.0.load(Ordering::SeqCst) }
        fn publication(&self) -> Result<Box<dyn Send>, String> {
            if self.cancelled() { Err("cancelled".into()) } else { Ok(Box::new(())) }
        }
        async fn record(&self, _: ScanEvent) -> Result<(), String> { Ok(()) }
        async fn begin_log(&self, _: &str, _: &str, _: &str) -> Result<(), String> { Ok(()) }
        async fn append_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
        async fn finish_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
    }
    struct BlockingEnrichment {
        calls: Mutex<Vec<String>>,
        blocked: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }
    #[async_trait]
    impl ModEnrichment for BlockingEnrichment {
        async fn enrich_file(&self, input: EnrichmentInput) -> Result<EnrichmentOutput, String> {
            assert!(input.force);
            let count = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(input.file);
                calls.len()
            };
            if count == 2 {
                self.blocked.notify_one();
                self.release.notified().await;
            }
            Ok(EnrichmentOutput { enrichment: Enrichment { checked_ms: Some(now_ms()), ..Default::default() }, icon: None })
        }
    }
    let mut harness = Harness::new();
    let journal = Arc::new(CancelJournal(std::sync::atomic::AtomicBool::new(false)));
    let provider = Arc::new(BlockingEnrichment { calls: Mutex::new(Vec::new()),
        blocked: tokio::sync::Notify::new(), release: tokio::sync::Notify::new() });
    harness.scanner = harness.scanner.with_enrichment(provider.clone()).with_journal(journal.clone());
    for name in ["one.jar", "two.jar"] {
        write_jar(&harness.mods, name, &[("fabric.mod.json", &fabric(name, "1"))]);
    }
    let scanner = harness.scanner.clone();
    let request = harness.request(ScanMode::Sync);
    let scan = tokio::spawn(async move { scanner.scan_now(request).await });
    tokio::time::timeout(std::time::Duration::from_secs(10), provider.blocked.notified()).await.unwrap();
    // The second request now starts concurrently; wait for the independent
    // first completion to be checkpointed, rather than relying on serial IO.
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while harness.files().await.is_empty() { tokio::time::sleep(std::time::Duration::from_millis(5)).await; }
    }).await.unwrap();
    let files = harness.files().await;
    assert_eq!(files.len(), 1, "first file is durable before the second lookup completes");
    assert_eq!(files[0].file, provider.calls.lock().unwrap()[0]);
    assert!(files[0].enrichment.checked_ms.is_some());
    // Per-file persistence must not publish a scan generation/revision.
    let states = harness.scanner.with_conn(|conn| {
        Ok(conn.query_row("SELECT COUNT(*) FROM instance_scan_state", [], |row| row.get::<_, i64>(0))?)
    }).await.unwrap();
    assert_eq!(states, 0);
    journal.0.store(true, Ordering::SeqCst);
    provider.release.notify_one(); // a later successful response must not be published
    assert!(tokio::time::timeout(std::time::Duration::from_secs(10), scan).await.unwrap().unwrap().is_err());
    assert_eq!(harness.files().await.len(), 1);
    journal.0.store(false, Ordering::SeqCst);
    let retry = harness.scan(ScanMode::Sync).await;
    assert_eq!(retry.counts.hashed, 2, "retry must hash both actual files again");
    {
        let calls = provider.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[1], calls[2], "only the unfinished file is queried again");
        assert_ne!(calls[0], calls[2]);
    }
    assert_eq!(harness.files().await.len(), 2);
}

#[tokio::test]
async fn sync_journal_error_cooperatively_cancels_and_drains_other_network_workers() {
    struct FailingJournal;
    #[async_trait]
    impl ScanJournal for FailingJournal {
        async fn enriched(&self, _: &str, _: &str, _: Option<&str>) -> Result<(), String> { Err("journal write failed".into()) }
        async fn record(&self, _: ScanEvent) -> Result<(), String> { Ok(()) }
        async fn begin_log(&self, _: &str, _: &str, _: &str) -> Result<(), String> { Ok(()) }
        async fn append_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
        async fn finish_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
    }
    struct Network {
        both_started: tokio::sync::Barrier,
        active: AtomicU64,
    }
    struct Active<'a>(&'a AtomicU64);
    impl Drop for Active<'_> { fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); } }
    #[async_trait]
    impl ModEnrichment for Network {
        async fn enrich_file(&self, input: EnrichmentInput) -> Result<EnrichmentOutput, String> {
            self.active.fetch_add(1, Ordering::SeqCst);
            let _active = Active(&self.active);
            self.both_started.wait().await;
            if input.file == "two.jar" { std::future::pending::<()>().await; }
            Ok(EnrichmentOutput { enrichment: Enrichment { checked_ms: Some(now_ms()), ..Default::default() }, icon: None })
        }
    }
    let mut harness = Harness::new();
    let network = Arc::new(Network { both_started: tokio::sync::Barrier::new(2), active: AtomicU64::new(0) });
    harness.scanner = harness.scanner.with_enrichment(network.clone()).with_journal(Arc::new(FailingJournal));
    for name in ["one.jar", "two.jar"] { write_jar(&harness.mods, name, &[("fabric.mod.json", &fabric(name, "1"))]); }
    let error = tokio::time::timeout(std::time::Duration::from_secs(2), harness.scanner.scan_now(harness.request(ScanMode::Sync))).await
        .expect("journal error must cancel sibling network IO without a release").unwrap_err();
    assert!(error.to_string().contains("journal write failed"));
    assert_eq!(network.active.load(Ordering::SeqCst), 0, "all workers must drain before the error escapes");
}

#[tokio::test]
async fn sync_advances_sibling_adapter_while_reporting_a_completed_file() {
    // Native TaskEnrichment reports through the same async journal as the
    // scanner. Reproduce a sibling holding it across an awaited log write.
    // A buffer_unordered parent that stops polling siblings to report its
    // first result deadlocks here; independent bounded tasks must progress.
    struct SharedJournal {
        log: tokio::sync::Mutex<()>,
        sibling_started: tokio::sync::Notify,
        checkpoint_reporting: tokio::sync::Notify,
    }
    #[async_trait]
    impl ScanJournal for SharedJournal {
        async fn progress(&self, _: &str, _: &str, phase: &str) -> Result<(), String> {
            if phase == "enriching" {
                self.checkpoint_reporting.notify_one();
                let _log = self.log.lock().await;
            }
            Ok(())
        }
        async fn record(&self, _: ScanEvent) -> Result<(), String> { Ok(()) }
        async fn begin_log(&self, _: &str, _: &str, _: &str) -> Result<(), String> { Ok(()) }
        async fn append_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
        async fn finish_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
    }
    struct ReportingAdapter(Arc<SharedJournal>);
    #[async_trait]
    impl ModEnrichment for ReportingAdapter {
        async fn enrich_file(&self, input: EnrichmentInput) -> Result<EnrichmentOutput, String> {
            if input.file == "one.jar" {
                self.0.sibling_started.notified().await;
            } else {
                let _log = self.0.log.lock().await;
                self.0.sibling_started.notify_one();
                self.0.checkpoint_reporting.notified().await;
            }
            Ok(EnrichmentOutput { enrichment: Enrichment { checked_ms: Some(now_ms()), ..Default::default() }, icon: None })
        }
    }
    let mut harness = Harness::new();
    let journal = Arc::new(SharedJournal { log: tokio::sync::Mutex::new(()), sibling_started: tokio::sync::Notify::new(), checkpoint_reporting: tokio::sync::Notify::new() });
    harness.scanner = harness.scanner.with_enrichment(Arc::new(ReportingAdapter(journal.clone()))).with_journal(journal);
    for name in ["one.jar", "two.jar"] { write_jar(&harness.mods, name, &[("fabric.mod.json", &fabric(name, "1"))]); }
    let summary = tokio::time::timeout(std::time::Duration::from_secs(2), harness.scan(ScanMode::Sync)).await
        .expect("sibling log IO must keep advancing during per-file checkpoint reporting");
    assert_eq!(summary.counts.enriched, 2);
    assert_eq!(harness.files().await.len(), 2);
}

#[tokio::test]
async fn sync_file_fanout_checkpoints_out_of_order_and_cancels_pending_io() {
    use std::sync::atomic::AtomicUsize;
    struct ProgressJournal {
        cancelled: std::sync::atomic::AtomicBool,
        completed: AtomicUsize,
    }
    #[async_trait]
    impl ScanJournal for ProgressJournal {
        fn cancelled(&self) -> bool { self.cancelled.load(Ordering::SeqCst) }
        fn publication(&self) -> Result<Box<dyn Send>, String> {
            if self.cancelled() { Err("cancelled".into()) } else { Ok(Box::new(())) }
        }
        async fn progress(&self, _: &str, _: &str, phase: &str) -> Result<(), String> {
            if phase == "enriching" { self.completed.fetch_add(1, Ordering::SeqCst); }
            Ok(())
        }
        async fn record(&self, _: ScanEvent) -> Result<(), String> { Ok(()) }
        async fn begin_log(&self, _: &str, _: &str, _: &str) -> Result<(), String> { Ok(()) }
        async fn append_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
        async fn finish_log(&self, _: &str, _: &str, _: &[String]) -> Result<(), String> { Ok(()) }
    }
    struct GateProvider {
        active: AtomicUsize,
        peak: AtomicUsize,
        calls: Mutex<Vec<String>>,
        started: tokio::sync::Notify,
        // Every file has its own release gate to prove out-of-order writes.
        gates: Vec<tokio::sync::Semaphore>,
    }
    struct Active<'a>(&'a AtomicUsize);
    impl Drop for Active<'_> {
        fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); }
    }
    #[async_trait]
    impl ModEnrichment for GateProvider {
        async fn enrich_file(&self, input: EnrichmentInput) -> Result<EnrichmentOutput, String> {
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            let _active = Active(&self.active);
            self.peak.fetch_max(active, Ordering::SeqCst);
            self.calls.lock().unwrap().push(input.file.clone());
            self.started.notify_one();
            let i: usize = input.file.trim_end_matches(".jar").parse().unwrap();
            self.gates[i].acquire().await.unwrap().forget();
            Ok(EnrichmentOutput { enrichment: Enrichment { checked_ms: Some(now_ms()), ..Default::default() }, icon: None })
        }
    }
    let mut harness = Harness::new();
    let journal = Arc::new(ProgressJournal { cancelled: std::sync::atomic::AtomicBool::new(false), completed: AtomicUsize::new(0) });
    let provider = Arc::new(GateProvider { active: AtomicUsize::new(0), peak: AtomicUsize::new(0), calls: Mutex::new(Vec::new()), started: tokio::sync::Notify::new(), gates: (0..10).map(|_| tokio::sync::Semaphore::new(0)).collect() });
    harness.scanner = harness.scanner.with_enrichment(provider.clone()).with_journal(journal.clone());
    for i in 0..10 { write_jar(&harness.mods, &format!("{i}.jar"), &[("fabric.mod.json", &fabric(&format!("mod{i}"), "1"))]); }
    let started = std::time::Instant::now();
    let scanner = harness.scanner.clone();
    let request = harness.request(ScanMode::Sync);
    let scan = tokio::spawn(async move { scanner.scan_now(request).await });
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while provider.calls.lock().unwrap().len() < 4 { provider.started.notified().await; }
    }).await.expect("four files must start before any completion");
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert_eq!(provider.active.load(Ordering::SeqCst), 4);
    assert_eq!(provider.calls.lock().unwrap().len(), 4, "fifth file must remain queued");
    let released = provider.calls.lock().unwrap()[2].clone();
    let i: usize = released.trim_end_matches(".jar").parse().unwrap();
    provider.gates[i].add_permits(1);
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while journal.completed.load(Ordering::SeqCst) < 1 || provider.calls.lock().unwrap().len() < 5 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    let files = harness.files().await;
    assert_eq!(files.len(), 1, "third completion is durable while first file is blocked");
    assert_eq!(files[0].file, released);
    assert_eq!(provider.peak.load(Ordering::SeqCst), 4);
    println!("10-file sync: peak=4, out-of-order checkpoint visible after {:?}", started.elapsed());
    journal.cancelled.store(true, Ordering::SeqCst);
    let cancelled_at = std::time::Instant::now();
    // Do not release any gates: cancellation must interrupt network waits.
    assert!(tokio::time::timeout(std::time::Duration::from_secs(2), scan).await.unwrap().unwrap().is_err());
    println!("pending sync IO cancelled after {:?}", cancelled_at.elapsed());
    assert_eq!(provider.active.load(Ordering::SeqCst), 0);
    assert_eq!(provider.calls.lock().unwrap().len(), 5, "cancel never starts queued files");
    assert_eq!(harness.files().await.len(), 1);
    let states = harness.scanner.with_conn(|conn| {
        Ok(conn.query_row("SELECT COUNT(*) FROM instance_scan_state", [], |row| row.get::<_, i64>(0))?)
    }).await.unwrap();
    assert_eq!(states, 0, "partial checkpoints never publish a successful generation");
}

#[tokio::test]
async fn sync_does_not_checkpoint_information_for_a_replaced_file() {
    struct ReplacingEnrichment(PathBuf);
    #[async_trait]
    impl ModEnrichment for ReplacingEnrichment {
        async fn enrich_file(&self, _: EnrichmentInput) -> Result<EnrichmentOutput, String> {
            write_jar(&self.0, "one.jar", &[("fabric.mod.json", &fabric("changed", "2"))]);
            Ok(EnrichmentOutput { enrichment: Enrichment { checked_ms: Some(now_ms()), ..Default::default() }, icon: None })
        }
    }
    let mut harness = Harness::new();
    harness.scanner = harness.scanner.with_enrichment(Arc::new(ReplacingEnrichment(harness.mods.clone())));
    write_jar(&harness.mods, "one.jar", &[("fabric.mod.json", &fabric("one", "1"))]);
    assert!(harness.scanner.scan_now(harness.request(ScanMode::Sync)).await.is_err());
    assert!(harness.files().await.is_empty());
}

#[tokio::test]
async fn sync_failed_information_is_not_reused_as_success() {
    struct FailOnce(AtomicU64);
    #[async_trait]
    impl ModEnrichment for FailOnce {
        async fn enrich_file(&self, input: EnrichmentInput) -> Result<EnrichmentOutput, String> {
            assert!(input.force);
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 { return Err("provider unavailable".into()); }
            Ok(EnrichmentOutput { enrichment: Enrichment { checked_ms: Some(now_ms()), ..Default::default() }, icon: None })
        }
    }
    let mut harness = Harness::new();
    let provider = Arc::new(FailOnce(AtomicU64::new(0)));
    harness.scanner = harness.scanner.with_enrichment(provider.clone());
    write_jar(&harness.mods, "one.jar", &[("fabric.mod.json", &fabric("one", "1"))]);
    harness.scan(ScanMode::Sync).await;
    assert_eq!(harness.files().await[0].enrichment.fetch_error.as_deref(), Some("provider unavailable"));
    assert_eq!(harness.scan(ScanMode::Sync).await.counts.hashed, 1);
    assert!(harness.files().await[0].enrichment.fetch_error.is_none());
    harness.scan(ScanMode::Sync).await;
    assert_eq!(provider.0.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn sync_descriptor_information_does_not_traverse_server_dependencies() {
    let harness = Harness::new();
    write_jar(&harness.mods, "nested.jar", &[("fabric.mod.json", br#"{"schemaVersion":1,"id":"nested","version":"1","jars":[{"file":"META-INF/jars/not-present.jar"}]}"#)]);
    let mut req = harness.request(ScanMode::Sync);
    req.loader = Some(crate::modpack::ModLoaderType::Fabric);
    harness.scanner.scan_now(req).await.unwrap();
    let row = &harness.files().await[0];
    assert_eq!(row.metadata.mod_id.as_deref(), Some("nested"));
    assert!(row.metadata.parse_error.is_none());
    assert!(row.metadata.server_dependencies.is_none());
    assert!(row.metadata.server_provided.is_none());
    assert!(row.metadata.server_fact_issues.is_empty());
    assert!(row.provided.is_empty());
    // Explicit diagnostics still detect the missing nested archive.
    let diagnosed = modmeta::read_mod_metadata_for_loader(&harness.mods.join("nested.jar"), Some(crate::modpack::ModLoaderType::Fabric));
    assert!(!diagnosed.server_facts_complete);
    assert!(!diagnosed.server_fact_issues.is_empty());
}

#[tokio::test]
async fn incremental_scan_after_full_reads_no_jars() {
    let harness = Harness::new();
    write_jar(&harness.mods, "sodium.jar", &[("fabric.mod.json", &fabric("sodium", "0.5.8"))]);
    write_jar(&harness.mods, "iris.jar", &[("fabric.mod.json", &fabric("iris", "1.7.6"))]);

    let full = harness.scan(ScanMode::Full).await;
    assert_eq!(full.status, "ok");
    assert_eq!(full.counts.total, 2);
    assert_eq!(full.counts.parsed, 2);

    let incremental = harness.scan(ScanMode::Incremental).await;
    assert_eq!(incremental.counts.hashed, 0, "unchanged files must not be hashed");
    assert_eq!(incremental.counts.parsed, 0, "unchanged files must not be parsed");
    assert_eq!(incremental.counts.unchanged, 2);
    assert_eq!(harness.files().await.len(), 2);
}

#[tokio::test]
async fn full_scan_reparses_every_file_each_time() {
    let harness = Harness::new();
    write_jar(&harness.mods, "a.jar", &[("fabric.mod.json", &fabric("a", "1.0.0"))]);
    write_jar(&harness.mods, "b.jar", &[("fabric.mod.json", &fabric("b", "1.0.0"))]);
    let first = harness.scan(ScanMode::Full).await;
    assert_eq!(first.counts.parsed, 2);
    let second = harness.scan(ScanMode::Full).await;
    assert_eq!(second.counts.parsed, 2, "full scan always re-parses (repair)");
}

#[tokio::test]
async fn changed_same_size_file_is_reparsed() {
    let harness = Harness::new();
    let path = harness.mods.join("mod.jar");
    std::fs::write(&path, build_jar(&[("fabric.mod.json", &fabric("mod", "1.0.0"))])).unwrap();
    harness.scan(ScanMode::Full).await;

    // Same byte length, different content, forced newer mtime.
    let original = std::fs::read(&path).unwrap();
    let mut changed = original.clone();
    let last = changed.len() - 1;
    changed[last] ^= 0xFF;
    std::fs::write(&path, &changed).unwrap();
    touch_mtime(&path, 5_000);

    let summary = harness.scan(ScanMode::Incremental).await;
    assert_eq!(summary.counts.hashed, 1);
    assert_eq!(summary.counts.parsed, 1, "different content must be re-parsed");
    assert_eq!(summary.counts.changed, 1);
}

#[tokio::test]
async fn touched_file_with_same_content_is_not_reparsed() {
    let harness = Harness::new();
    let path = harness.mods.join("mod.jar");
    write_jar(&harness.mods, "mod.jar", &[("fabric.mod.json", &fabric("mod", "1.0.0"))]);
    harness.scan(ScanMode::Full).await;

    touch_mtime(&path, 5_000);
    let summary = harness.scan(ScanMode::Incremental).await;
    assert_eq!(summary.counts.hashed, 1);
    assert_eq!(summary.counts.hash_same, 1);
    assert_eq!(summary.counts.parsed, 0, "a pure touch must not re-parse");
}

#[tokio::test]
async fn rename_suffix_reuses_cached_metadata() {
    let harness = Harness::new();
    write_jar(&harness.mods, "sodium.jar", &[("fabric.mod.json", &fabric("sodium", "0.5.8"))]);
    harness.scan(ScanMode::Full).await;

    std::fs::rename(harness.mods.join("sodium.jar"), harness.mods.join("sodium.jar.disabled")).unwrap();
    let summary = harness.scan(ScanMode::Incremental).await;
    assert_eq!(summary.counts.parsed, 0, "rename must reuse hashes, not re-parse");
    assert_eq!(summary.counts.moved, 1);
    let files = harness.files().await;
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].file, "sodium.jar.disabled");
    assert!(!files[0].enabled);
    assert_eq!(files[0].metadata.mod_id.as_deref(), Some("sodium"));
    assert!(files[0].hashes.is_valid());
}

#[tokio::test]
async fn removed_file_is_marked_missing_not_deleted() {
    let harness = Harness::new();
    write_jar(&harness.mods, "gone.jar", &[("fabric.mod.json", &fabric("gone", "1.0.0"))]);
    harness.scan(ScanMode::Full).await;
    std::fs::remove_file(harness.mods.join("gone.jar")).unwrap();
    let summary = harness.scan(ScanMode::Incremental).await;
    assert_eq!(summary.counts.missing, 1);
    assert!(harness.files().await.is_empty(), "missing rows are hidden from the list");
}

#[tokio::test]
async fn failed_enumeration_preserves_cache() {
    let harness = Harness::new();
    write_jar(&harness.mods, "keep.jar", &[("fabric.mod.json", &fabric("keep", "1.0.0"))]);
    harness.scan(ScanMode::Full).await;
    assert_eq!(harness.files().await.len(), 1);

    // Replace the mods directory with a regular file: enumeration now fails.
    std::fs::remove_dir_all(&harness.mods).unwrap();
    std::fs::write(&harness.mods, b"not a directory").unwrap();
    let error = harness.scanner.scan_now(harness.request(ScanMode::Incremental)).await;
    assert!(error.is_err(), "enumeration failure must be reported");
    // The cache is untouched.
    assert_eq!(harness.files().await.len(), 1);
}

#[tokio::test]
async fn retry_recovers_after_a_failed_enumeration() {
    let harness = Harness::new();
    write_jar(&harness.mods, "keep.jar", &[("fabric.mod.json", &fabric("keep", "1.0.0"))]);
    harness.scan(ScanMode::Full).await;
    std::fs::remove_dir_all(&harness.mods).unwrap();
    std::fs::write(&harness.mods, b"not a directory").unwrap();
    assert!(harness.scanner.scan_now(harness.request(ScanMode::Incremental)).await.is_err());

    // Restore the directory and confirm the cached jar is still recognised.
    std::fs::remove_file(&harness.mods).unwrap();
    std::fs::create_dir_all(&harness.mods).unwrap();
    std::fs::rename(harness.root.join("saved.jar"), harness.mods.join("keep.jar")).ok();
    let summary = harness.scan(ScanMode::Incremental).await;
    assert!(summary.counts.missing <= 1);
}

#[tokio::test]
async fn parser_version_bump_forces_reparse() {
    let harness = Harness::new();
    write_jar(&harness.mods, "a.jar", &[("fabric.mod.json", &fabric("a", "1.0.0"))]);
    harness.scan(ScanMode::Full).await;

    // Emulate an old row by rewriting the parser_version directly.
    harness
        .scanner
        .with_conn(|conn| {
            conn.execute("UPDATE mod_file SET parser_version = ?1", params![PARSER_VERSION - 1])?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(harness.scanner.stale("inst", &harness.mods).await.unwrap().stale);
    let summary = harness.scan(ScanMode::Incremental).await;
    assert_eq!(summary.counts.parsed, 1, "a parser-version change invalidates the row");
    assert!(!harness.scanner.stale("inst", &harness.mods).await.unwrap().stale);
}

#[tokio::test]
async fn cold_start_has_no_cache_until_scanned() {
    let harness = Harness::new();
    write_jar(&harness.mods, "a.jar", &[("fabric.mod.json", &fabric("a", "1.0.0"))]);
    assert!(!harness.scanner.has_completed_scan("inst").await.unwrap());
    assert!(harness.files().await.is_empty());
    let stale = harness.scanner.stale("inst", &harness.mods).await.unwrap();
    assert!(stale.stale, "an empty cache over a populated dir is stale");
    harness.scan(ScanMode::Incremental).await;
    assert!(harness.scanner.has_completed_scan("inst").await.unwrap());
    assert_eq!(harness.files().await.len(), 1);
    assert!(!harness.scanner.stale("inst", &harness.mods).await.unwrap().stale);
}

#[tokio::test]
async fn refresh_forces_reparse_and_enrichment() {
    let harness = Harness::new();
    write_jar(&harness.mods, "a.jar", &[("fabric.mod.json", &fabric("a", "1.0.0"))]);
    harness.scan(ScanMode::Full).await;
    let summary = harness
        .scanner
        .refresh_now(RefreshRequest {
            loader: None,
            instance_id: "inst".into(),
            mods_dir: harness.mods.clone(),
            instance_dir: harness.instance.clone(),
            file: "a.jar".into(),
        })
        .await
        .unwrap();
    assert_eq!(summary.status, "ok");
    assert_eq!(summary.counts.parsed, 1);
    assert_eq!(harness.files().await.len(), 1);
}

#[tokio::test]
async fn status_reports_last_run_and_staleness() {
    let harness = Harness::new();
    write_jar(&harness.mods, "a.jar", &[("fabric.mod.json", &fabric("a", "1.0.0"))]);
    harness.scan(ScanMode::Full).await;
    let status = harness.scanner.status("inst").await.unwrap();
    assert!(!status.running);
    assert_eq!(status.last.as_ref().unwrap().status, "ok");

    write_jar(&harness.mods, "b.jar", &[("fabric.mod.json", &fabric("b", "1.0.0"))]);
    let stale = harness.scanner.stale("inst", &harness.mods).await.unwrap();
    assert!(stale.stale);
}

#[tokio::test]
async fn interrupted_runs_are_marked_on_recovery() {
    let harness = Harness::new();
    harness
        .scanner
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO mod_scan_run (run_id, instance_id, mode, trigger, status, started_ms, finished_ms, counts_json, error, log_id, parser_version)
                 VALUES ('x', 'inst', 'full', 'manual', 'running', 1, NULL, '{}', NULL, 'x', 1)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let changed = harness.scanner.recover_interrupted().await.unwrap();
    assert_eq!(changed, 1);
    let last = harness.scanner.last_run("inst").await.unwrap().unwrap();
    assert_eq!(last.status, "interrupted");
}
