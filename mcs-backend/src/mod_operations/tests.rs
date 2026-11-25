use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::Semaphore;
use std::time::Duration;

struct Mock {
    began: Mutex<Vec<Kind>>,
    finished: Mutex<Vec<View>>,
    logs: Mutex<Vec<String>>,
    started: Semaphore,
    release: Semaphore,
    cancelled: Semaphore,
    syncs: AtomicU64,
    diagnoses: AtomicU64,
    fail: AtomicBool,
    panic: AtomicBool,
    audit_fail: AtomicBool,
    drain_cancel: bool,
}

impl Mock {
    fn new(drain_cancel: bool) -> Arc<Self> {
        Arc::new(Self { began: Mutex::new(Vec::new()), finished: Mutex::new(Vec::new()), logs: Mutex::new(Vec::new()),
            started: Semaphore::new(0), release: Semaphore::new(0), cancelled: Semaphore::new(0),
            syncs: AtomicU64::new(0), diagnoses: AtomicU64::new(0), fail: AtomicBool::new(false),
            panic: AtomicBool::new(false), audit_fail: AtomicBool::new(false), drain_cancel })
    }
    async fn started(&self) { self.started.acquire().await.unwrap().forget(); }
}

#[async_trait]
impl Backend for Mock {
    async fn begin(&self, task: &View) -> Result<(), String> {
        self.began.lock().unwrap().push(task.kind);
        Ok(())
    }
    async fn progress(&self, _task: &View, line: &str) -> Result<(), String> {
        self.logs.lock().unwrap().push(line.into());
        Ok(())
    }
    async fn finish(&self, task: &View) -> Result<(), String> {
        self.finished.lock().unwrap().push(task.clone());
        if self.audit_fail.load(Ordering::SeqCst) { Err("disk full".into()) } else { Ok(()) }
    }
    async fn sync(&self, context: &Context) -> Result<(), String> {
        self.syncs.fetch_add(1, Ordering::SeqCst);
        context.report("开始核对", |view| { view.phase = "hashing".into(); view.total = 1; }).await?;
        self.started.add_permits(1);
        if self.drain_cancel {
            context.cancelled().await;
            self.cancelled.add_permits(1);
            self.release.acquire().await.unwrap().forget();
        } else {
            tokio::select! {
                _ = context.cancelled() => return Err("cancelled".into()),
                permit = self.release.acquire() => permit.unwrap().forget(),
            }
        }
        assert!(!self.panic.load(Ordering::SeqCst), "worker panic fixture");
        if self.fail.load(Ordering::SeqCst) { return Err("provider unavailable".into()); }
        context.report("one.jar 已同步", |view| {
            view.current_file = Some("one.jar".into()); view.hashed = 1; view.completed = 1;
        }).await?;
        Ok(())
    }
    async fn diagnose(&self, context: &Context) -> Result<(), String> {
        self.diagnoses.fetch_add(1, Ordering::SeqCst);
        context.report("诊断完成", |view| view.phase = "diagnosing".into()).await
    }
}

async fn idle(service: &Service) {
    tokio::time::timeout(Duration::from_secs(2), service.wait_idle()).await.expect("tasks must terminate");
}

async fn terminal(service: &Service, kind: Kind) -> View {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let view = service.current("instance", kind).unwrap();
            if !view.active() { break view; }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }).await.expect("task must terminate")
}

#[tokio::test]
async fn sync_is_single_flight_and_progress_is_real() {
    let backend = Mock::new(false);
    let service = Service::new(backend.clone());
    let first = service.sync("instance", "manual").unwrap();
    backend.started().await;
    let duplicate = service.sync("instance", "manual").unwrap();
    assert_eq!(first.id, duplicate.id);
    assert!(service.is_syncing("instance"));
    assert_eq!(duplicate.phase, "hashing");
    assert_eq!(duplicate.total, 1);
    assert!(crate::application::model::valid_scan_log_id(&first.id));
    backend.release.add_permits(1);
    idle(&service).await;
    let last = service.current("instance", Kind::Sync).unwrap();
    assert_eq!(last.status, Status::Succeeded);
    assert_eq!(last.completed, 1);
    assert_eq!(last.hashed, 1);
    assert_eq!(backend.syncs.load(Ordering::SeqCst), 1);
    assert_eq!(*backend.began.lock().unwrap(), vec![Kind::Sync]);
    assert!(!service.busy("instance"));
}

#[tokio::test]
async fn direct_diagnosis_creates_two_operations_and_waits_for_sync() {
    let backend = Mock::new(false);
    let service = Service::new(backend.clone());
    let diagnostic = service.diagnose("instance", "manual").unwrap();
    backend.started().await;
    assert_eq!(service.diagnose("instance", "manual").unwrap().id, diagnostic.id);
    assert_eq!(backend.diagnoses.load(Ordering::SeqCst), 0);
    assert_eq!(diagnostic.depends_on, service.current("instance", Kind::Sync).map(|v| v.id));
    backend.release.add_permits(1);
    idle(&service).await;
    assert_eq!(service.current("instance", Kind::Diagnose).unwrap().status, Status::Succeeded);
    assert_eq!(backend.syncs.load(Ordering::SeqCst), 1);
    assert_eq!(backend.diagnoses.load(Ordering::SeqCst), 1);
    let began = backend.began.lock().unwrap();
    assert_eq!(began.len(), 2);
    assert!(began.contains(&Kind::Sync));
    assert!(began.contains(&Kind::Diagnose));
}

#[tokio::test]
async fn diagnosis_reuses_active_sync_without_duplicate_events() {
    let backend = Mock::new(false);
    let service = Service::new(backend.clone());
    let sync = service.sync("instance", "manual").unwrap();
    backend.started().await;
    let diagnostic = service.diagnose("instance", "manual").unwrap();
    assert_eq!(diagnostic.depends_on.as_deref(), Some(sync.id.as_str()));
    assert_eq!(service.sync("instance", "manual").unwrap().id, sync.id);
    backend.release.add_permits(1);
    idle(&service).await;
    assert_eq!(backend.syncs.load(Ordering::SeqCst), 1);
    assert_eq!(backend.began.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn failed_prerequisite_ends_diagnosis_without_executing_it() {
    let backend = Mock::new(false);
    backend.fail.store(true, Ordering::SeqCst);
    let service = Service::new(backend.clone());
    service.diagnose("instance", "manual").unwrap();
    backend.started().await;
    backend.release.add_permits(1);
    idle(&service).await;
    let last = service.current("instance", Kind::Diagnose).unwrap();
    assert_eq!(last.status, Status::Failed);
    assert!(last.error.unwrap().contains("前置模组信息更新未完成"));
    assert_eq!(backend.diagnoses.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cancelling_sync_ends_its_waiting_diagnosis() {
    let backend = Mock::new(false);
    let service = Service::new(backend.clone());
    service.diagnose("instance", "manual").unwrap();
    backend.started().await;
    let sync = service.current("instance", Kind::Sync).unwrap();
    service.cancel("instance", &sync.id).unwrap();
    idle(&service).await;
    assert_eq!(service.current("instance", Kind::Sync).unwrap().status, Status::Cancelled);
    assert_eq!(service.current("instance", Kind::Diagnose).unwrap().status, Status::Failed);
    assert_eq!(backend.diagnoses.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cancelling_diagnosis_does_not_cancel_shared_sync() {
    let backend = Mock::new(false);
    let service = Service::new(backend.clone());
    let sync = service.sync("instance", "manual").unwrap();
    backend.started().await;
    let diagnostic = service.diagnose("instance", "manual").unwrap();
    service.cancel("instance", &diagnostic.id).unwrap();
    assert_eq!(terminal(&service, Kind::Diagnose).await.status, Status::Cancelled);
    assert!(service.is_syncing("instance"));
    assert!(!service.current("instance", Kind::Sync).unwrap().cancel_requested);
    assert_eq!(service.sync("instance", "manual").unwrap().id, sync.id);
    backend.release.add_permits(1);
    idle(&service).await;
    assert_eq!(service.current("instance", Kind::Sync).unwrap().status, Status::Succeeded);
}

#[tokio::test]
async fn cancellation_keeps_lease_until_blocking_work_is_drained() {
    let backend = Mock::new(true);
    let service = Service::new(backend.clone());
    let sync = service.sync("instance", "manual").unwrap();
    backend.started().await;
    service.cancel("instance", &sync.id).unwrap();
    backend.cancelled.acquire().await.unwrap().forget();
    assert!(service.busy("instance"));
    assert_eq!(service.sync("instance", "manual").unwrap().id, sync.id);
    backend.release.add_permits(1);
    idle(&service).await;
    assert_eq!(service.current("instance", Kind::Sync).unwrap().status, Status::Cancelled);
    assert!(!service.busy("instance"));
}

#[tokio::test]
async fn audit_failure_cannot_be_reported_as_success() {
    let backend = Mock::new(false);
    backend.audit_fail.store(true, Ordering::SeqCst);
    let service = Service::new(backend.clone());
    service.sync("instance", "manual").unwrap();
    backend.started().await;
    backend.release.add_permits(1);
    idle(&service).await;
    let view = service.current("instance", Kind::Sync).unwrap();
    assert_eq!(view.status, Status::Failed);
    assert!(view.error.unwrap().contains("结果未能完整保存"));
}

#[tokio::test]
async fn worker_panic_releases_flag_and_waiting_diagnosis() {
    let backend = Mock::new(false);
    backend.panic.store(true, Ordering::SeqCst);
    let service = Service::new(backend.clone());
    service.diagnose("instance", "manual").unwrap();
    backend.started().await;
    backend.release.add_permits(1);
    idle(&service).await;
    assert_eq!(service.current("instance", Kind::Sync).unwrap().status, Status::Failed);
    assert_eq!(service.current("instance", Kind::Diagnose).unwrap().status, Status::Failed);
    assert!(!service.busy("instance"));
}

#[tokio::test]
async fn completed_sync_is_reverified_before_each_new_diagnosis() {
    let backend = Mock::new(false);
    let service = Service::new(backend.clone());
    service.sync("instance", "manual").unwrap();
    backend.started().await;
    backend.release.add_permits(1);
    idle(&service).await;
    service.diagnose("instance", "manual").unwrap();
    backend.started().await;
    assert_eq!(backend.syncs.load(Ordering::SeqCst), 2);
    backend.release.add_permits(1);
    idle(&service).await;
    assert_eq!(backend.diagnoses.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cancellation_cannot_be_accepted_across_atomic_publication() {
    let backend = Mock::new(false);
    let job = Job::new("instance", Kind::Sync, "test", None);
    job.change(|view| { view.status = Status::Running; view.phase = "syncing".into(); });
    let context = Context { job: job.clone(), backend };
    let publication = context.publication().unwrap();
    assert_eq!(job.view().phase, "publishing");
    assert!(job.cancel().is_err());
    assert!(!context.is_cancelled());
    drop(publication);
    assert_eq!(job.view().phase, "syncing");
    job.cancel().unwrap();
    assert!(context.publication().is_err());
}

#[tokio::test]
async fn preparation_lease_retains_exact_tasks_and_does_not_cancel_shared_sync() {
    let backend = Mock::new(false);
    let service = Service::new(backend.clone());
    let manual = service.sync("instance", "manual").unwrap();
    backend.started().await;
    let lease = service.prepare_scan("instance", "additions", true).unwrap();
    assert!(!lease.owned_sync);
    assert!(lease.owned_diagnostic);
    assert_eq!(lease.view().depends_on.as_deref(), Some(manual.id.as_str()));
    let shared = service.prepare_scan("instance", "other-additions", true).unwrap();
    assert!(!shared.owned_sync && !shared.owned_diagnostic);
    assert_eq!(shared.view().id, lease.view().id);
    // Dropping a borrower confers no cancellation rights.
    drop(shared);
    assert!(!service.current("instance", Kind::Sync).unwrap().cancel_requested);
    backend.release.add_permits(1);
    lease.wait().await.unwrap();
    // Replace latest slots: the old lease must still wait for its own exact result.
    let next = service.prepare_scan("instance", "new", true).unwrap();
    backend.started().await;
    assert_ne!(next.view().id, lease.view().id);
    tokio::time::timeout(Duration::from_secs(1), lease.wait()).await.unwrap().unwrap();
    backend.release.add_permits(1);
    next.wait().await.unwrap();
}

#[tokio::test]
async fn preparation_lease_drains_sync_even_when_diagnosis_was_cancelled() {
    let backend = Mock::new(true);
    let service = Service::new(backend.clone());
    let lease = service.prepare_scan("instance", "additions", true).unwrap();
    backend.started().await;
    assert!(lease.owned_sync && lease.owned_diagnostic);
    let sync_id = lease.view().depends_on.unwrap();
    service.cancel("instance", &lease.view().id).unwrap();
    service.cancel("instance", &sync_id).unwrap();
    backend.cancelled.acquire().await.unwrap().forget();
    terminal(&service, Kind::Diagnose).await;
    assert!(tokio::time::timeout(Duration::from_millis(30), lease.wait()).await.is_err(), "diagnosis cancellation must not pretend sync drained");
    backend.release.add_permits(1);
    assert!(lease.wait().await.unwrap_err().contains(&sync_id));
    assert!(!service.busy("instance"));
}

#[tokio::test]
async fn preparation_facts_only_diagnosis_skips_network_sync_and_propagates_failure() {
    let backend = Mock::new(false);
    let service = Service::new(backend.clone());
    let lease = service.prepare_scan("instance", "facts-only", false).unwrap();
    assert!(!lease.owned_sync && lease.owned_diagnostic);
    assert!(lease.view().depends_on.is_none());
    lease.wait().await.unwrap();
    assert_eq!(backend.syncs.load(Ordering::SeqCst), 0);
    assert_eq!(backend.diagnoses.load(Ordering::SeqCst), 1);
    backend.fail.store(true, Ordering::SeqCst);
    let failed = service.prepare_scan("instance", "needs-sync", true).unwrap();
    backend.started().await;
    backend.release.add_permits(1);
    assert!(failed.wait().await.unwrap_err().contains("provider unavailable"));
    assert_eq!(backend.diagnoses.load(Ordering::SeqCst), 1);
}
